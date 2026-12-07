//! Bounded transport of the existing history projection. Cursors refer to an
//! immutable prefix of the queried records, not a new store or task authority.
use super::*;
use sha2::{Digest, Sha256};

pub const DEFAULT_BYTES: usize = 4096;

fn digest(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

/// The exact MCP result whose serialized UTF-8 bytes the history budget covers.
/// CLI consumers receive its structured payload; RPC framing is outside it.
pub fn mcp_result(value: &Value) -> Value {
    let mut result = json!({"content": [{"type": "text", "text": value.to_string()}],
                            "structuredContent": value});
    if value["result"] != "pass" {
        result["isError"] = json!(true);
    }
    result
}

pub struct Query<'a> {
    pub kind: Option<&'a str>,
    pub grep: Option<&'a str>,
    pub last: usize,
    pub max_bytes: usize,
    pub cursor: Option<&'a str>,
    /// W3 3a: only the prompts with no source link (requires kind prompt).
    pub unlinked: bool,
}

// A checksum detects damaged references. It is not authorization: membership
// is re-read from native work selection and the snapshot is rehashed each time.
fn cursor(scope: &str, snapshot: &str, n: usize, u: usize, record: usize, byte: usize) -> String {
    let body = format!("1.{snapshot}.{n}.{u}.{record}.{byte}");
    format!("{body}.{}", digest(&json!([scope, body])))
}

