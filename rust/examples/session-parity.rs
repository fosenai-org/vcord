//! Test-only JSON-lines adapter. Never installed or dispatched by cord-plg.
use cord_plg_kernel::{autosave, derive, event, session};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn string<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    request[key]
        .as_str()
        .ok_or_else(|| format!("{key} must be a string"))
}

fn rules<'a>(
    doc: &Value,
    cache: &'a mut Option<(Value, Vec<derive::Rule>)>,
) -> Result<&'a [derive::Rule], String> {
    // Replays share a grammar. Cache compiled rules, never projected results.
    if cache.as_ref().is_none_or(|(previous, _)| previous != doc) {
        *cache = Some((doc.clone(), derive::load_rules(doc)?));
    }
    Ok(&cache.as_ref().expect("loaded grammar").1)
}

fn project(
    request: &Value,
    cache: &mut Option<(Value, Vec<derive::Rule>)>,
) -> Result<Value, String> {
    match request["op"].as_str() {
        Some("auto-compose") => autosave::compose(
            &request["base"],
            &request["derived"],
            request["note"].as_str(),
        ),
        Some("session-open") => session::open(
            Path::new(string(request, "prefix")?),
            string(request, "sid")?,
            string(request, "workspace")?,
            string(request, "host")?,
            request["source"].as_str(),
            string(request, "now")?,
        ),
        Some("session-record") => session::record(
            Path::new(string(request, "prefix")?),
            string(request, "sid")?,
            &request["event"],
            string(request, "now")?,
        ),
        Some("session-end") => session::end(
            Path::new(string(request, "prefix")?),
            string(request, "sid")?,
            string(request, "kind")?,
            string(request, "now")?,
        ),
        Some("session-read") => session::read(
            Path::new(string(request, "prefix")?),
            string(request, "sid")?,
        ),
        Some("session-list") => session::sessions_for(
            Path::new(string(request, "prefix")?),
            string(request, "workspace")?,
        ),
        Some("session-latest") => session::latest_open(
            Path::new(string(request, "prefix")?),
            string(request, "workspace")?,
        ),
        Some("auto-from-session") => {
            let prefix = Path::new(string(request, "prefix")?);
            let session = session::read(prefix, string(request, "sid")?)?;
            let doc: Value = serde_json::from_slice(
                &std::fs::read(prefix.join("bin/verifiers/v1.json")).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let d = derive::derive(&session, rules(&doc, cache)?, None)?;
            autosave::compose(&request["base"], &d, request["note"].as_str())
        }
        Some("event") => event::tool_event(
            &request["event"],
            request["workspace"]
                .as_str()
                .ok_or("workspace must be a string")?,
        ),
        Some("classify") => derive::classify(&request["event"], rules(&request["rules"], cache)?),
        Some("derive") => derive::derive(
            &request["session"],
            rules(&request["rules"], cache)?,
            request["since"].as_str(),
        ),
        Some("stage") => {
            derive::stage(&request["derived"], request["note"].as_str()).map(Value::String)
        }
        Some("evidence") => {
            derive::evidence(&request["derived"], request["limit"].as_i64().unwrap_or(8))
        }
        _ => Err("unknown differential-test operation".into()),
    }
}

fn envelope(request: &Value, cache: &mut Option<(Value, Vec<derive::Rule>)>) -> Value {
    // A partial sweep is not success, but already marked IDs must still reach
    // the future folding consumer. Never collapse this error to a bare string.
    let reply = if request["op"] == "session-sweep" {
        let args = (|| -> Result<_, String> {
            Ok((
                Path::new(string(request, "prefix")?),
                string(request, "workspace")?,
                string(request, "sid")?,
                string(request, "now")?,
            ))
        })();
        match args {
            Ok((prefix, workspace, sid, now)) => {
                return match session::sweep_killed(prefix, workspace, sid, now) {
                    Ok(result) => json!({"ok": true, "result": result}),
                    Err(error) => {
                        json!({"ok": false, "error": error.message, "marked": error.marked})
                    }
                };
            }
            Err(error) => Err(error),
        }
    } else {
        project(request, cache)
    };
    match reply {
        Ok(result) => json!({"ok": true, "result": result}),
        Err(error) => json!({"ok": false, "error": error}),
    }
}

fn main() -> io::Result<()> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    let mut cache = None;
    for line in io::stdin().lock().lines() {
        let reply = match line {
            Ok(line) => serde_json::from_str::<Value>(&line)
                .map_err(|e| e.to_string())
                .map(|r| envelope(&r, &mut cache)),
            Err(e) => Err(e.to_string()),
        };
        let envelope = match reply {
            Ok(result) => result,
            Err(error) => json!({"ok": false, "error": error}),
        };
        writeln!(output, "{envelope}")?;
        output.flush()?;
    }
    Ok(())
}
