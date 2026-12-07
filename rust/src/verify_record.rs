//! Declared verification commands and the ran-before record of `verify`.
//!
//! A project declares its verification commands in a committed, unmodified
//! `.cord/verify.json`: `{"commands": {"unit": "pytest -q"}}`, or with a scope,
//! `{"commands": {"unit": {"run": "go test ./internal/...", "scope": "focused"},
//! "all": {"run": "go test ./...", "scope": "full"}}}`. Only the committed file
//! counts: the project, not the agent in this session, chose the command.
//!
//! The ran-before record is the last receipt of one command in one workspace
//! and the basis (HEAD plus the fingerprint of uncommitted work) it ran on. It
//! is a rebuildable cache under the prefix, not a source of truth: anything
//! missing, unreadable or not matching exactly is a miss, so the command runs
//! (and a gate that needs it refuses). One file per command, the latest run.
//!
//! Tiers (`CORD_PLG_VERIFY_TIERS=1`, off by default until the A/B decides):
//! finishing needs a pass of every `full` command on the current basis, and a
//! declared command run in Bash without a pipe is recorded as observed
//! verification (weaker than Cord's own run, stronger than a report grammar).
use crate::git_basis;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const DECLARED: &str = ".cord/verify.json";
pub const KIND: &str = "cord-plg-verify";
pub const TIERS_FLAG: &str = "CORD_PLG_VERIFY_TIERS";
const CACHE: &str = "verify-cache";

pub fn tiers_enabled() -> bool {
    std::env::var(TIERS_FLAG).is_ok_and(|value| value == "1")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub id: String,
    pub run: String,
    pub full: bool,
}

/// The declared commands of a verify.json document. An entry that is neither
/// a non-empty string nor `{"run": non-empty, "scope"?: "focused"|"full"}` is
/// not a command (asking for its id says it is not declared).
pub fn parse(doc: &Value) -> Vec<Declared> {
    let Some(commands) = doc.get("commands").and_then(Value::as_object) else {
        return Vec::new();
    };
    commands
        .iter()
        .filter_map(|(id, entry)| parse_entry(id, entry))
        .collect()
}

fn parse_entry(id: &str, entry: &Value) -> Option<Declared> {
    let (run, full) = match entry {
        Value::String(run) => (run.as_str(), false),
        Value::Object(entry) => {
            let full = match entry.get("scope") {
                None => false,
                Some(scope) if scope == "focused" => false,
                Some(scope) if scope == "full" => true,
                Some(_) => return None,
            };
            if entry.keys().any(|key| key != "run" && key != "scope") {
                return None;
            }
            (entry.get("run")?.as_str()?, full)
        }
        _ => return None,
    };
    (!run.trim().is_empty()).then(|| Declared {
        id: id.to_owned(),
        run: run.to_owned(),
        full,
    })
}

