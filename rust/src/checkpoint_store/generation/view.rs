//! Chain view (`task-view/v2`): what a report, a history window and the
//! experience export take from every node of a task's primary chain, kept in
//! segments so they read a few small files instead of every original
//! (`docs/contracts/task-report-v0.md`, "Chain view").
//!
//! Display only: nothing here authorizes anything. Besides what the report
//! shows, an entry carries, copied verbatim from its capsule, the fields the
//! membership reading of a registered task takes from every node, so that
//! reading runs unchanged over a chain taken from the view.
//! Each capsule has a body
//! holding the entries since the last sealed segment (itself included, at
//! most `SEGMENT`); a full body is a sealed segment and the next capsule
//! starts a new one. A body is derived only from its capsule and its parent's
//! verified body, and names its parent and its last sealed segment by digest.
//! It lives beside the generation and history facts under the same lock,
//! durability and audit, and answers in full or not at all.
use super::history::{healthy, pair, pair_from, seal, sealed};
use super::*;

const RULE: &str = "task-view/v2";
/// The directory keeps its first name: `task-view/v1` bodies were written
/// only by unreleased builds; here they read as cold and are replaced.
pub(super) const SUB: &str = "view-v1";
/// Copied verbatim into an entry when the capsule has them: everything
/// `Members::from_chain` and the address check read from a node.
const MEMBER: [&str; 4] = [
    "work_id",
    "task_address",
    "workspace_identity",
    "basis_provider",
];
const SEGMENT: usize = 64;
const BODY_MAX: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    digest: String,
    /// Obligations open in the primary parent and not here, in the parent's
    /// order: what this capsule closed. Empty at the task's root.
    closed: Vec<Value>,
    /// `lineage.children` as stored, or null.
    children: Value,
    /// `lineage.kind` as stored, or null.
    kind: Value,
    /// The capsule's `MEMBER` fields; `None` when equal to those of the
    /// entry before it in the same body.
    member: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
struct Body {
    head: String,
    nodes: u64,
    root: String,
    /// Primary parent: capsule digest and the digest of its body.
    parent: Option<(String, String)>,
    /// Head of the last sealed segment before this body's entries.
    sealed: Option<(String, String)>,
    /// The head's own open obligations: what its child's `closed` is cut from.
    open: Vec<Value>,
    /// The head's own `MEMBER` fields: what its child's entry is compared with.
    member: Value,
    /// Oldest first; the last one is the head.
    entries: Vec<Entry>,
}

/// What one capsule contributes.
pub(super) struct Extract {
    parent: Option<String>,
    open: Vec<Value>,
    children: Value,
    kind: Value,
    member: Value,
}

pub(super) fn extract(capsule: &Value) -> Result<Extract, String> {
    Ok(Extract {
        parent: parent(capsule)?.map(str::to_owned),
        // The report's own reading of the field: one rule, one place.
        open: crate::task_report::known_list(capsule, "unresolved"),
        children: capsule["lineage"]["children"].clone(),
        kind: capsule["lineage"]["kind"].clone(),
        member: Value::Object(
            MEMBER
                .iter()
                .filter_map(|k| Some(((*k).to_owned(), capsule.get(*k)?.clone())))
                .collect(),
        ),
    })
}

/// Each entry of a body with its own `MEMBER` fields, oldest first.
fn members(b: &Body) -> Option<Vec<(&Entry, &Value)>> {
    let mut current = None;
    b.entries
        .iter()
        .map(|e| {
            if let Some(own) = &e.member {
                current = Some(own);
            }
            Some((e, current?))
        })
        .collect()
}

fn body_raw(b: &Body) -> Result<(String, Vec<u8>), String> {
    let entries: Vec<Value> = b
        .entries
        .iter()
        .map(|e| json!([e.digest, e.closed, e.children, e.kind, e.member]))
        .collect();
    let (sha, raw) = seal(
        &json!({"rule":RULE,"head":b.head,"nodes":b.nodes,"root":b.root,
        "parent":pair(&b.parent),"sealed":pair(&b.sealed),"open":b.open,"member":b.member,
        "entries":entries}),
    )?;
    if raw.len() as u64 > BODY_MAX {
        return Err("task_view_body_too_large".into());
    }
    Ok((sha, raw))
}

