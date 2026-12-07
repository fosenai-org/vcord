//! Workshop stdin adapter. Never opens a Cord prefix; not installed.
//! Compile the production fold, rather than copying its classification into Python.
#[allow(dead_code)]
#[path = "../src/task_report/ledger_facts.rs"]
mod ledger_facts;

use cord_plg_kernel::checkpoint_format::parse_exact;
use ledger_facts::{Facts, Key};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

fn row(key: &str, value: &Value) -> Value {
    // Keep native JSON opaque across the Python boundary, including arbitrary
    // precision numbers. Python float decoding must not alter ledger facts.
    json!({"id":key, "workspace":value["workspace"].as_str().unwrap_or(""),
           "body_json":serde_json::to_string(value).unwrap()})
}

fn main() {
    let mut facts = Facts::default();
    let mut rows = BTreeMap::<String, Value>::new();
    for line in io::stdin().lock().lines() {
        let result = (|| -> Result<Value, String> {
            let input = parse_exact(line.map_err(|e| e.to_string())?.as_bytes())?;
            let operation = input["operation"].as_str().ok_or("missing operation")?;
            if operation == "snapshot" {
                return Ok(json!({"rows":rows.values().collect::<Vec<_>>(), "decoded":0}));
            }
            if !matches!(operation, "reset" | "append") {
                return Err("unknown operation".into());
            }
            // Parse the whole batch before mutating: a bad tail cannot leave a
            // successful prefix in this process for the next request to reuse.
            let raw = input["lines"].as_array().ok_or("missing lines")?;
            let decoded: Vec<Value> = raw
                .iter()
                .map(|v| {
                    let text = v.as_str().ok_or("line must be text")?;
                    if !text.ends_with('\n') {
                        return Err("unfinished source line".into());
                    }
                    let value = parse_exact(text.as_bytes())?;
                    if !value.is_object() {
                        return Err("source row is not object".into());
                    }
                    Ok(value)
                })
                .collect::<Result<_, String>>()?;
            if operation == "reset" {
                facts = Facts::default();
                rows.clear();
            }
            let count = decoded.len();
            let mut changes = Vec::new();
            for value in decoded {
                facts.consume(value, true, |key, before, after| {
                    let id = match key {
                        Key::Checkpoint(digest) => format!("checkpoint:{digest}"),
                        Key::Claim(index) => format!("claim:{index:020}"),
                    };
                    let after = row(&id, after);
                    changes.push(json!([before.map(|v| row(&id, v)), after]));
                    rows.insert(id, after);
                });
            }
            Ok(json!({"changes":changes, "decoded":count}))
        })();
        let reply = match result {
            Ok(value) => json!({"ok":true,"result":value}),
            Err(error) => json!({"ok":false,"error":error}),
        };
        println!("{reply}");
        io::stdout().flush().unwrap();
    }
}