pub fn read(
    prefix: &Path,
    workspace: &Path,
    work: Selection<'_>,
    q: Query<'_>,
) -> Result<Value, String> {
    if !(2048..=16384).contains(&q.max_bytes) {
        return Err("history max_bytes must be between 2048 and 16384".into());
    }
    if q.unlinked && q.kind != Some("prompt") {
        return Err("history unlinked requires kind prompt".into());
    }
    let mut raw = history_inner(
        prefix,
        workspace,
        q.kind,
        q.grep,
        q.unlinked,
        usize::MAX,
        work,
    )?;
    let root = raw.as_object_mut().unwrap().remove("_history_root");
    let scope = digest(&json!([
        fs::canonicalize(prefix).map_err(|e| e.to_string())?,
        fs::canonicalize(workspace).map_err(|e| e.to_string())?,
        work.id(),
        root,
        q.kind,
        q.grep,
        q.last,
        q.unlinked
    ]));
    let all = raw["entries"].as_array().cloned().unwrap_or_default();
    let unassigned = raw["unassigned"]["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let (n, u, mut record, mut byte, expected) = if let Some(token) = q.cursor {
        if token.len() > 512 {
            return Err("invalid history cursor".into());
        }
        let parts: Vec<_> = token.split('.').collect();
        if parts.len() != 7
            || parts[0] != "1"
            || digest(&json!([scope, parts[..6].join(".")])) != parts[6]
        {
            return Err("history cursor does not match this task/query or is damaged".into());
        }
        let number = |i: usize| {
            parts[i]
                .parse::<usize>()
                .map_err(|_| "invalid history cursor".to_owned())
        };
        (
            number(2)?,
            number(3)?,
            number(4)?,
            number(5)?,
            Some(parts[1].to_owned()),
        )
    } else {
        (all.len(), unassigned.len(), 0, 0, None)
    };
    if n > all.len() || u > unassigned.len() {
        return Err("history snapshot source is missing; start a new query".into());
    }
    let snapshot = digest(&json!([&all[..n], &unassigned[..u]]));
    if expected.is_some_and(|h| h != snapshot) {
        return Err("history snapshot changed; start a new query".into());
    }
    let selected = &all[n.saturating_sub(q.last)..n];
    let outside = &unassigned[u.saturating_sub(q.last)..u];
    let mut summary = unassigned_projection(unassigned[..u].to_vec(), q.last);
    summary.as_object_mut().unwrap().remove("entries");
    summary.as_object_mut().unwrap().remove("shown");
    let records: Vec<_> = selected
        .iter()
        .map(|v| ("entries", v))
        .chain(outside.iter().map(|v| ("unassigned", v)))
        .chain(std::iter::once(("unassigned_summary", &summary)))
        .collect();
    if record > records.len() || (record == records.len() && byte != 0) {
        return Err("history cursor position is invalid".into());
    }
    let mut result = json!({"command": "history", "result": raw["result"],
        "matched": n, "shown": 0, "entries": [], "fragments": [],
        "unassigned": {"matched": u, "shown": 0, "entries": [], "attribution":"unassigned", "summary_complete":false},
        "page": {"snapshot": snapshot, "max_bytes": q.max_bytes,
            "selected": {"entries": selected.len(), "unassigned": outside.len()},
            "start": {"record": record, "byte": byte}}});
    if let Some(id) = work.id() {
        result["work_id"] = json!(id);
    }
    if let Some(next) = raw.get("next") {
        result["next"] = next.clone();
    }
    let finish = |v: &mut Value, i: usize, b: usize| {
        v["shown"] = json!(v["entries"].as_array().unwrap().len());
        v["unassigned"]["shown"] = json!(v["unassigned"]["entries"].as_array().unwrap().len());
        v["page"]["end"] = json!({"record": i, "byte": b});
        v["page"]["next_cursor"] = if i < records.len() {
            json!(cursor(&scope, &snapshot, n, u, i, b))
        } else {
            Value::Null
        };
    };
    while record < records.len() {
        let (collection, value) = records[record];
        let text = value.to_string();
        if byte >= text.len() || !text.is_char_boundary(byte) {
            return Err("history cursor byte is invalid".into());
        }
        if byte == 0 {
            let mut whole = result.clone();
            if collection == "unassigned_summary" {
                whole["unassigned"]
                    .as_object_mut()
                    .unwrap()
                    .extend(summary.as_object().unwrap().clone());
                whole["unassigned"]["summary_complete"] = json!(true);
            } else {
                let list = if collection == "entries" {
                    &mut whole["entries"]
                } else {
                    &mut whole["unassigned"]["entries"]
                };
                list.as_array_mut().unwrap().push(value.clone());
            }
            finish(&mut whole, record + 1, 0);
            if mcp_result(&whole).to_string().len() <= q.max_bytes {
                result = whole;
                record += 1;
                continue;
            }
        }
        // Split the serialized record, not a lossy summary. No allocation of a
        // full char index; the search is bounded by this page's byte budget.
        let fragment = |end: usize| {
            let mut v = result.clone();
            v["fragments"].as_array_mut().unwrap().push(json!({
                "collection": collection, "record": record, "offset": byte,
                "total_bytes": text.len(), "sha256": digest(value),
                "data": &text[byte..end]}));
            let done = end == text.len();
            finish(
                &mut v,
                record + usize::from(done),
                if done { 0 } else { end },
            );
            v
        };
        let mut low = byte;
        let mut high = text.len().min(byte.saturating_add(q.max_bytes));
        while low < high {
            let mut mid = low + (high - low).div_ceil(2);
            while !text.is_char_boundary(mid) {
                mid -= 1;
            }
            if mid == low {
                mid = low + text[low..].chars().next().unwrap().len_utf8();
                if mid > high {
                    break;
                }
            }
            if mcp_result(&fragment(mid)).to_string().len() <= q.max_bytes {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        if low == byte {
            break;
        }
        result = fragment(low);
        if low == text.len() {
            record += 1;
            byte = 0;
        } else {
            byte = low;
        }
        break;
    }
    finish(&mut result, record, byte);
    if mcp_result(&result).to_string().len() > q.max_bytes
        || (record < records.len() && result["page"]["start"] == result["page"]["end"])
    {
        return Err("history budget cannot fit page metadata and one character".into());
    }
    Ok(result)
}
