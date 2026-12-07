//! Workshop preparation/adjudication adapter. Never installed.
use cord_plg_kernel::{
    checkpoint_fields, checkpoint_format, checkpoint_prepare, checkpoint_workflow, memory_merge,
    memory_save,
};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str, String> {
    v[k].as_str().ok_or_else(|| format!("missing string {k}"))
}
fn run(v: &Value) -> Result<Value, String> {
    match v["op"].as_str() {
        Some("merge_compose") => memory_merge::compose(&v["base"], string(v, "raw")?.as_bytes()),
        Some("auto_save") => memory_save::auto(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            v["sid"].as_str(),
            v["note"].as_str(),
            string(v, "now")?,
            "auto_save",
        ),
        Some("merge_save") => memory_save::merge(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            string(v, "raw")?.as_bytes(),
            string(v, "now")?,
        ),
        Some("save_bound") => checkpoint_prepare::save_bound(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            string(v, "raw")?.as_bytes(),
            string(v, "now")?,
            &checkpoint_prepare::CompositionBinding {
                digest: v["expected"].as_str().map(str::to_owned),
                generation: v["generation"].as_i64().unwrap_or(0),
                new_work: v["new_work"].as_bool().unwrap_or(false),
                parent_spec: v.get("parent_spec").filter(|p| !p.is_null()).cloned(),
            },
            None,
            "memory_save_merge",
        ),
        Some("hook") => memory_save::hook(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            string(v, "sub")?,
            &v["event"],
            string(v, "now")?,
            v["unix_time"].as_f64().ok_or("missing unix_time")?,
            string(v, "host")?,
        ),
        Some("fields") => checkpoint_fields::parse_request(string(v, "raw")?.as_bytes()),
        Some("workflow") => checkpoint_workflow::adjudicate(&v["spec"], &v["request"]),
        Some("load_spec") => Ok(json!(checkpoint_workflow::load_spec(
            Path::new(string(v, "prefix")?),
            string(v, "spec_id")?
        )?)),
        Some("spec_id") => Ok(json!(checkpoint_workflow::spec_id(Path::new(string(
            v,
            "workspace"
        )?))?)),
        Some("save") => checkpoint_prepare::save_ordinary(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            string(v, "raw")?.as_bytes(),
            string(v, "now")?,
        ),
        Some("save_lifecycle") => checkpoint_prepare::save_lifecycle(
            Path::new(string(v, "prefix")?),
            Path::new(string(v, "workspace")?),
            string(v, "raw")?.as_bytes(),
            string(v, "now")?,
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