fn body_from(raw: &[u8], digest: &str) -> Option<(Body, String)> {
    let (body, sha) = sealed(raw, digest, RULE)?;
    let entries = body["entries"]
        .as_array()?
        .iter()
        .map(|e| {
            let digest = e[0].as_str()?;
            require_digest(digest).ok()?;
            Some(Entry {
                digest: digest.to_owned(),
                closed: e[1].as_array()?.clone(),
                children: e[2].clone(),
                kind: e[3].clone(),
                member: match &e[4] {
                    Value::Null => None,
                    own @ Value::Object(_) => Some(own.clone()),
                    _ => return None,
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let root = body["root"].as_str()?.to_owned();
    require_digest(&root).ok()?;
    let b = Body {
        head: digest.to_owned(),
        nodes: body["nodes"].as_u64()?,
        root,
        parent: pair_from(&body["parent"])?,
        sealed: pair_from(&body["sealed"])?,
        open: body["open"].as_array()?.clone(),
        member: body["member"].as_object().map(|_| body["member"].clone())?,
        entries,
    };
    let count = b.entries.len() as u64;
    if count == 0
        || count > SEGMENT as u64
        || count > b.nodes
        || b.entries.last()?.digest != b.head
        || (b.nodes == 1) != b.parent.is_none()
        || (count == b.nodes) != b.sealed.is_none()
        || (b.nodes == 1 && b.root != b.head)
        || members(&b)?.last()?.1 != &b.member
    {
        return None;
    }
    Some((b, sha))
}

/// The body of `digest`; `parent` must already be verified by the caller.
fn derive(digest: &str, e: &Extract, parent: Option<&(Body, String)>) -> Result<Body, String> {
    if e.parent.as_deref() != parent.map(|(p, _)| p.head.as_str()) {
        return Err("task_view_parent_mismatch".into());
    }
    let entry = Entry {
        digest: digest.to_owned(),
        closed: parent.map_or_else(Vec::new, |(p, _)| {
            p.open
                .iter()
                .filter(|item| !e.open.contains(item))
                .cloned()
                .collect()
        }),
        children: e.children.clone(),
        kind: e.kind.clone(),
        member: Some(e.member.clone()),
    };
    let (sealed, entries) = match parent {
        None => (None, vec![entry]),
        Some((p, sha)) if p.entries.len() == SEGMENT => {
            (Some((p.head.clone(), sha.clone())), vec![entry])
        }
        Some((p, _)) => {
            let mut entries = p.entries.clone();
            // A body is read on its own: only its first entry must carry them.
            entries.push(Entry {
                member: (p.member != e.member).then(|| e.member.clone()),
                ..entry
            });
            (p.sealed.clone(), entries)
        }
    };
    Ok(Body {
        head: digest.to_owned(),
        nodes: parent.map_or(1, |(p, _)| p.nodes + 1),
        root: parent.map_or_else(|| digest.to_owned(), |(p, _)| p.root.clone()),
        parent: parent.map(|(p, sha)| (p.head.clone(), sha.clone())),
        sealed,
        open: e.open.clone(),
        member: e.member.clone(),
        entries,
    })
}

fn directory(root: &Path) -> PathBuf {
    root.join(DIRECTORY).join(SUB)
}

fn file(dir: &Path, digest: &str) -> Option<PathBuf> {
    require_digest(digest).ok()?;
    Some(dir.join(format!("{}.json", &digest[7..])))
}

fn stored(dir: &Path, digest: &str) -> Option<(Body, String)> {
    body_from(
        &read_private_file(&file(dir, digest)?, BODY_MAX).ok()?,
        digest,
    )
}

/// Derive and store the body of one capsule whose generation fact exists.
fn build(root: &Path, digest: &str, capsule: &Value) -> Result<(), String> {
    get(root, digest).ok_or("task_view_generation_cold")?;
    let dir = directory(root);
    let parent = match parent(capsule)? {
        Some(p) => Some(stored(&dir, p).ok_or("task_view_parent_cold")?),
        None => None,
    };
    let body = derive(digest, &extract(capsule)?, parent.as_ref())?;
    if stored(&dir, digest).is_some_and(|(old, _)| old == body) {
        return Ok(());
    }
    ensure_private_dir(&dir)?;
    let path = file(&dir, digest).ok_or("capsule_digest_invalid")?;
    atomic_replace(&path, &body_raw(&body)?.1, &mut false)?;
    crate::timing::count("view.body_writes", 1);
    Ok(())
}

/// After a publication, once the generation fact has been written.
pub(super) fn published(prefix: &Path, digest: &str, capsule: &Value) {
    let result = (|| -> Result<(), String> {
        let root = root(prefix)?;
        let _guard = healthy(&root).ok_or("task_view_audit_busy")?;
        build(&root, digest, capsule)
    })();
    if result.is_err() {
        crate::timing::count("view.publication_skips", 1);
    }
}

/// After a strict read of a whole primary chain (head first): store the
/// bodies it implies, root first, stopping at the first that cannot be.
pub(crate) fn settle(prefix: &Path, chain: &[(String, Value)]) {
    let Ok(root) = root(prefix) else {
        crate::timing::count("view.settle_stops", 1);
        return;
    };
    let Some(_guard) = healthy(&root) else {
        crate::timing::count("view.settle_stops", 1);
        return;
    };
    for (digest, capsule) in chain.iter().rev() {
        if build(&root, digest, capsule).is_err() {
            crate::timing::count("view.settle_stops", 1);
            return;
        }
    }
}

/// A task's primary chain as its consumers read it, head first.
pub(crate) struct Chain {
    /// The head and the root are the stored capsules; a node between them
    /// carries its `lineage.kind`, its `lineage.children` and its `MEMBER`
    /// fields, each as stored.
    pub nodes: Vec<(String, Value)>,
    /// Per node, head first: the obligations it closed.
    pub closed: Vec<Vec<Value>>,
}

/// What each node closed, computed from whole capsules: the strict reading
/// the view is checked against, and the one used when there is no view.
pub(crate) fn closed_from(chain: &[(String, Value)]) -> Vec<Vec<Value>> {
    let open = |c: &Value| crate::task_report::known_list(c, "unresolved");
    let mut closed: Vec<Vec<Value>> = chain
        .windows(2)
        .map(|pair| {
            let newer = open(&pair[0].1);
            open(&pair[1].1)
                .into_iter()
                .filter(|item| !newer.contains(item))
                .collect()
        })
        .collect();
    if !chain.is_empty() {
        closed.push(Vec::new());
    }
    closed
}

/// The chain under `head` from its view, when the view answers in full;
/// `None` sends the caller to the strict chain read. A chain longer than
/// `max_nodes` is the strict read's to refuse, warm or cold alike.
pub(crate) fn chain(prefix: &Path, head: &str, capsule: &Value, max_nodes: usize) -> Option<Chain> {
    let root = root(prefix).ok()?;
    let _guard = healthy(&root)?;
    let facts = get(&root, head)?;
    let dir = directory(&root);
    let (top, _) = stored(&dir, head)?;
    // The body agrees with the head's generation fact on depth and root.
    if top.nodes != facts.nodes || top.root != facts.generation || top.nodes > max_nodes as u64 {
        return None;
    }
    // The body is the one of this very capsule.
    let e = extract(capsule).ok()?;
    if e.open != top.open
        || e.member != top.member
        || e.parent.as_deref() != top.parent.as_ref().map(|(d, _)| d.as_str())
    {
        return None;
    }
    let (total, task_root) = (top.nodes, top.root.clone());
    let mut entries: Vec<(Entry, Value)> = Vec::new();
    let mut at = top;
    loop {
        entries.extend(
            members(&at)?
                .into_iter()
                .rev()
                .map(|(e, m)| (e.clone(), m.clone())),
        );
        let Some((digest, sha)) = at.sealed.clone() else {
            break;
        };
        let (below, found) = stored(&dir, &digest)?;
        if found != sha
            || below.entries.len() != SEGMENT
            || below.nodes + at.entries.len() as u64 != at.nodes
        {
            return None;
        }
        at = below;
    }
    if entries.len() as u64 != total || entries.last()?.0.digest != task_root {
        return None;
    }
    let last = entries.len() - 1;
    let mut nodes = Vec::with_capacity(entries.len());
    let mut closed = Vec::with_capacity(entries.len());
    for (index, (entry, member)) in entries.into_iter().enumerate() {
        let value = if index == 0 {
            capsule.clone()
        } else if index == last {
            read_verified_digest(prefix, &entry.digest).ok()?
        } else {
            let mut node = member;
            let mut lineage = serde_json::Map::new();
            for (key, value) in [("kind", &entry.kind), ("children", &entry.children)] {
                if !value.is_null() {
                    lineage.insert(key.into(), value.clone());
                }
            }
            node["lineage"] = Value::Object(lineage);
            node
        };
        nodes.push((entry.digest, value));
        closed.push(entry.closed);
    }
    crate::timing::count("view.hits", 1);
    Some(Chain { nodes, closed })
}

/// Audit: every stored body of the audited nodes must equal what the
/// original bytes read in this invocation derive. The first failure is
/// returned with the capsule it was found at.
pub(super) fn audit(
    root: &Path,
    nodes: &HashMap<String, (u64, Extract)>,
) -> Result<u64, (String, String)> {
    let dir = directory(root);
    if !path_exists(&dir).map_err(|e| (String::new(), e))? {
        return Ok(0);
    }
    let mut derived: HashMap<String, (Body, String)> = HashMap::new();
    let mut ordered: Vec<_> = nodes.iter().collect();
    ordered.sort_by_key(|(_, (count, _))| *count);
    let mut checked = 0;
    for (digest, (_, e)) in ordered {
        let step = (|| -> Result<u64, String> {
            strict_dir(&dir, Some(0o700))?;
            let path = file(&dir, digest).ok_or("capsule_digest_invalid")?;
            let present = path_exists(&path)?;
            // A node the view never holds (a body over the size limit, and
            // every node above it) is no failure unless a body is stored.
            let sealed = match &e.parent {
                Some(p) => derived.get(p).map(Some),
                None => Some(None),
            }
            .and_then(|parent| {
                let body = derive(digest, e, parent).ok()?;
                let (sha, raw) = body_raw(&body).ok()?;
                Some((body, sha, raw))
            });
            let Some((body, sha, raw)) = sealed else {
                return if present {
                    Err("view_body_underivable".into())
                } else {
                    Ok(0)
                };
            };
            if present && read_private_file(&path, BODY_MAX).ok().as_ref() != Some(&raw) {
                return Err("view_body_mismatch".into());
            }
            derived.insert(digest.clone(), (body, sha));
            Ok(u64::from(present))
        })();
        checked += step.map_err(|e| (digest.clone(), e))?;
    }
    Ok(checked)
}

/// A body that is whole and sealed but no longer says what its capsule did:
/// the oldest entry of `head`'s body loses `key` from its member fields, the
/// entries after it keep theirs. False when the body has no such entry.
#[cfg(test)]
pub(crate) fn rewrite_without(prefix: &Path, head: &str, key: &str) -> bool {
    let root = root(prefix).unwrap();
    let dir = directory(&root);
    let Some((mut body, _)) = stored(&dir, head) else {
        return false;
    };
    if body.entries.len() < 3 || body.sealed.is_none() {
        return false;
    }
    let kept = body.entries[0].member.clone().unwrap();
    if kept.get(key).is_none() {
        return false;
    }
    body.entries[0]
        .member
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove(key);
    if body.entries[1].member.is_none() {
        body.entries[1].member = Some(kept);
    }
    let path = file(&dir, head).unwrap();
    fs::write(&path, body_raw(&body).unwrap().1).unwrap();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint_store::tests::{capsule, raw, test_prefix};

    fn write(p: &Path, c: &Value) -> String {
        let bytes = raw(c);
        let id = checkpoint_format::digest(&bytes);
        let file = capsule_path_for_digest(&p.join("workspace-checkpoints"), &id).unwrap();
        ensure_private_dir(file.parent().unwrap()).unwrap();
        write_exclusive(&file, &bytes).unwrap();
        id
    }

    /// Obligations that close, reopen and close again along the chain; now
    /// and then the field is not known at all.
    fn open_at(i: usize) -> Value {
        if i % 17 == 16 {
            return json!({"state":"unknown","reason":"test"});
        }
        let items: Vec<Value> = (0..6)
            .filter(|j| ((i + j * 3) / 5) % 2 == 0)
            .map(|j| json!(format!("obligation {j}")))
            .chain((i % 4 == 0).then(|| json!(format!("only at {i}"))))
            .collect();
        json!({"state":"known","value":items})
    }

    /// A stored chain, head first, with its generation facts settled.
    fn fixture(n: usize) -> (PathBuf, Vec<(String, Value)>) {
        let p = test_prefix("chain-view");
        ensure_private_dir(&p.join("workspace-checkpoints")).unwrap();
        let mut chain: Vec<(String, Value)> = vec![];
        for i in 0..n {
            let mut c = capsule("/repo/work", &format!("node {i}"));
            if let Some((parent, _)) = chain.first() {
                c["lineage"] = json!({"kind":"resume","parent_capsule_sha256":parent,
                    "parent_head":"b".repeat(40)});
            }
            c["fields"]["unresolved"] = open_at(i);
            let id = write(&p, &c);
            chain.insert(0, (id, c));
        }
        let (head, c) = &chain[0];
        resolve(&p, &json!({"digest":head,"capsule":c})).unwrap();
        (p, chain)
    }

    /// What membership reads from a node is in the view exactly as stored,
    /// where it is absent, where it appears and where it goes again. (The
    /// fields a registration sets are compared over real registered chains
    /// in `repo_task`.)
    #[test]
    fn a_node_between_head_and_root_carries_its_member_fields_as_stored() {
        let p = test_prefix("chain-view-member");
        ensure_private_dir(&p.join("workspace-checkpoints")).unwrap();
        let mut chain: Vec<(String, Value)> = vec![];
        for i in 0..150 {
            let mut c = capsule("/repo/work", &format!("node {i}"));
            if let Some((parent, _)) = chain.first() {
                c["lineage"] = json!({"kind":"resume","parent_capsule_sha256":parent,
                    "parent_head":"b".repeat(40)});
            }
            if (20..90).contains(&i) {
                c["basis_provider"] = json!("git");
            } else {
                c.as_object_mut().unwrap().remove("basis_provider");
            }
            let id = write(&p, &c);
            chain.insert(0, (id, c));
        }
        let (head, c) = &chain[0];
        resolve(&p, &json!({"digest":head,"capsule":c})).unwrap();
        settle(&p, &chain);
        for at in [0, 1, 37, 64, 85, 149 - 2] {
            let strict = &chain[at..];
            let view = viewed(&p, &chain, at).unwrap();
            assert_eq!(view.nodes.len(), strict.len());
            for (seen, (_, original)) in view.nodes.iter().zip(strict) {
                // Named here, not taken from `MEMBER`: this is what the list must hold.
                for key in [
                    "work_id",
                    "task_address",
                    "workspace_identity",
                    "basis_provider",
                ] {
                    assert_eq!(seen.1.get(key), original.get(key), "{key} at head {at}");
                }
                assert_eq!(seen.1["lineage"]["kind"], original["lineage"]["kind"]);
                assert_eq!(
                    seen.1["lineage"]["children"],
                    original["lineage"]["children"]
                );
            }
        }
        // Stored once where it does not change: a body is far smaller than
        // its entries' fields written out for each.
        let body = stored(&directory(&p.join("workspace-checkpoints")), &chain[20].0)
            .unwrap()
            .0;
        assert!(body.entries.iter().filter(|e| e.member.is_some()).count() < body.entries.len());
    }

    fn restore(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn viewed(p: &Path, chain: &[(String, Value)], at: usize) -> Option<Chain> {
        super::chain(p, &chain[at].0, &chain[at].1, 8000)
    }

    #[test]
    fn the_view_equals_the_strict_chain_at_every_head() {
        let (p, chain) = fixture(200);
        assert!(
            viewed(&p, &chain, 0).is_none(),
            "a cold view answers nothing"
        );
        settle(&p, &chain);
        for at in 0..chain.len() {
            let strict = &chain[at..];
            let view = viewed(&p, &chain, at).unwrap_or_else(|| panic!("head {at}"));
            let digests: Vec<_> = view.nodes.iter().map(|(d, _)| d).collect();
            assert_eq!(
                digests,
                strict.iter().map(|(d, _)| d).collect::<Vec<_>>(),
                "{at}"
            );
            assert_eq!(view.closed, closed_from(strict), "closed at head {at}");
            assert_eq!(view.nodes[0].1, strict[0].1, "the head is the capsule");
            assert_eq!(
                view.nodes.last().unwrap().1,
                strict.last().unwrap().1,
                "so is the root"
            );
        }
        // Reopened and repeated closures are in the fixture.
        let all: Vec<Value> = closed_from(&chain).into_iter().flatten().collect();
        assert!(all.iter().filter(|i| **i == json!("obligation 0")).count() > 2);
        // Whole segments are shared: bodies at 64, 128 and 192 nodes are full.
        let dir = directory(&root(&p).unwrap());
        let n = chain.len();
        for (nodes, entries) in [(1, 1), (64, 64), (65, 1), (128, 64), (129, 1), (200, 8)] {
            let (body, _) = stored(&dir, &chain[n - nodes].0).unwrap();
            assert_eq!((body.nodes as usize, body.entries.len()), (nodes, entries));
        }
    }

    #[test]
    fn publication_derives_the_same_bodies_as_a_settle() {
        let (p, chain) = fixture(70);
        for (digest, capsule) in chain.iter().rev() {
            published(&p, digest, capsule);
        }
        let dir = directory(&root(&p).unwrap());
        let read = |d: &String| fs::read(file(&dir, d).unwrap()).unwrap();
        let one_by_one: Vec<_> = chain.iter().map(|(d, _)| read(d)).collect();
        fs::remove_dir_all(&dir).unwrap();
        settle(&p, &chain);
        assert_eq!(
            one_by_one,
            chain.iter().map(|(d, _)| read(d)).collect::<Vec<_>>()
        );
        // No generation fact, no body: the view stops there and above.
        let r = root(&p).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_file(path(&r, &chain[chain.len() - 1 - 20].0).unwrap()).unwrap();
        settle(&p, &chain);
        assert!(stored(&dir, &chain[chain.len() - 1 - 19].0).is_some());
        assert!(stored(&dir, &chain[chain.len() - 1 - 20].0).is_none());
        assert!(viewed(&p, &chain, 0).is_none());
    }

    #[test]
    fn a_changed_missing_or_foreign_segment_answers_nothing() {
        let (p, chain) = fixture(150);
        settle(&p, &chain);
        let dir = directory(&root(&p).unwrap());
        let n = chain.len();
        assert!(viewed(&p, &chain, 0).is_some());
        // The sealed segments under the head: at 128 and at 64 nodes.
        for nodes in [128, 64] {
            let path = file(&dir, &chain[n - nodes].0).unwrap();
            let genuine = fs::read(&path).unwrap();
            let (body, _) = stored(&dir, &chain[n - nodes].0).unwrap();
            // An entry dropped, an entry's digest swapped for a neighbour's,
            // what it closed emptied: each is sealed, none is the one named.
            let mut dropped = body.clone();
            dropped.entries.remove(3);
            let mut swapped = body.clone();
            swapped.entries.swap(3, 4);
            let mut emptied = body.clone();
            for e in &mut emptied.entries {
                e.closed.clear();
            }
            for forged in [dropped, swapped, emptied] {
                if forged == body {
                    continue;
                }
                restore(&path, &seal_unchecked(&forged));
                assert!(viewed(&p, &chain, 0).is_none(), "{nodes}");
            }
            fs::remove_file(&path).unwrap();
            assert!(viewed(&p, &chain, 0).is_none(), "{nodes} missing");
            restore(&path, &genuine);
            assert!(viewed(&p, &chain, 0).is_some());
        }
        // Another task's sealed segment, genuine in itself.
        let (q, other) = fixture(70);
        settle(&q, &other);
        let foreign =
            fs::read(file(&directory(&root(&q).unwrap()), &other[other.len() - 64].0).unwrap())
                .unwrap();
        let path = file(&dir, &chain[n - 128].0).unwrap();
        let genuine = fs::read(&path).unwrap();
        restore(&path, &foreign);
        assert!(viewed(&p, &chain, 0).is_none());
        restore(&path, &genuine);
        // The head body must be the one of the capsule asked for.
        let head = file(&dir, &chain[0].0).unwrap();
        let genuine = fs::read(&head).unwrap();
        fs::remove_file(&head).unwrap();
        assert!(viewed(&p, &chain, 0).is_none());
        restore(&head, &genuine);
        let mut other_open = chain[0].1.clone();
        other_open["fields"]["unresolved"] = json!({"state":"known","value":["something else"]});
        assert!(super::chain(&p, &chain[0].0, &other_open, 8000).is_none());
        // Longer than the reader admits: the strict read's to refuse.
        assert!(super::chain(&p, &chain[0].0, &chain[0].1, n).is_some());
        assert!(super::chain(&p, &chain[0].0, &chain[0].1, n - 1).is_none());
        // An ancestor's body dressed as the head's: consistent in itself and
        // with the capsule, but shorter than the head's generation fact says.
        let (real, _) = stored(&dir, &chain[0].0).unwrap();
        let (mut shorter, _) = stored(&dir, &chain[5].0).unwrap();
        shorter.head = real.head.clone();
        shorter.entries.last_mut().unwrap().digest = real.head.clone();
        shorter.open = real.open.clone();
        shorter.parent = real.parent.clone();
        restore(&head, &seal_unchecked(&shorter));
        assert!(
            stored(&dir, &chain[0].0).is_some(),
            "the forged body is well formed"
        );
        assert!(viewed(&p, &chain, 0).is_none());
        restore(&head, &genuine);
        assert!(viewed(&p, &chain, 0).is_some());
    }

    fn seal_unchecked(b: &Body) -> Vec<u8> {
        let entries: Vec<Value> = b
            .entries
            .iter()
            .map(|e| json!([e.digest, e.closed, e.children, e.kind, e.member]))
            .collect();
        seal(
            &json!({"rule":RULE,"head":b.head,"nodes":b.nodes,"root":b.root,
            "parent":pair(&b.parent),"sealed":pair(&b.sealed),"open":b.open,"member":b.member,
        "entries":entries}),
        )
        .unwrap()
        .1
    }

    #[test]
    fn the_audit_finds_a_rewritten_body_and_the_failure_stops_the_view() {
        let (p, chain) = fixture(90);
        settle(&p, &chain);
        let dir = directory(&root(&p).unwrap());
        super::super::audit(&p).unwrap();
        // A head body rewritten to close nothing is self-consistent on read.
        let path = file(&dir, &chain[0].0).unwrap();
        let (mut body, _) = stored(&dir, &chain[0].0).unwrap();
        for e in &mut body.entries {
            e.closed.clear();
        }
        restore(&path, &seal_unchecked(&body));
        let forged = viewed(&p, &chain, 0).unwrap();
        assert_ne!(forged.closed, closed_from(&chain));
        let failure = super::super::audit(&p).unwrap_err();
        assert!(
            failure.contains("view_body_mismatch") && failure.contains(SUB),
            "{failure}"
        );
        assert!(
            viewed(&p, &chain, 0).is_none(),
            "a remembered failure stops the view"
        );
        assert!(super::super::audit(&p).is_err());
        fs::remove_dir_all(&dir).unwrap();
        super::super::audit(&p).unwrap();
        settle(&p, &chain);
        assert_eq!(viewed(&p, &chain, 0).unwrap().closed, closed_from(&chain));
    }

    #[test]
    fn joined_children_and_the_root_rule_are_kept() {
        let id = |c: char| format!("sha256:{}", c.to_string().repeat(64));
        let node = |parent: Option<&str>, open: &[&str], children: Value| Extract {
            parent: parent.map(str::to_owned),
            open: open.iter().map(|s| json!(s)).collect(),
            children,
            kind: json!(if parent.is_some() {
                "resume"
            } else {
                "independent"
            }),
            member: json!({"work_id":"work-x"}),
        };
        let sealed = |b: Body| {
            let sha = body_raw(&b).unwrap().0;
            (b, sha)
        };
        // A root closes nothing, whatever it holds (a fork's base is not its parent).
        let root = sealed(derive(&id('1'), &node(None, &["a", "b"], Value::Null), None).unwrap());
        assert!(root.0.entries[0].closed.is_empty());
        let children = json!([{"work_id":"work-x","capsule_sha256":id('9')}]);
        let joined = sealed(
            derive(
                &id('2'),
                &node(Some(&id('1')), &["b"], children.clone()),
                Some(&root),
            )
            .unwrap(),
        );
        assert_eq!(joined.0.entries[1].closed, vec![json!("a")]);
        assert_eq!(joined.0.entries[1].children, children);
        // Reopened and closed again: both closures are recorded, in order.
        let reopened = sealed(
            derive(
                &id('3'),
                &node(Some(&id('2')), &["a", "b"], Value::Null),
                Some(&joined),
            )
            .unwrap(),
        );
        assert!(reopened.0.entries[2].closed.is_empty());
        let again = derive(
            &id('4'),
            &node(Some(&id('3')), &[], Value::Null),
            Some(&reopened),
        )
        .unwrap();
        assert_eq!(again.entries[3].closed, vec![json!("a"), json!("b")]);
        assert!(derive(
            &id('5'),
            &node(Some(&id('8')), &[], Value::Null),
            Some(&root)
        )
        .is_err());
        // A body over the size limit is never stored, nor is any above it:
        // the audit passes over them, and fails only if one is stored.
        let p = test_prefix("chain-view-oversize");
        ensure_private_dir(&p.join("workspace-checkpoints")).unwrap();
        let r = super::root(&p).unwrap();
        let dir = directory(&r);
        ensure_private_dir(&r.join(DIRECTORY)).unwrap();
        ensure_private_dir(&dir).unwrap();
        let huge = "x".repeat(BODY_MAX as usize + 1);
        let mut nodes = HashMap::new();
        nodes.insert(id('1'), (1, node(None, &[huge.as_str()], Value::Null)));
        nodes.insert(id('2'), (2, node(Some(&id('1')), &[], Value::Null)));
        assert_eq!(audit(&r, &nodes), Ok(0));
        restore(&file(&dir, &id('2')).unwrap(), b"{}");
        assert_eq!(
            audit(&r, &nodes),
            Err((id('2'), "view_body_underivable".to_string()))
        );
        // Bodies survive their own encoding.
        let (sha, raw) = body_raw(&again).unwrap();
        assert_eq!(body_from(&raw, &again.head), Some((again, sha)));
    }
}