/// Read-only input for the CI gate. It supplies committed Git documents; native
/// owns their interpretation and comparison. Local by-id parsing still skips
/// malformed unrelated entries, while CI must account for the entire document.
pub fn gate_plan(request: &Value) -> Result<Value, String> {
    fn commands(raw: &Value, side: &str) -> Result<Vec<Declared>, String> {
        if raw.is_null() {
            return Ok(Vec::new());
        }
        let raw = raw
            .as_str()
            .ok_or("verification plan needs committed text or null for absence")?;
        let doc = crate::checkpoint_format::parse_exact(raw.as_bytes())
            .map_err(|e| format!("{DECLARED} is not valid JSON at {side}: {e}"))?;
        let entries = doc
            .get("commands")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("{DECLARED} at {side} must be a commands object"))?;
        entries.iter().map(|(id, entry)| {
            parse_entry(id, entry).filter(|_| !id.is_empty()).ok_or_else(||
                format!("{DECLARED} at {side}: {id:?} must be a non-empty command or run/scope object"))
        }).collect()
    }
    fn description(d: &Declared) -> Value {
        if d.full {
            json!({"run": d.run, "scope": "full"})
        } else {
            json!(d.run)
        }
    }
    let args = request
        .as_object()
        .ok_or("verification plan expects an object")?;
    if args.len() != 2 || !args.contains_key("head") || !args.contains_key("base") {
        return Err("verification plan requires head and base documents".into());
    }
    let head = commands(&args["head"], "HEAD")?;
    let base = commands(&args["base"], "base")?;
    let mut widenings = Vec::new();
    for was in &base {
        match head.iter().find(|now| now.id == was.id) {
            None => widenings.push(json!({"id":was.id,"change":"removed","was":description(was)})),
            Some(now) if now != was => widenings.push(json!({"id":was.id,"change":"changed",
                "was":description(was),"now":description(now)})),
            _ => (),
        }
    }
    let commands: serde_json::Map<String, Value> = head
        .iter()
        .map(|d| {
            (
                d.id.clone(),
                json!({"run":d.run,"scope":if d.full {"full"} else {"focused"}}),
            )
        })
        .collect();
    Ok(json!({"schema":"cord-verification-plan/v1","commands":commands,"widenings":widenings}))
}

fn git_ok(ws: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(ws)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// The workspace's Git top and its declared commands, from a committed and
/// unmodified regular file. The error says why nothing is declared.
/// Zero requires confirmed absence, not a failed declaration read.
pub fn declared_count(ws: &Path) -> Result<usize, String> {
    let root = git_ok(ws, &["rev-parse", "--show-toplevel"])
        .map(|top| PathBuf::from(top.trim()))
        .ok_or("declaration Git root unavailable")?;
    if !is_symlink(&root.join(".cord"))
        && fs::symlink_metadata(root.join(DECLARED))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && git_ok(&root, &["ls-tree", "HEAD", "--", DECLARED]).as_deref() == Some("")
    {
        return Ok(0);
    }
    committed(ws).map(|(_, commands)| commands.len())
}

pub fn committed(ws: &Path) -> Result<(PathBuf, Vec<Declared>), String> {
    let root = git_ok(ws, &["rev-parse", "--show-toplevel"])
        .map(|top| PathBuf::from(top.trim()))
        .ok_or("verify id needs a Git workspace")?;
    let tracked = git_ok(&root, &["ls-files", "--error-unmatch", "--", DECLARED]).is_some();
    let clean = git_ok(&root, &["diff", "--quiet", "HEAD", "--", DECLARED]).is_some();
    if !tracked || !clean {
        return Err(format!(
            "{DECLARED} must be committed and unmodified to use id"
        ));
    }
    let path = root.join(DECLARED);
    if is_symlink(&root.join(".cord")) || is_symlink(&path) || !path.is_file() {
        return Err(format!("{DECLARED} must be a regular file"));
    }
    let doc: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| format!("{DECLARED} is not valid JSON"))?;
    Ok((root, parse(&doc)))
}

/// Declared commands a Bash command could be, read without Git: a cheap
/// first look for the hook, before `committed` confirms the file.
fn candidates(ws: &Path, command: &str) -> bool {
    let Some(top) = git_basis::find_top(ws) else {
        return false;
    };
    let Some(doc) = fs::read_to_string(top.join(DECLARED))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return false;
    };
    parse(&doc)
        .iter()
        .any(|d| crate::derive::observed_match(&d.run, command))
}

/// The declared commands whose Bash runs are observed verification, with a
/// digest of them for fold caches. Empty unless tiers are on. `command`, when
/// given, skips the Git checks unless it could be one of them.
pub fn observed(ws: &Path, command: Option<&str>) -> (Vec<Declared>, String) {
    if !tiers_enabled() || command.is_some_and(|command| !candidates(ws, command)) {
        return (Vec::new(), String::new());
    }
    let Ok((_, declared)) = committed(ws) else {
        return (Vec::new(), String::new());
    };
    let mut hash = Sha256::new();
    for d in &declared {
        hash.update(d.id.as_bytes());
        hash.update([0]);
        hash.update(d.run.as_bytes());
        hash.update([0]);
    }
    let digest = if declared.is_empty() {
        String::new()
    } else {
        format!("{:x}", hash.finalize())
    };
    (declared, digest)
}

