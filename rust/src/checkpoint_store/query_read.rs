//! A single query's immutable-object view. No state survives this reader.
//! Nodes are decoded once; every consumed parent edge is still validated.
use super::*;
use std::cell::OnceCell;
use std::rc::Rc;

struct Node {
    capsule: Option<Value>,
    rotation: OnceCell<Result<String, String>>,
    bytes: u64,
}

impl Node {
    fn rotation_digest(&self) -> Result<&str, String> {
        self.rotation
            .get_or_init(|| {
                crate::timing::count("capsule.query_rotation_hashes", 1);
                let capsule = self.capsule.as_ref().ok_or(CHECKPOINT_FORMAT_RETIRED)?;
                let raw =
                    serde_json::to_vec(&rotation_content(capsule)).map_err(|e| e.to_string())?;
                Ok(checkpoint_format::digest(&raw))
            })
            .as_deref()
            .map_err(Clone::clone)
    }
}

struct Reader {
    root: PathBuf,
    nodes: HashMap<String, Rc<Node>>,
    bytes: u64,
    read_bytes: u64,
    read_limit: u64,
    node_budget: Option<(usize, HashSet<String>)>,
    proofs: HashMap<String, repo_task::RegistrationClaim>,
}

impl Reader {
    fn new(prefix: &Path) -> Result<Self, String> {
        crate::timing::count("capsule.query_rotation_hashes", 0);
        let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
        strict_dir(&root, Some(0o700))?;
        Ok(Self {
            root,
            nodes: HashMap::new(),
            bytes: 0,
            read_bytes: 0,
            read_limit: u64::MAX,
            node_budget: None,
            proofs: HashMap::new(),
        })
    }

    fn node(&mut self, digest: &str, parent: bool, limit: u64) -> Result<Rc<Node>, String> {
        require_digest(digest)?;
        if let Some((limit, seen)) = &mut self.node_budget {
            if !seen.contains(digest) {
                if seen.len() >= *limit {
                    return Err("task_history_incomplete:dependency_limit".into());
                }
                seen.insert(digest.to_owned());
            }
        }
        if let Some(node) = self.nodes.get(digest) {
            if node.bytes > limit {
                return Err("capsule_lineage_too_large".into());
            }
            crate::timing::count("capsule.query_hits", 1);
            return Ok(Rc::clone(node));
        }
        // Retention is a performance bound, never a new admission condition.
        // Eviction may reread a shared ancestor, with all ordinary checks.
        if self.nodes.len() >= 4096 || self.bytes.saturating_add(limit) > MAX_LINEAGE_BYTES {
            self.nodes.clear();
            self.bytes = 0;
        }
        let loose = capsule_path_for_digest(&self.root, digest)?;
        if parent {
            let archived = self
                .root
                .join("archive")
                .join(&digest[7..])
                .join("capsule.json");
            if !path_exists(loose.parent().ok_or("pointer_invalid")?)? && !path_exists(&archived)? {
                return Err("file_unavailable".into());
            }
        }
        let path = resolve_capsule_read_path(&self.root, &loose, digest)?;
        crate::timing::count("capsule.query_reads", 1);
        let remaining = self.read_limit - self.read_bytes;
        let raw = read_private_file(&path, limit.min(remaining)).map_err(|error| {
            if remaining < limit && error.starts_with("file_too_large:") {
                return "task_history_incomplete:byte_limit".to_owned();
            }
            if limit < MAX_CAPSULE_BYTES && error.starts_with("file_too_large:") {
                "capsule_lineage_too_large".to_owned()
            } else {
                error
            }
        })?;
        let bytes = raw.len() as u64;
        // Charge actual reads, including provenance-only edges and rereads
        // after eviction. Cache residency is a separate quantity.
        self.read_bytes += bytes;
        crate::timing::count("capsule.query_bytes", bytes);
        crate::timing::count("capsule.query_hashes", 1);
        if checkpoint_format::digest(&raw) != digest {
            return Err(if parent {
                "parent_capsule_digest_mismatch"
            } else {
                "capsule_digest_mismatch"
            }
            .into());
        }
        crate::timing::count("capsule.query_parses", 1);
        let capsule = checkpoint_format::parse_native_stored(&raw)?;
        if let Some(c) = &capsule {
            require_supported_capsule(c)?;
            let mut remaining = self.read_limit - self.read_bytes;
            let before = remaining;
            registration_proof(&self.root, c, &mut remaining, &mut self.proofs)?;
            self.read_bytes += before - remaining;
            crate::timing::count("capsule.query_bytes", before - remaining);
        }
        let node = Rc::new(Node {
            capsule,
            rotation: OnceCell::new(),
            bytes,
        });
        self.bytes += bytes;
        self.nodes.insert(digest.to_owned(), Rc::clone(&node));
        Ok(node)
    }

