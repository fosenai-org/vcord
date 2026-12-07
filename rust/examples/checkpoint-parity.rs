//! Workshop-only prepared-capsule adapter. Never installed or CLI-dispatched.
use cord_plg_kernel::{checkpoint_format, checkpoint_save, checkpoint_store};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn string<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    request[key]
        .as_str()
        .ok_or_else(|| format!("{key} must be a string"))
}
fn project(r: &Value) -> Result<Value, String> {
    let prefix = Path::new(string(r, "prefix")?);
    match r["op"].as_str() {
        Some("read") => {
            Ok(checkpoint_store::read_selected(prefix, &r["identity"])?.unwrap_or(Value::Null))
        }
        Some("publish" | "publish_new_work") => {
            let fault = match r["fault"].as_str().unwrap_or("none") {
                "none" => checkpoint_store::Fault::None,
                "after_capsule" => checkpoint_store::Fault::AfterCapsule,
                "after_scoped" => checkpoint_store::Fault::AfterScoped,
                "after_scoped_rollback_failure" => {
                    checkpoint_store::Fault::AfterScopedRollbackFailure
                }
                "after_legacy" => checkpoint_store::Fault::AfterLegacy,
                _ => return Err("unknown workshop fault".into()),
            };
            if !r["expected"].is_null() && !r["expected"].is_string() {
                return Err("expected must be null or a digest".into());
            }
            checkpoint_save::publish_lifecycle_prepared(
                prefix,
                string(r, "raw")?.as_bytes(),
                r["expected"].as_str(),
                fault,
                "auto_save",
                string(r, "now")?,
                r["op"] == "publish_new_work",
                None,
            )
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