/// Declared `full` commands with no passing Cord run on the workspace's
/// current basis. Empty unless tiers are on and the project declares one.
pub fn full_unverified(prefix: &Path, ws: &Path) -> Vec<String> {
    if !tiers_enabled() {
        return Vec::new();
    }
    let Ok((root, declared)) = committed(ws) else {
        return Vec::new();
    };
    let full: Vec<&Declared> = declared.iter().filter(|d| d.full).collect();
    if full.is_empty() {
        return Vec::new();
    }
    let basis = git_basis::identity(&root).ok();
    full.into_iter()
        .filter(|d| {
            let passed = basis.as_ref().and_then(|basis| {
                Record::new(prefix, &root, "declared", Some(&d.id), &d.run)?.load(basis)
            });
            !passed.is_some_and(|receipt| receipt["exit_code"] == 0)
        })
        .map(|d| d.id.clone())
        .collect()
}

/// Current facts for explicitly required workflow checks. This is independent
/// of verification tiers. Legacy cache entries may still speed ordinary verify,
/// but cannot prove a task-bound completion without a native basis and source.
pub fn required_results(
    prefix: &Path,
    ws: &Path,
    ids: &[String],
    work: crate::work_selection::Selection<'_>,
) -> Value {
    required_results_at(prefix, ws, ids, work, &Value::Null)
}

pub(crate) fn required_results_at(
    prefix: &Path,
    ws: &Path,
    ids: &[String],
    work: crate::work_selection::Selection<'_>,
    conditions: &Value,
) -> Value {
    let mut results = serde_json::Map::new();
    if ids.is_empty() {
        return Value::Object(results);
    }
    let declared = committed(ws);
    let basis = git_basis::identity(ws);
    for id in ids {
        let outcome = (|| -> Result<(), &'static str> {
            let task = work.id().ok_or("explicit_task_required")?;
            let (root, commands) = declared.as_ref().map_err(|_| "declaration_unavailable")?;
            let command = commands
                .iter()
                .find(|d| d.id == *id)
                .ok_or("not_declared")?;
            let basis = basis.as_ref().map_err(|_| "basis_unavailable")?;
            let receipt = Record::new(prefix, root, "declared", Some(id), &command.run)
                .and_then(|record| record.load(basis))
                .ok_or("current_receipt_missing")?;
            let event = crate::verification_events::resolve(
                prefix,
                root.to_str().ok_or("workspace_invalid")?,
                &receipt,
            )
            .map_err(|_| "native_source_invalid")?;
            if event["work_id"].as_str() != Some(task) {
                return Err("task_mismatch");
            }
            if receipt.get("basis") != Some(basis) {
                return Err("execution_basis_mismatch");
            }
            if !conditions.is_null()
                && (&receipt["conditions_sha256"] != conditions
                    || receipt["conditions_window"] != "pass")
            {
                return Err("execution_conditions_mismatch");
            }
            if receipt["id"].as_str() != Some(id.as_str()) {
                return Err("command_id_mismatch");
            }
            if receipt["exit_code"] != 0
                || receipt["result"] != "pass"
                || receipt["timed_out"] != false
                || receipt["cancelled"] != false
            {
                return Err("verification_failed");
            }
            Ok(())
        })();
        results.insert(
            id.clone(),
            Value::String(outcome.err().unwrap_or("pass").into()),
        );
    }
    Value::Object(results)
}

pub struct Record {
    path: PathBuf,
    key: Value,
}