    fn read(&mut self, digest: &str) -> Result<Rc<Node>, String> {
        let node = self.node(digest, false, MAX_CAPSULE_BYTES)?;
        let current = node.capsule.as_ref().ok_or(CHECKPOINT_FORMAT_RETIRED)?;
        let parents = checkpoint_format::lineage_parents(current)?;
        let mut remaining = MAX_LINEAGE_BYTES - node.bytes;
        let mut charged = HashSet::new();
        for (index, (parent_digest, expected_head)) in parents.iter().enumerate().rev() {
            if *parent_digest == digest {
                return Err("capsule_lineage_cycle".into());
            }
            let p = self.node(parent_digest, true, MAX_CAPSULE_BYTES.min(remaining))?;
            if charged.insert(*parent_digest) {
                remaining = remaining
                    .checked_sub(p.bytes)
                    .ok_or("capsule_lineage_too_large")?;
            }
            match &p.capsule {
                Some(parent) => {
                    let proof = current["task_address"]["proof_sha256"]
                        .as_str()
                        .and_then(|d| self.proofs.get(d));
                    let parent_proof = parent["task_address"]["proof_sha256"]
                        .as_str()
                        .and_then(|d| self.proofs.get(d));
                    if !repo_task::address::edge(
                        current,
                        parent,
                        index,
                        proof,
                        parent_proof,
                        || {
                            Ok(repo_task::address::rotation_content(current)
                                == repo_task::address::rotation_content(parent))
                        },
                        || {
                            Ok(repo_task::address::content(current)
                                == repo_task::address::content(parent))
                        },
                    )? {
                        validate_parent_edge_with_rotation(
                            current,
                            parent,
                            index,
                            *expected_head,
                            || Ok(node.rotation_digest()? == p.rotation_digest()?),
                        )?;
                    }
                }
                None if current["lineage"]["kind"] == "resume"
                    && current.get("task_address").is_none()
                    && current["lineage"].get("relocation_plan").is_none() => {}
                None => return Err("checkpoint_lineage_identity_mismatch".into()),
            }
        }
        Ok(node)
    }
}

/// Complete primary history of this task. Fork/adopt stop task membership,
/// but their immediate provenance edges still receive the ordinary validation.
/// Errors and depth/byte limits never become a successfully shortened history.
pub(crate) fn read_task_chain(
    prefix: &Path,
    head: &str,
    max: usize,
) -> Result<Vec<(String, Value)>, String> {
    read_task_chain_within(prefix, head, max, u64::MAX).map(|r| r.nodes)
}

#[derive(Debug)]
pub(crate) struct TaskChain {
    pub nodes: Vec<(String, Value)>,
    pub read_bytes: u64,
}

/// Registration must preserve provenance beyond the primary task root too.
/// The primary chain still defines task membership; dependency nodes do not.
#[derive(Debug)]
pub(crate) struct TaskClosure {
    pub primary: TaskChain,
    pub dependencies: Vec<(String, Value)>,
}

