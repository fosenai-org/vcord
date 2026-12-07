//! Installation diagnostics over the existing projection ledger. These rows
//! observe a configured integration; they never grant task completion or prove
//! that a host will deliver its next event. No transcript or tool input is kept.
use crate::{checkpoint_ledger, checkpoint_store, git_basis};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const KIND: &str = "host_capability_observation";
const CAPABILITIES: [(&str, &str); 5] = [
    ("tools", "mcp"),
    // W3 N5: whether the last returned first screen was complete; apart from
    // the call itself, and never task readiness or doctor health.
    ("first_screen", "mcp"),
    ("automatic_restore", "SessionStart"),
    ("compaction_save", "PreCompact"),
    ("stop_save", "Stop"),
];

/// Only installed, explicitly attributed callbacks are observable here. Old
/// callbacks without attribution remain unknown, rather than being relabelled.
pub fn record(
    prefix: &Path,
    workspace: &Path,
    capability: &str,
    result: &str,
    detail: &str,
    capsule: Option<&str>,
    now: &str,
) {
    let Ok(host) = std::env::var("CORD_PLG_HOST") else {
        return;
    };
    let Ok(binding) = std::env::var("CORD_PLG_HOST_BINDING") else {
        return;
    };
    if host.len() > 80 || binding.len() != 64 {
        return;
    }
    // A repeated Stop may have no new facts to save. It neither proves a
    // save nor invalidates the last real save/failure. Current basis is
    // still rechecked when projecting a previous successful observation.
    if result == "not_run" {
        return;
    }
    let workspace = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_owned());
    let row = json!({"kind":KIND,"ts":now,"host":host,"binding":binding,
        "workspace":workspace,"capability":capability,"result":result,
        "detail":detail,"capsule_sha256":capsule});
    if let Err(error) = checkpoint_ledger::append(prefix, &row) {
        eprintln!("cord-plg: host observation unavailable: {error}");
    }
}

fn latest(
    prefix: &Path,
    workspace: &Path,
) -> Result<HashMap<(String, String, String), Value>, String> {
    let mut rows = HashMap::new();
    let dir = prefix.join("ledger");
    if dir.is_symlink() {
        return Err("ledger_symlink".into());
    }
    let path = dir.join("projections.jsonl");
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(rows),
        Err(_) => return Err("ledger_unreadable".into()),
    };
    let meta = file.metadata().map_err(|_| "ledger_metadata")?;
    if !meta.is_file() || meta.len() > 128 * 1024 * 1024 {
        return Err("ledger_scan_limit".into());
    }
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|_| "ledger_read_failed")?;
        let row: Value = serde_json::from_str(&line).map_err(|_| "ledger_invalid_json")?;
        if row["kind"] != KIND || row["workspace"].as_str() != workspace.to_str() {
            continue;
        }
        if let (Some(host), Some(binding), Some(cap)) = (
            row["host"].as_str(),
            row["binding"].as_str(),
            row["capability"].as_str(),
        ) {
            rows.insert((host.into(), binding.into(), cap.into()), row);
        }
    }
    Ok(rows)
}

/// Called only by install/doctor, with the current configuration check. Its
/// statuses never become native operation or verification outcomes.
pub fn query(prefix: &Path, workspace: &Path, state: &Value) -> Value {
    let workspace = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_owned());
    let observations = latest(prefix, &workspace);
    let identity = git_basis::identity(&workspace);
    let native_sha = fs::read(prefix.join("bin/cord-plg-native"))
        .ok()
        .map(|bytes| crate::checkpoint_format::digest(&bytes));
    let mut output = Vec::new();
    for point in state["points"].as_array().into_iter().flatten() {
        let Some(host) = point["name"].as_str() else {
            continue;
        };
        let binding = point["host_binding"].as_str().unwrap_or("");
        for (cap, part) in CAPABILITIES {
            let component = if part == "mcp" { "mcp" } else { "hook" };
            let name = format!("{host}-{component}");
            let config = state["results"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["name"] == name)
                .and_then(|r| r["status"].as_str())
                .unwrap_or("not_applicable");
            let supported = part == "mcp" && point.get("mcp_file").is_some()
                || point["hook_commands"].get(part).is_some();
            let mut row = json!({"host":host,"capability":cap,"configuration":config,
                "runtime":"not_run","reason":"no_current_observation",
                "activation":point["activation"],"workspace":workspace});
            if !supported {
                row["runtime"] = json!("not_applicable");
                row["reason"] = json!("event_not_declared");
            } else if config != "pass" {
                row["runtime"] = json!("blocked");
                row["reason"] = json!("configuration_unavailable");
            } else {
                // Compare the exact installed binary generation, not crate version.
                let expected = point["native_sha256"]
                    .as_str()
                    .map(|s| format!("sha256:{s}"));
                if native_sha.is_none() || native_sha != expected {
                    row["runtime"] = json!("inconclusive");
                    row["reason"] = json!("installed_binary_changed");
                } else {
                    match &observations {
                        Err(reason) => {
                            row["runtime"] = json!("inconclusive");
                            row["reason"] = json!(reason);
                        }
                        Ok(rows) => {
                            if let Some(obs) = rows.get(&(host.into(), binding.into(), cap.into()))
                            {
                                row["observation"] = obs.clone();
                                row["runtime"] = obs["result"].clone();
                                row["reason"] = obs["detail"].clone();
                                if !matches!(cap, "tools" | "first_screen")
                                    && obs["result"] == "pass"
                                {
                                    let valid = obs["capsule_sha256"]
                                        .as_str()
                                        .and_then(|sha| {
                                            checkpoint_store::read_verified_digest(prefix, sha).ok()
                                        })
                                        .is_some_and(|c| {
                                            identity
                                                .as_ref()
                                                .is_ok_and(|i| c["workspace_identity"] == *i)
                                        });
                                    if !valid {
                                        row["runtime"] = json!("inconclusive");
                                        row["reason"] = json!("saved_basis_no_longer_current");
                                    }
                                }
                            }
                        }
                    }
                }
            }
            output.push(row);
        }
    }
    json!({"scope":"last observed execution for this workspace and installed integration; not host trust or task completion", "capabilities":output})
}
