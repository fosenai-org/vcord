//! Workshop adapter only; no installed provider selection or save admission.
use cord_plg_kernel::{checkpoint_format, git_basis};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn string<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    request[key]
        .as_str()
        .ok_or_else(|| format!("{key} must be a string"))
}
fn project(r: &Value) -> Result<Value, String> {
    let workspace = Path::new(string(r, "workspace")?);
    match r["op"].as_str() {
        Some("probe_scope" | "legacy_probe_scope") => {
            let scope = if r["op"] == "probe_scope" {
                git_basis::probe_scope(workspace)?
            } else if git_basis::is_workspace(workspace)? {
                Some(git_basis::observe_scope(workspace)?)
            } else {
                None
            };
            match scope {
                Some(scope) => Ok(json!({"stable":scope.stable(),
                    "digest":checkpoint_format::stable_scope_digest(scope.stable())?})),
                None => Ok(Value::Null),
            }
        }
        Some("scope") => {
            let scope = git_basis::observe_scope(workspace)?;
            Ok(
                json!({"stable":scope.stable(),"digest":checkpoint_format::stable_scope_digest(scope.stable())?}),
            )
        }
        Some("inspect") => {
            if !r["parent_head"].is_null() && !r["parent_head"].is_string() {
                return Err("parent_head must be null or a commit".into());
            }
            git_basis::inspect(workspace, r["parent_head"].as_str())
        }
        Some("ancestor") => Ok(json!(git_basis::is_ancestor(
            workspace,
            string(r, "ancestor")?,
            string(r, "descendant")?
        )?)),
        Some("compare") => {
            let current = git_basis::inspect(workspace, None)?;
            let actual = &current["identity"];
            let lost = git_basis::basis_lost(workspace, &r["expected"], actual)?;
            let moved = if lost.is_none() {
                // G: the relation is a Rust-side addition; the oracle
                // compares the fields it shares (tests/eval/rust_git_basis.py).
                let relation = git_basis::basis_relation(&r["expected"], actual).ok();
                git_basis::basis_moved(&r["expected"], actual, relation)
            } else {
                None
            };
            Ok(json!({
                "identity":actual,
                "lost":lost,
                "moved":moved
            }))
        }
        _ => Err("unknown workshop operation".into()),
    }
}
fn main() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let result = line
            .map_err(|e| e.to_string())
            .and_then(|line| checkpoint_format::parse_exact(line.as_bytes()))
            .and_then(|r| project(&r));
        let envelope = match result {
            Ok(result) => json!({"ok":true,"result":result}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        writeln!(stdout, "{envelope}")?;
        stdout.flush()?;
    }
    Ok(())
}