/// Cold management inspection only. Uses the same object reader and edge
/// validator as task queries, but follows every provenance edge to its root.
/// Neither a fork/adopt boundary nor a cache eviction may hide broken ancestry.
pub(crate) fn read_task_closure_within(
    prefix: &Path,
    head: &str,
    max_primary: usize,
    max_dependencies: usize,
    max_bytes: u64,
) -> Result<TaskClosure, String> {
    if max_primary == 0 {
        return Err("task_history_incomplete:node_limit".into());
    }
    let mut reader = Reader::new(prefix)?;
    reader.read_limit = max_bytes;
    reader.node_budget = Some((max_dependencies, HashSet::new()));
    let mut nodes = HashMap::<String, Value>::new();
    let mut visiting = HashSet::new();
    let mut done = HashSet::new();
    let mut stack = vec![(head.to_owned(), false)];
    while let Some((digest, exit)) = stack.pop() {
        if exit {
            visiting.remove(&digest);
            done.insert(digest);
            continue;
        }
        if done.contains(&digest) {
            continue;
        }
        if !visiting.insert(digest.clone()) {
            return Err("task_history_unavailable:capsule_lineage_cycle".into());
        }
        if nodes.len() >= max_dependencies {
            return Err("task_history_incomplete:dependency_limit".into());
        }
        let node = reader.read(&digest).map_err(history_error)?;
        let capsule = node.capsule.as_ref().ok_or(CHECKPOINT_FORMAT_RETIRED)?;
        let parents = checkpoint_format::lineage_parents(capsule)?;
        stack.push((digest.clone(), true));
        for (parent, _) in parents.into_iter().rev() {
            stack.push((parent.to_owned(), false));
        }
        nodes.insert(digest, capsule.clone());
    }
    let mut primary_digests = Vec::new();
    let mut at = head;
    loop {
        if primary_digests.len() >= max_primary {
            return Err("task_history_incomplete:node_limit".into());
        }
        let cap = nodes
            .get(at)
            .ok_or("task_history_unavailable:missing_member")?;
        primary_digests.push(at.to_owned());
        match primary_parent(cap) {
            Some(parent) => at = parent,
            None => break,
        }
    }
    // Partition, rather than retaining a second decoded copy of the primary
    // history alongside the complete dependency set.
    let primary = primary_digests
        .into_iter()
        .map(|digest| {
            let cap = nodes
                .remove(&digest)
                .expect("primary membership checked above");
            (digest, cap)
        })
        .collect();
    let mut dependencies: Vec<_> = nodes.into_iter().collect();
    dependencies.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(TaskClosure {
        primary: TaskChain {
            nodes: primary,
            read_bytes: reader.read_bytes,
        },
        dependencies,
    })
}

fn primary_parent(capsule: &Value) -> Option<&str> {
    if matches!(capsule["lineage"]["kind"].as_str(), Some("resume" | "join")) {
        capsule["lineage"]["parent_capsule_sha256"].as_str()
    } else {
        None
    }
}

fn history_error(error: String) -> String {
    if error.starts_with("task_history_incomplete:") {
        error
    } else {
        format!("task_history_unavailable:{error}")
    }
}

/// As `read_task_chain`, with a cumulative budget over the stored bytes of
/// every node read (the cache keeps nothing from the budget): a chain whose
/// nodes together exceed `max_bytes` is incomplete, never shortened.
pub(crate) fn read_task_chain_within(
    prefix: &Path,
    head: &str,
    max: usize,
    max_bytes: u64,
) -> Result<TaskChain, String> {
    read_primary_until(prefix, head, max, max_bytes, |_, _| false)
}

/// Membership query stops only after every requested digest has been reached;
/// it is not a complete-history claim. Every consumed node uses the same
/// reader, proof and parent-edge checks as full history.
pub(crate) fn read_task_members(
    prefix: &Path,
    head: &str,
    mut wanted: HashSet<String>,
) -> Result<HashMap<String, Value>, String> {
    if wanted.is_empty() {
        return Ok(HashMap::new());
    }
    let requested = wanted.clone();
    let chain = read_primary_until(
        prefix,
        head,
        TASK_HISTORY_NODES,
        TASK_HISTORY_BYTES,
        |digest, _| {
            wanted.remove(digest);
            wanted.is_empty()
        },
    )?;
    Ok(chain
        .nodes
        .into_iter()
        .filter(|(d, _)| requested.contains(d))
        .collect())
}

