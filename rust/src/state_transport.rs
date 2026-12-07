//! Explicit local Git packaging. Git moves bytes; native publication owns work.
use crate::{
    checkpoint_format as format, checkpoint_prepare, checkpoint_store as store, git_basis,
    work_selection::Selection,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
const SCHEMA: &str = "cord-plg-state-transfer/v1";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_OBJECTS: usize = 256;

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(registered: bool) -> Value {
        let mut cap = crate::checkpoint_store::tests::capsule("/fixture/transfer", "root");
        let id = format!("work-{}", "a".repeat(32));
        cap["work_id"] = json!(id);
        let source_raw = serde_json::to_vec(&cap).unwrap();
        let source_sha = format::digest(&source_raw);
        let scope = Selection::Work(&id)
            .scope(&format::scope_digest(&cap["workspace_identity"]).unwrap())
            .unwrap();
        let proof = json!({"rule":"repo-task-registration/v1", "mode":"create_explicit",
            "repo_key": store::repo_task::repo_key(&cap["workspace_identity"]).unwrap(),
            "work_id":id,"generation":null,"source_work_id":id,
            "source_identity":cap["workspace_identity"],"source_scope":scope,
            "source_head":source_sha,"root":source_sha,"source_pointer_sha256":format!("sha256:{}","b".repeat(64))});
        let raw = serde_json::to_vec(&proof).unwrap();
        let sha = format::digest(&raw);
        if registered {
            cap["task_address"] = json!({"rule":"repo-task-address/v1","repo_key":proof["repo_key"],
                "work_id":id,"generation":null,"proof_sha256":sha});
        }
        let cap_raw = serde_json::to_string(&cap).unwrap();
        let digest = format::digest(cap_raw.as_bytes());
        let mut value =
            json!({"schema_version":SCHEMA,"source":digest,"capsules":{digest:cap_raw}});
        if registered {
            value["schema_version"] = json!("cord-plg-state-transfer/v2");
            value["registration_proofs"] = json!({sha:String::from_utf8(raw).unwrap()});
        }
        value
    }
    fn decoded(value: &Value) -> Result<Package, String> {
        decode(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn transfer_v1_and_v2_have_exact_separate_proof_closures() {
        let v1 = decoded(&envelope(false)).unwrap();
        assert!(v1.proofs.is_empty());
        let v2 = envelope(true);
        assert_eq!(decoded(&v2).unwrap().proofs.len(), 1);
        let mut bad = v2.clone();
        bad["registration_proofs"] = json!({});
        assert_eq!(decoded(&bad).err().unwrap(), "transfer_proof_missing");
        let mut bad = v2.clone();
        bad["private_extra"] = json!("no");
        assert_eq!(decoded(&bad).err().unwrap(), "transfer_fields_invalid");
        let mut bad = v2.clone();
        bad["schema_version"] = json!(SCHEMA);
        assert_eq!(decoded(&bad).err().unwrap(), "transfer_fields_invalid");
        let mut bad = v2.clone();
        let sha = bad["registration_proofs"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        bad["registration_proofs"][&sha] = json!("{}");
        assert_eq!(decoded(&bad).err().unwrap(), "capsule_digest_mismatch");
    }

    #[test]
    fn transfer_capsules_and_proofs_share_one_object_and_byte_budget() {
        let mut v = envelope(true);
        v["registration_proofs"] = Value::Object(
            (0..256)
                .map(|i| (format!("sha256:{i:064x}"), json!("{}")))
                .collect(),
        );
        assert_eq!(decoded(&v).err().unwrap(), "transfer_object_limit");
        let mut v = envelope(false);
        v["capsules"] = json!({format!("sha256:{}","0".repeat(64)):" ".repeat(MAX_BYTES+1)});
        assert_eq!(decoded(&v).err().unwrap(), "transfer_too_large");
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .ok_or_else(|| format!("transfer_invalid:{key}"))
}
fn oid(value: &str) -> Result<&str, String> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("transfer_oid_invalid".into());
    }
    Ok(value)
}
fn git(workspace: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
    git_basis::transport_git(workspace, args, input)
}
fn git_text(workspace: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<String, String> {
    String::from_utf8(git(workspace, args, input)?)
        .map(|s| s.trim().to_owned())
        .map_err(|_| "transfer_git_non_utf8".into())
}
fn keys(value: &Value, expected: &[&str]) -> Result<(), String> {
    let object = value.as_object().ok_or("transfer_object_required")?;
    if object.len() != expected.len() || expected.iter().any(|k| !object.contains_key(*k)) {
        return Err("transfer_fields_invalid".into());
    }
    Ok(())
}
fn commit_bytes(tree: &str, parent: Option<&str>) -> Vec<u8> {
    let parent = parent
        .map(|id| format!("parent {id}\n"))
        .unwrap_or_default();
    format!("tree {tree}\n{parent}author Cord <cord@example.invalid> 0 +0000\ncommitter Cord <cord@example.invalid> 0 +0000\n\nCord state transfer v1\n").into_bytes()
}
fn package(workspace: &Path, commit: &str) -> Result<Vec<u8>, String> {
    oid(commit)?;
    if git_text(workspace, &["cat-file", "-t", commit], None)? != "commit" {
        return Err("transfer_commit_required".into());
    }
    let size: usize = git_text(workspace, &["cat-file", "-s", commit], None)?
        .parse()
        .map_err(|_| "transfer_commit_invalid")?;
    if size > 4096 {
        return Err("transfer_commit_invalid".into());
    }
    let header = git(workspace, &["cat-file", "commit", commit], None)?;
    commit_tree(&header)?;
    let blob = tree_blob(workspace, commit)?;
    let size: usize = git_text(workspace, &["cat-file", "-s", &blob], None)?
        .parse()
        .map_err(|_| "transfer_size_invalid")?;
    if size > 2 * MAX_BYTES {
        return Err("transfer_too_large".into());
    }
    let raw = git(workspace, &["cat-file", "blob", &blob], None)?;
    if raw.len() != size {
        return Err("transfer_size_invalid".into());
    }
    Ok(raw)
}
fn commit_tree(header: &[u8]) -> Result<&str, String> {
    let text = std::str::from_utf8(header).map_err(|_| "transfer_commit_invalid")?;
    let mut lines = text.lines();
    let tree_oid = oid(lines
        .next()
        .and_then(|s| s.strip_prefix("tree "))
        .ok_or("transfer_commit_invalid")?)?;
    let parent = lines.next().and_then(|s| s.strip_prefix("parent "));
    if let Some(parent) = parent {
        oid(parent)?;
    }
    if header != commit_bytes(tree_oid, parent) {
        return Err("transfer_commit_invalid".into());
    }
    Ok(tree_oid)
}

fn tree_blob(workspace: &Path, commit: &str) -> Result<String, String> {
    let tree = git_text(workspace, &["ls-tree", commit], None)?;
    let (header, name) = tree.split_once('\t').ok_or("transfer_tree_invalid")?;
    let parts: Vec<_> = header.split(' ').collect();
    if parts.len() != 3 || parts[0] != "100644" || parts[1] != "blob" || name != "transfer.json" {
        return Err("transfer_tree_invalid".into());
    }
    Ok(oid(parts[2])?.to_owned())
}

type Objects = BTreeMap<String, Vec<u8>>;
struct Package {
    source: String,
    capsules: Objects,
    proofs: Objects,
}
fn decode(raw: &[u8]) -> Result<Package, String> {
    let value = format::parse_exact(raw)?;
    let v2 = value["schema_version"] == "cord-plg-state-transfer/v2";
    keys(
        &value,
        if v2 {
            &[
                "schema_version",
                "source",
                "capsules",
                "registration_proofs",
            ]
        } else {
            &["schema_version", "source", "capsules"]
        },
    )?;
    if (!v2 && value["schema_version"] != SCHEMA) || !format::valid_digest(&value["source"]) {
        return Err("transfer_schema_invalid".into());
    }
    let mut bytes = 0usize;
    let mut count = 0usize;
    let mut read = |field: &str| -> Result<Objects, String> {
        let map = value[field].as_object().ok_or("transfer_objects_invalid")?;
        count += map.len();
        if count > MAX_OBJECTS {
            return Err("transfer_object_limit".into());
        }
        let mut result = BTreeMap::new();
        for (sha, raw) in map {
            if !format::valid_digest(&json!(sha)) {
                return Err("capsule_digest_invalid".into());
            }
            let raw = raw
                .as_str()
                .ok_or("transfer_objects_invalid")?
                .as_bytes()
                .to_vec();
            bytes += raw.len();
            if bytes > MAX_BYTES {
                return Err("transfer_too_large".into());
            }
            if format::digest(&raw) != *sha {
                return Err("capsule_digest_mismatch".into());
            }
            result.insert(sha.clone(), raw);
        }
        Ok(result)
    };
    let capsules = read("capsules")?;
    if capsules.is_empty() {
        return Err("transfer_object_limit".into());
    }
    let proofs = if v2 {
        read("registration_proofs")?
    } else {
        Objects::new()
    };
    store::validate_import_proofs(&capsules, &proofs)?;
    Ok(Package {
        source: text(&value, "source")?.to_owned(),
        capsules,
        proofs,
    })
}
// Inspect sizes before requesting bodies. Keep each capture bounded even when
// all 256 commits refer to different near-limit packages.
fn read_history_objects(
    workspace: &Path,
    ids: &[&str],
    kind: &str,
    max_size: usize,
    size_error: &str,
    mut visit: impl FnMut(&str, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let request = |ids: &[&str]| (ids.join("\n") + "\n").into_bytes();
    let metadata = git_text(
        workspace,
        &["cat-file", "--batch-check"],
        Some(request(ids)),
    )?;
    let mut lines = metadata.lines();
    let mut records = Vec::with_capacity(ids.len());
    for id in ids {
        let header = lines.next().ok_or("transport_git_failed")?;
        let mut fields = header.split(' ');
        if fields.next() != Some(id) || fields.next() != Some(kind) {
            return Err("transport_git_failed".into());
        }
        let size = fields
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or("transport_git_failed")?;
        if fields.next().is_some() {
            return Err("transport_git_failed".into());
        }
        if size > max_size {
            return Err(size_error.into());
        }
        records.push((header, size));
    }
    if lines.next().is_some() {
        return Err("transport_git_failed".into());
    }
    let mut first = 0;
    while first < records.len() {
        let mut end = first;
        let mut bytes = 0;
        while end < records.len() {
            let (header, size) = records[end];
            let record_size = header.len() + size + 2;
            if end > first && bytes + record_size > 2 * MAX_BYTES {
                break;
            }
            bytes += record_size;
            end += 1;
        }
        let output = git(
            workspace,
            &["cat-file", "--batch"],
            Some(request(&ids[first..end])),
        )?;
        let mut rest = output.as_slice();
        for index in first..end {
            let (header, size) = records[index];
            let body = rest
                .strip_prefix(header.as_bytes())
                .and_then(|r| r.strip_prefix(b"\n"))
                .ok_or("transport_git_failed")?;
            let raw = body.get(..size).ok_or("transport_git_failed")?;
            rest = body[size..]
                .strip_prefix(b"\n")
                .ok_or("transport_git_failed")?;
            visit(ids[index], raw)?;
        }
        if !rest.is_empty() {
            return Err("transport_git_failed".into());
        }
        first = end;
    }
    Ok(())
}

// Every reachable transport commit is constrained to the currently chosen
// capsule closure. A valid tip cannot smuggle unrelated Git history.
fn history(workspace: &Path, commit: &str, allowed: &Package) -> Result<(), String> {
    let graph = git_text(
        workspace,
        &["rev-list", "--parents", "--max-count=257", commit],
        None,
    )?;
    if graph.lines().count() > MAX_OBJECTS {
        return Err("transfer_history_limit".into());
    }
    let mut commits = Vec::new();
    for row in graph.lines() {
        let ids: Vec<_> = row.split_whitespace().collect();
        if ids.is_empty() || ids.len() > 2 {
            return Err("transfer_history_invalid".into());
        }
        commits.push(oid(ids[0])?);
    }
    if commits.first() != Some(&commit) {
        return Err("transfer_history_invalid".into());
    }
    let mut trees = BTreeMap::new();
    read_history_objects(
        workspace,
        &commits,
        "commit",
        4096,
        "transfer_commit_invalid",
        |id, header| {
            trees
                .entry(commit_tree(header)?.to_owned())
                .or_insert_with(|| id.to_owned());
            Ok(())
        },
    )?;
    let mut blobs = BTreeSet::new();
    for representative in trees.values() {
        blobs.insert(tree_blob(workspace, representative)?);
    }
    let ids: Vec<_> = blobs.iter().map(String::as_str).collect();
    read_history_objects(
        workspace,
        &ids,
        "blob",
        2 * MAX_BYTES,
        "transfer_too_large",
        |_, raw| {
            let objects = decode(raw)?;
            if objects
                .capsules
                .iter()
                .any(|(sha, raw)| allowed.capsules.get(sha) != Some(raw))
                || objects
                    .proofs
                    .iter()
                    .any(|(sha, raw)| allowed.proofs.get(sha) != Some(raw))
            {
                return Err("transfer_history_outside_selection".into());
            }
            Ok(())
        },
    )
}

fn closure(prefix: &Path, source: &str) -> Result<BTreeMap<String, String>, String> {
    let mut result = BTreeMap::new();
    let mut stack = vec![source.to_owned()];
    let mut bytes = 0;
    while let Some(sha) = stack.pop() {
        if result.contains_key(&sha) {
            continue;
        }
        if result.len() >= MAX_OBJECTS {
            return Err("transfer_object_limit".into());
        }
        let raw = store::read_verified_raw(prefix, &sha)?;
        bytes += raw.len();
        if bytes > MAX_BYTES {
            return Err("transfer_too_large".into());
        }
        let cap = format::parse_capsule(&raw)?;
        if cap.get("project_ref").is_some() {
            return Err("transfer_project_closure_unsupported".into());
        }
        if matches!(
            cap["lineage"]["kind"].as_str(),
            Some("fork" | "join" | "adopt")
        ) {
            return Err("transfer_related_task_unsupported".into());
        }
        for (parent, _) in format::lineage_parents(&cap)? {
            stack.push(parent.to_owned());
        }
        result.insert(sha, String::from_utf8(raw).map_err(|_| "capsule_non_utf8")?);
    }
    Ok(result)
}

pub fn apply(
    prefix: &Path,
    workspace: &Path,
    request: &Value,
    now: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    git_basis::local_transport_only();
    checkpoint_prepare::admission(prefix)?;
    if crate::dataset_basis::detect(workspace) {
        return Err("transfer_git_only".into());
    }
    match text(request, "kind")? {
        "adopt" => {
            if work.id().is_some() {
                return Err("transfer_adopt_uses_source_work_id".into());
            }
            let mut reply = crate::checkpoint_transfer::apply(prefix, workspace, request, now)?;
            reply["result"] = json!("pass");
            Ok(reply)
        }
        "import" => {
            keys(request, &["kind", "git_oid"])?;
            if work.id().is_some() {
                return Err("transfer_import_does_not_select_work".into());
            }
            let commit = text(request, "git_oid")?;
            let imported = decode(&package(workspace, commit)?)?;
            history(workspace, commit, &imported)?;
            let Package {
                source,
                capsules,
                proofs,
            } = imported;
            store::import_capsules_with_proofs(prefix, &capsules, &source, &proofs)?;
            Ok(
                json!({"result":"pass","source":source,"objects":capsules.len(),"selected":false,"git_oid":commit}),
            )
        }
        "export" => {
            keys(request, &["kind", "expected_source", "ref", "expected_ref"])?;
            let id = work.id().ok_or("transfer_explicit_work_required")?;
            let source = text(request, "expected_source")?;
            let reference = text(request, "ref")?;
            let parts: Vec<_> = reference.split('/').collect();
            if parts.len() != 5
                || parts[..3] != ["refs", "cord", "local"]
                || parts[4] != id
                || parts[3].len() != 32
                || !parts[3]
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                return Err("transfer_writer_ref_invalid".into());
            }
            let expected = if request["expected_ref"].is_null() {
                None
            } else {
                Some(oid(text(request, "expected_ref")?)?)
            };
            let observed = git_basis::inspect(workspace, None)?;
            let snapshot =
                store::read_selected_snapshot_for_work(prefix, &observed["identity"], work)?
                    .ok_or("work_id_unknown")?;
            if snapshot["digest"] != source
                || snapshot["capsule"]["workspace_identity"] != observed["identity"]
            {
                return Err("transfer_source_changed".into());
            }
            if !git(
                workspace,
                &["status", "--porcelain", "--untracked-files=all"],
                None,
            )?
            .is_empty()
            {
                return Err("transfer_clean_source_required".into());
            }
            if !crate::task_fork_join::completion_blockers(prefix, &snapshot["capsule"])?.is_empty()
            {
                return Err("transfer_related_task_unsupported".into());
            }
            let capsules = closure(prefix, source)?;
            let proof_bytes =
                store::registration_proofs_for_transfer(prefix, &capsules, MAX_BYTES as u64)?;
            if capsules.len() + proof_bytes.len() > MAX_OBJECTS {
                return Err("transfer_object_limit".into());
            }
            let mut envelope = json!({"schema_version":SCHEMA,"source":source,"capsules":capsules});
            if !proof_bytes.is_empty() {
                let proofs = proof_bytes
                    .into_iter()
                    .map(|(sha, raw)| {
                        String::from_utf8(raw)
                            .map(|text| (sha, text))
                            .map_err(|_| "transfer_proof_non_utf8")
                    })
                    .collect::<Result<BTreeMap<_, _>, _>>()?;
                envelope["schema_version"] = json!("cord-plg-state-transfer/v2");
                envelope["registration_proofs"] = json!(proofs);
            }
            let raw = serde_json::to_vec(&envelope).map_err(|e| e.to_string())?;
            if raw.len() > 2 * MAX_BYTES {
                return Err("transfer_too_large".into());
            }
            let current = git_text(
                workspace,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    reference,
                ],
                None,
            )?;
            let current = current
                .lines()
                .find_map(|line| {
                    line.split_once(' ')
                        .filter(|(name, _)| *name == reference)
                        .map(|(_, hash)| hash)
                })
                .unwrap_or("")
                .to_owned();
            if expected.unwrap_or("") != current {
                return Err("transfer_ref_conflict".into());
            }
            if !current.is_empty() {
                oid(&current)?;
                let allowed = decode(&raw)?;
                history(workspace, &current, &allowed)?;
                if package(workspace, &current)? == raw {
                    return Ok(
                        json!({"result":"pass","source":source,"git_oid":current,"ref":reference,"reused":true,"outbound":0}),
                    );
                }
            }
            if let Some(parent) = expected {
                if git_text(workspace, &["rev-list", "--count", parent], None)?
                    .parse::<usize>()
                    .map_err(|_| "transfer_history_invalid")?
                    >= MAX_OBJECTS
                {
                    return Err("transfer_history_limit".into());
                }
            }
            let blob = git_text(workspace, &["hash-object", "-w", "--stdin"], Some(raw))?;
            oid(&blob)?;
            let tree = git_text(
                workspace,
                &["mktree"],
                Some(format!("100644 blob {blob}\ttransfer.json\n").into_bytes()),
            )?;
            oid(&tree)?;
            let commit = git_text(
                workspace,
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                Some(commit_bytes(&tree, expected)),
            )?;
            oid(&commit)?;
            if store::read_selected_snapshot_for_work(prefix, &observed["identity"], work)?
                != Some(snapshot.clone())
                || git_basis::inspect(workspace, None)?["identity"] != observed["identity"]
                || !crate::task_fork_join::completion_blockers(prefix, &snapshot["capsule"])?
                    .is_empty()
            {
                return Err("transfer_source_changed".into());
            }
            git(
                workspace,
                &[
                    "update-ref",
                    reference,
                    &commit,
                    expected.unwrap_or("0000000000000000000000000000000000000000"),
                ],
                None,
            )?;
            Ok(
                json!({"result":"pass","source":source,"git_oid":commit,"ref":reference,"objects":capsules.len(),"reused":false,"outbound":0}),
            )
        }
        _ => Err("transfer_operation_invalid".into()),
    }
}
