//! Workshop-only projection adapter. Not installed or production dispatch.
use cord_plg_kernel::{checkpoint_format, projection, start_projection};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .ok_or_else(|| format!("missing string {key}"))
}
fn run(v: &Value) -> Result<Value, String> {
    match v["op"].as_str() {
        Some("start_mcp") => start_projection::run_mcp(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            v["policy_path"].as_str().map(Path::new),
            string(v, "now")?,
        ),
        Some("start") => start_projection::run(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            v["policy_path"].as_str().map(Path::new),
            string(v, "now")?,
            v["hook"].as_bool().unwrap_or(false),
        ),
        // E16 --from-ledger (L8): a recorded projection rendered again from
        // its ledger row under another policy.
        Some("replay_record") => {
            let policy = checkpoint_format::parse_exact(
                &std::fs::read(string(v, "policy_path")?)
                    .map_err(|e| format!("policy_invalid:{e}"))?,
            )?;
            start_projection::replay_record(
                Path::new(string(v, "prefix")?),
                &v["record"],
                &policy,
                string(v, "now")?,
            )
        }
        Some("render") => projection::render(
            &v["input"],
            &v["policy"],
            string(v, "now")?,
            string(v, "trigger")?,
        ),
        _ => Err("unknown workshop operation".into()),
    }
}
fn main() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let answer = line
            .map_err(|e| e.to_string())
            .and_then(|l| checkpoint_format::parse_exact(l.as_bytes()))
            .and_then(|v| run(&v));
        let envelope = match answer {
            Ok(result) => json!({"ok":true,"result":result}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        writeln!(stdout, "{envelope}")?;
        stdout.flush()?;
    }
    Ok(())
}