pub(super) fn read_primary_until(
    prefix: &Path,
    head: &str,
    max: usize,
    max_bytes: u64,
    mut stop: impl FnMut(&str, &Value) -> bool,
) -> Result<TaskChain, String> {
    let mut reader = Reader::new(prefix)?;
    reader.read_limit = max_bytes;
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut digest = head.to_owned();
    loop {
        if chain.len() >= max {
            return Err("task_history_incomplete:node_limit".into());
        }
        if !seen.insert(digest.clone()) {
            return Err("task_history_unavailable:capsule_lineage_cycle".into());
        }
        let node = reader.read(&digest).map_err(history_error)?;
        let capsule = node.capsule.as_ref().ok_or(CHECKPOINT_FORMAT_RETIRED)?;
        let parent = primary_parent(capsule).map(str::to_owned);
        let enough = stop(&digest, capsule);
        chain.push((digest, capsule.clone()));
        if enough {
            return Ok(TaskChain {
                nodes: chain,
                read_bytes: reader.read_bytes,
            });
        }
        match parent {
            Some(p) => digest = p,
            None => {
                return Ok(TaskChain {
                    nodes: chain,
                    read_bytes: reader.read_bytes,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint_store::tests::{capsule, raw};

    fn fixture() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "cord-query-chain-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        let root = p.join("workspace-checkpoints");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::canonicalize(p).unwrap()
    }
    fn put(prefix: &Path, c: &Value) -> String {
        let bytes = raw(c);
        let digest = checkpoint_format::digest(&bytes);
        let path = capsule_path_for_digest(&prefix.join("workspace-checkpoints"), &digest).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        digest
    }
    fn chain(prefix: &Path, n: usize) -> (String, Vec<String>) {
        let mut c = capsule("/repo/work", "node");
        let mut digests = vec![put(prefix, &c)];
        for i in 1..n {
            c["summary"] = json!(format!("node {i}"));
            c["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":digests.last().unwrap(), "parent_head":"b".repeat(40)});
            digests.push(put(prefix, &c));
        }
        (digests.last().unwrap().clone(), digests)
    }

    #[test]
    fn cumulative_byte_budget_refuses_a_chain_it_cannot_hold() {
        // W5 step 5 (F3): exactly the chain's bytes reads to the root; one
        // byte less is incomplete; the node limit is reported apart.
        let p = fixture();
        let (head, digests) = chain(&p, 4);
        let total: u64 = digests
            .iter()
            .map(|d| {
                fs::metadata(capsule_path_for_digest(&p.join("workspace-checkpoints"), d).unwrap())
                    .unwrap()
                    .len()
            })
            .sum();
        assert_eq!(
            read_task_chain_within(&p, &head, 4, total)
                .unwrap()
                .nodes
                .len(),
            4
        );
        assert_eq!(
            read_task_chain_within(&p, &head, 4, total - 1).unwrap_err(),
            "task_history_incomplete:byte_limit"
        );
        assert_eq!(
            read_task_chain_within(&p, &head, 3, total).unwrap_err(),
            "task_history_incomplete:node_limit"
        );
        fs::remove_dir_all(p).unwrap();
    }

    fn joined_fixture(p: &Path) -> (String, Vec<String>, String) {
        let mut parent = capsule("/repo/work", "parent root");
        parent["work_id"] = json!("work-00000000000000000000000000000001");
        let root = put(p, &parent);
        let mut fork = parent.clone();
        fork["work_id"] = json!("work-00000000000000000000000000000002");
        fork["lineage"] = json!({"kind":"fork", "parent_capsule_sha256":root,
            "parent_head":parent["workspace_identity"]["head"]});
        let fork_digest = put(p, &fork);
        let mut child = fork.clone();
        child["summary"] = json!("child progress");
        child["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":fork_digest,
            "parent_head":fork["workspace_identity"]["head"]});
        let child_digest = put(p, &child);
        let mut join = parent.clone();
        join["lineage"] = json!({"kind":"join", "parent_capsule_sha256":root,
            "parent_head":parent["workspace_identity"]["head"],
            "children":[{"work_id":child["work_id"], "capsule_sha256":child_digest}]});
        let head = put(p, &join);
        (
            head.clone(),
            vec![root, fork_digest.clone(), child_digest, head],
            fork_digest,
        )
    }

    #[test]
    fn closure_preserves_foreign_provenance_without_admitting_it_as_task_history() {
        let p = fixture();
        let (head, digests, _) = joined_fixture(&p);
        TEST_READ_TRACE.with(|t| *t.borrow_mut() = Some(Vec::new()));
        let closure = read_task_closure_within(&p, &head, 2, 4, u64::MAX).unwrap();
        let reads = TEST_READ_TRACE.with(|t| t.borrow_mut().take().unwrap());
        assert_eq!(closure.primary.nodes.len(), 2);
        assert_eq!(closure.dependencies.len(), 2);
        assert_eq!(closure.primary.nodes[1].0, digests[0]);
        assert_eq!(reads.len(), 4); // shared root read once, every edge still validated
        assert_eq!(
            closure.primary.read_bytes,
            digests
                .iter()
                .map(|d| {
                    fs::metadata(
                        capsule_path_for_digest(&p.join("workspace-checkpoints"), d).unwrap(),
                    )
                    .unwrap()
                    .len()
                })
                .sum::<u64>()
        );
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn closure_reads_beyond_a_valid_direct_child_and_rejects_its_broken_ancestor() {
        let p = fixture();
        let (head, _, fork) = joined_fixture(&p);
        let path = capsule_path_for_digest(&p.join("workspace-checkpoints"), &fork).unwrap();
        fs::write(path, b"{}").unwrap();
        // Ordinary queries check direct provenance and the primary chain.
        assert_eq!(read_task_chain(&p, &head, 2).unwrap().len(), 2);
        assert!(read_task_closure_within(&p, &head, 2, 4, u64::MAX)
            .unwrap_err()
            .contains("digest_mismatch"));
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn closure_limits_cover_all_dependencies_and_actual_bytes_before_reading() {
        let p = fixture();
        let (head, _, _) = joined_fixture(&p);
        let full = read_task_closure_within(&p, &head, 2, 4, u64::MAX).unwrap();
        let bytes = full.primary.read_bytes;
        assert!(read_task_closure_within(&p, &head, 2, 4, bytes).is_ok());
        assert_eq!(
            read_task_closure_within(&p, &head, 2, 4, bytes - 1).unwrap_err(),
            "task_history_incomplete:byte_limit"
        );
        assert_eq!(
            read_task_closure_within(&p, &head, 1, 4, bytes).unwrap_err(),
            "task_history_incomplete:node_limit"
        );
        TEST_READ_TRACE.with(|t| *t.borrow_mut() = Some(Vec::new()));
        assert_eq!(
            read_task_closure_within(&p, &head, 2, 1, bytes).unwrap_err(),
            "task_history_incomplete:dependency_limit"
        );
        let reads = TEST_READ_TRACE.with(|t| t.borrow_mut().take().unwrap());
        assert_eq!(reads.len(), 1); // refuse before opening the first extra parent
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn closure_cross_workspace_adoption_keeps_old_nodes_as_provenance_only() {
        let p = fixture();
        let mut old = capsule("/repo/old", "old root");
        old["work_id"] = json!("work-00000000000000000000000000000001");
        let old_root = put(&p, &old);
        let mut prior = old.clone();
        prior["summary"] = json!("old progress");
        prior["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":old_root,
            "parent_head":old["workspace_identity"]["head"]});
        let prior_head = put(&p, &prior);
        let mut adopted = capsule("/repo/new", "adopted");
        adopted["work_id"] = old["work_id"].clone();
        adopted["lineage"] = json!({"kind":"adopt", "parent_capsule_sha256":prior_head,
            "parent_head":prior["workspace_identity"]["head"]});
        let head = put(&p, &adopted);
        let closure = read_task_closure_within(&p, &head, 1, 3, u64::MAX).unwrap();
        assert_eq!(closure.primary.nodes.len(), 1);
        assert_eq!(closure.dependencies.len(), 2);
        fs::write(
            capsule_path_for_digest(&p.join("workspace-checkpoints"), &old_root).unwrap(),
            b"{}",
        )
        .unwrap();
        assert!(read_task_chain(&p, &head, 1).is_ok());
        assert!(read_task_closure_within(&p, &head, 1, 3, u64::MAX).is_err());
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn closure_uses_archive_fallback_and_still_checks_parent_head() {
        let p = fixture();
        let (head, digests, fork) = joined_fixture(&p);
        let root = p.join("workspace-checkpoints");
        let loose = capsule_path_for_digest(&root, &fork).unwrap();
        let archived = root.join("archive").join(&fork[7..]);
        fs::create_dir(root.join("archive")).unwrap();
        fs::set_permissions(root.join("archive"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::rename(loose.parent().unwrap(), &archived).unwrap();
        assert_eq!(
            read_task_closure_within(&p, &head, 2, 4, u64::MAX)
                .unwrap()
                .dependencies
                .len(),
            2
        );
        let mut join = read_verified_digest(&p, &head).unwrap();
        join["lineage"]["parent_head"] = json!("a".repeat(40));
        let bad = put(&p, &join);
        assert!(read_task_closure_within(&p, &bad, 2, 4, u64::MAX)
            .unwrap_err()
            .contains("parent_head_mismatch"));
        assert_eq!(digests.len(), 4);
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn ordinary_edges_do_not_build_rotation_digests() {
        let p = fixture();
        let (head, _) = chain(&p, 5);
        let mut reader = Reader::new(&p).unwrap();
        reader.read(&head).unwrap();
        assert!(reader.nodes.values().all(|n| n.rotation.get().is_none()));
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn rotation_is_lazy_cached_and_uses_the_original_content_rule() {
        let p = fixture();
        let parent = capsule("/repo/work", "unchanged content");
        let parent_digest = put(&p, &parent);
        let mut child = parent.clone();
        child["workspace_identity"]["repository_fingerprint"] =
            json!(format!("sha256:{}", "d".repeat(64)));
        child["lineage"] = json!({"kind":"resume", "parent_capsule_sha256":parent_digest,
            "parent_head":parent["workspace_identity"]["head"]});
        let head = put(&p, &child);
        let mut reader = Reader::new(&p).unwrap();
        reader.read(&head).unwrap();
        for (digest, c) in [(&head, &child), (&parent_digest, &parent)] {
            let n = &reader.nodes[digest];
            assert_eq!(
                n.rotation_digest().unwrap(),
                lineage_header(c, false).unwrap()["rotation_content_sha256"]
                    .as_str()
                    .unwrap()
            );
            assert!(n.rotation.get().is_some());
        }
        // Re-reading validates the edge again, but keeps the two computed hashes.
        let old = Rc::clone(&reader.nodes[&head]);
        reader.read(&head).unwrap();
        assert!(Rc::ptr_eq(&old, &reader.nodes[&head]));
        for field in ["summary", "fields", "workspace_identity"] {
            let mut bad = child.clone();
            match field {
                "summary" => bad["summary"] = json!("changed state"),
                "fields" => {
                    bad["fields"]["stage"] = json!({"state":"known","value":"changed state"})
                }
                _ => bad["workspace_identity"]["head"] = json!("e".repeat(40)),
            }
            let d = put(&p, &bad);
            assert_eq!(
                reader.read(&d).err().unwrap(),
                "checkpoint_lineage_identity_mismatch"
            );
            assert!(read_verified_digest(&p, &d).is_err());
        }
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn exact_root_limit_succeeds_more_history_and_corruption_refuse() {
        let p = fixture();
        let (head, digests) = chain(&p, 4);
        assert_eq!(read_task_chain(&p, &head, 4).unwrap().len(), 4);
        assert_eq!(
            read_task_chain(&p, &head, 3).unwrap_err(),
            "task_history_incomplete:node_limit"
        );
        let root_path =
            capsule_path_for_digest(&p.join("workspace-checkpoints"), &digests[0]).unwrap();
        fs::write(root_path, b"corrupt").unwrap();
        assert!(read_task_chain(&p, &head, 4)
            .unwrap_err()
            .contains("parent_capsule_digest_mismatch"));
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn query_reads_each_node_once_and_rechecks_next_request() {
        let p = fixture();
        let (head, digests) = chain(&p, 5);
        TEST_READ_TRACE.with(|t| *t.borrow_mut() = Some(Vec::new()));
        let result = read_task_chain(&p, &head, 5).unwrap();
        let reads = TEST_READ_TRACE.with(|t| t.borrow_mut().take().unwrap());
        assert_eq!(result.len(), 5);
        assert_eq!(reads.len(), 5);
        for d in &digests {
            let path = capsule_path_for_digest(&p.join("workspace-checkpoints"), d).unwrap();
            assert_eq!(reads.iter().filter(|(x, _)| x == &path).count(), 1);
        }
        let path = capsule_path_for_digest(&p.join("workspace-checkpoints"), &digests[1]).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let i = bytes.iter().position(|b| *b == b'b').unwrap();
        bytes[i] = b'a';
        fs::write(&path, bytes).unwrap();
        assert!(read_task_chain(&p, &head, 5).is_err());
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn retention_exhaustion_reloads_without_rejecting_valid_history() {
        let p = fixture();
        let (head, _) = chain(&p, 3);
        let mut reader = Reader::new(&p).unwrap();
        let node = reader.read(&head).unwrap();
        for i in 0..4096 {
            reader.nodes.insert(format!("unused-{i}"), Rc::clone(&node));
        }
        reader.nodes.remove(&head);
        assert!(reader.read(&head).is_ok());
        assert!(reader.nodes.len() < 4096);
        reader.nodes.clear();
        reader.bytes = MAX_LINEAGE_BYTES;
        assert!(reader.read(&head).is_ok());
        assert!(reader.bytes < MAX_LINEAGE_BYTES);
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn reused_parent_still_checks_every_edge_and_archive() {
        let p = fixture();
        let (head, _) = chain(&p, 2);
        let c = read_verified_digest(&p, &head).unwrap();
        let mut bad = c.clone();
        bad["lineage"]["parent_head"] = json!("d".repeat(40));
        let bad_head = put(&p, &bad);
        let mut reader = Reader::new(&p).unwrap();
        reader.read(&head).unwrap();
        assert_eq!(
            reader.read(&bad_head).err().unwrap(),
            "parent_head_mismatch"
        );
        let mut wrong = c.clone();
        wrong["work_id"] = json!("work-00000000000000000000000000000001");
        let wrong_head = put(&p, &wrong);
        assert_eq!(
            reader.read(&wrong_head).err().unwrap(),
            "checkpoint_lineage_identity_mismatch"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn fork_is_a_complete_task_root_but_foreign_edges_are_verified() {
        let p = fixture();
        let mut parent = capsule("/repo/work", "source");
        parent["work_id"] = json!("work-00000000000000000000000000000001");
        let parent_digest = put(&p, &parent);
        let mut fork = parent.clone();
        fork["work_id"] = json!("work-00000000000000000000000000000002");
        fork["lineage"] = json!({"kind":"fork", "parent_capsule_sha256":parent_digest,
            "parent_head":parent["workspace_identity"]["head"]});
        let head = put(&p, &fork);
        assert_eq!(read_task_chain(&p, &head, 1).unwrap().len(), 1);
        let fork_bytes = raw(&fork).len() as u64;
        let parent_bytes = raw(&parent).len() as u64;
        assert_eq!(
            read_task_chain_within(&p, &head, 1, fork_bytes).unwrap_err(),
            "task_history_incomplete:byte_limit"
        );
        assert_eq!(
            read_task_chain_within(&p, &head, 1, fork_bytes + parent_bytes)
                .unwrap()
                .read_bytes,
            fork_bytes + parent_bytes
        );
        fork["work_id"] = parent["work_id"].clone();
        let bad = put(&p, &fork);
        assert!(read_task_chain(&p, &bad, 1)
            .unwrap_err()
            .contains("checkpoint_lineage_identity_mismatch"));
        // Join children are checked even though they do not enter the primary task history.
        let mut joined = parent.clone();
        joined["lineage"] = json!({"kind":"join", "parent_capsule_sha256":parent_digest,
            "parent_head":parent["workspace_identity"]["head"],
            "children":[{"work_id":"work-00000000000000000000000000000002", "capsule_sha256":head}]});
        let joined_digest = put(&p, &joined);
        assert_eq!(read_task_chain(&p, &joined_digest, 2).unwrap().len(), 2);
        let joined_bytes = raw(&joined).len() as u64;
        let all_bytes = joined_bytes + parent_bytes + fork_bytes;
        assert_eq!(
            read_task_chain_within(&p, &joined_digest, 2, all_bytes - 1).unwrap_err(),
            "task_history_incomplete:byte_limit"
        );
        let read = read_task_chain_within(&p, &joined_digest, 2, all_bytes).unwrap();
        assert_eq!(read.nodes.len(), 2);
        assert_eq!(read.read_bytes, all_bytes);
        joined["lineage"]["children"][0]["work_id"] =
            json!("work-00000000000000000000000000000003");
        let bad = put(&p, &joined);
        assert!(read_task_chain(&p, &bad, 2)
            .unwrap_err()
            .contains("checkpoint_lineage_identity_mismatch"));
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn eviction_cannot_refund_the_actual_source_budget() {
        let p = fixture();
        let (head, _) = chain(&p, 1);
        let mut r = Reader::new(&p).unwrap();
        let n = r.read(&head).unwrap().bytes;
        r.read_limit = n;
        assert!(r.read(&head).is_ok()); // no I/O on a cache hit
        r.nodes.clear();
        r.bytes = 0;
        assert_eq!(
            r.read(&head).err().unwrap(),
            "task_history_incomplete:byte_limit"
        );
        assert_eq!(r.read_bytes, n);
        fs::remove_dir_all(p).unwrap();
    }
}