impl Record {
    pub fn new(
        prefix: &Path,
        ws: &Path,
        tier: &str,
        ident: Option<&str>,
        command: &str,
    ) -> Option<Self> {
        let ws = fs::canonicalize(ws).ok()?.to_str()?.to_owned();
        let key = json!({"workspace": ws, "tier": tier, "id": ident, "command": command});
        let name = format!("{:x}.json", Sha256::digest(key.to_string().as_bytes()));
        Some(Self {
            path: prefix.join(CACHE).join(name),
            key,
        })
    }

    /// The receipt of the last run when it ran on exactly this basis.
    pub fn load(&self, basis: &Value) -> Option<Value> {
        let doc: Value = serde_json::from_slice(&fs::read(&self.path).ok()?).ok()?;
        if doc["key"] != self.key || doc["basis"] != *basis {
            return None;
        }
        let receipt = doc["receipt"].clone();
        let sha = receipt["output_sha256"].as_str().unwrap_or_default();
        let valid = receipt["kind"] == KIND
            && receipt["command"] == self.key["command"]
            && receipt["tier"] == self.key["tier"]
            && receipt["exit_code"].is_u64()
            && receipt["output_tail"].is_string()
            && receipt["ran_at"].is_string()
            && sha.len() == 71
            && sha.starts_with("sha256:")
            && sha[7..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !valid {
            return None;
        }
        // A versioned cache is only a shortcut to its native source. It must
        // never turn a genuine event reference plus altered facts into green.
        if receipt.get("recording").is_some() {
            crate::verification_events::resolve(
                self.path.parent()?.parent()?,
                self.key["workspace"].as_str()?,
                &receipt,
            )
            .ok()?;
        }
        Some(receipt)
    }

    /// Best effort: a failed write only means the next call runs again.
    /// Retain the fresh receipt's native execution reference verbatim. Reuse
    /// observations are journaled separately and never replace this origin.
    pub fn store(&self, basis: &Value, receipt: &Value) {
        if receipt["reused"] == true {
            return;
        }
        let Some(dir) = self.path.parent() else {
            return;
        };
        if fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .is_err()
        {
            return;
        }
        let doc = json!({"version": 1, "key": self.key, "basis": basis, "receipt": receipt});
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let tmp = dir.join(format!(".tmp.{}.{nanos}", std::process::id()));
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(doc.to_string().as_bytes())
                    .and_then(|_| f.sync_all())
            });
        if written.is_err() || fs::rename(&tmp, &self.path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_head_declaration_is_unavailable_not_zero() {
        let root = std::env::temp_dir().join(format!("cord-no-head-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        let count = declared_count(&root);
        let (basis, _, lines) =
            crate::task_report::work_views(&root, &root, crate::work_selection::Selection::Default);
        assert!(basis["declared_checks"].is_null());
        assert!(lines
            .iter()
            .any(|line| line.contains("declared checks unavailable:")));
        fs::remove_dir_all(&root).unwrap();
        assert!(count.is_err(), "no HEAD is not proof of zero: {count:?}");
    }

    #[test]
    fn declared_commands_take_both_forms_and_skip_malformed_entries() {
        let doc = json!({"commands": {
            "unit": "pytest -q",
            "fast": {"run": "go test ./internal/...", "scope": "focused"},
            "all": {"run": "go test ./...", "scope": "full"},
            "empty": " ",
            "badscope": {"run": "x", "scope": "nightly"},
            "extra": {"run": "x", "env": {}},
            "number": 3
        }});
        let mut got: Vec<(String, bool)> =
            parse(&doc).into_iter().map(|d| (d.id, d.full)).collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("all".into(), true),
                ("fast".into(), false),
                ("unit".into(), false)
            ]
        );
    }

    #[test]
    fn a_piped_or_different_command_is_not_observed() {
        use crate::derive::observed_match;
        assert!(observed_match("go test ./...", "  go test ./...\n"));
        assert!(!observed_match("go test ./...", "go test ./... | tail"));
        assert!(!observed_match("go test ./...", "go test ./... -run X"));
    }
}
