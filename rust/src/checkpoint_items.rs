//! W3 slice 1 (N1a–N1e): whole-item reads of one verified capsule.
//!
//! This is transport of fields the capsule already holds, not a second store
//! and not a completion decision. Every item carries a snapshot reference
//! `{task, capsule_sha256, field, position | relation_id}`: it names a place in
//! this one capsule only, never a lifetime identity across versions. A page
//! returns whole items only; an item that does not fit the page is named with
//! the budget it needs and the page does not move past it; an item larger than
//! the hard result limit is sent in lossless chunks that count as obtained only
//! once reassembled and checked against the item's digest.
use serde_json::{json, Map, Value};

/// Fields that are read item by item. `stage`, `summary` and `evidenceRefs`
/// keep the byte-offset reader they had.
pub const ITEM_FIELDS: [&str; 5] = [
    "unresolved",
    "constraints",
    "objective",
    "next",
    "structure",
];
/// The complete-result budget of a details call (text and structuredContent).
pub const MIN_BYTES: usize = 2048;
pub const MAX_BYTES: usize = 32768;
/// The largest budget every details field and every client takes: the item
/// limit before it grew, and still the limit of the byte fields.
pub const COMMON_MAX_BYTES: usize = 16384;

pub struct Snapshot<'a> {
    pub task: &'a Value,
    pub capsule: &'a Value,
    pub capsule_sha256: &'a str,
    /// `record.validity` of the start that selected this capsule.
    pub validity: &'a Value,
    /// `task_structure::review` of this start (resource findings per relation).
    pub structure_review: &'a Value,
    /// Same undeclared-dependency decision and world observation as start.
    pub structure_undeclared: &'a Value,
    pub now_identity: &'a Value,
    /// Open obligation sources keyed by text digest (may be null).
    pub obligation_sources: &'a Value,
    /// SR-6b-2a: `session::settlement_view` of the structure (null: no
    /// settlement proposal is pending). Shown with the structure field only.
    pub settlement: &'a Value,
}

pub struct Request<'a> {
    pub field: &'a str,
    pub from: usize,
    pub budget: usize,
    /// Continue a chunked item (item `from`) at this byte offset.
    pub chunk_offset: Option<usize>,
}

enum Items {
    Known(Vec<Value>),
    Unknown(Value),
}

fn reference(s: &Snapshot<'_>, field: &str, position: usize, relation: Option<&str>) -> Value {
    let mut r = json!({"task": s.task, "capsule_sha256": s.capsule_sha256,
                       "field": field, "position": position});
    if let Some(id) = relation {
        r["relation_id"] = json!(id);
    }
    r
}

/// The text an item is identified and chunked by: the stored string, or the
/// compact JSON of a structured item (next object, relation).
fn item_text(value: &Value) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => value.to_string(),
    }
}

fn items_of(s: &Snapshot<'_>, field: &str) -> Items {
    if field == "structure" {
        let relations = s.capsule["structure"]["relations"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        return Items::Known(
            relations
                .iter()
                .enumerate()
                .map(|(position, relation)| {
                    let id = relation["id"].as_str();
                    let text = item_text(relation);
                    json!({"ref": reference(s, field, position, id),
                           "relation": relation,
                           "review": id.map_or(Value::Null, |id| s.structure_review["relations"][id].clone()),
                           "dependencies_undeclared": s.structure_undeclared.as_array()
                               .is_some_and(|ids| ids.iter().any(|v| v.as_str() == id)),
                           "text_sha256": crate::checkpoint_format::digest(text.as_bytes())})
                })
                .collect(),
        );
    }
    let stored = &s.capsule["fields"][field];
    if stored["state"] != "known" {
        // unknown is not an empty list: keep the stored reason.
        return Items::Unknown(
            json!({"state": stored["state"].as_str().unwrap_or("unknown"),
                                     "reason": stored.get("reason").cloned().unwrap_or(json!("not_provided"))}),
        );
    }
    let values: Vec<Value> = match &stored["value"] {
        Value::Array(list) => list.clone(),
        Value::Null => Vec::new(),
        single => vec![single.clone()],
    };
    Items::Known(
        values
            .iter()
            .enumerate()
            .map(|(position, value)| {
                let text = item_text(value);
                let digest = crate::memory_save::obligation_sources::text_digest(&text);
                let mut item = json!({"ref": reference(s, field, position, None),
                                      "text": value, "text_sha256": digest});
                if field == "unresolved" {
                    if let Some(source) = s.obligation_sources.get(&digest) {
                        item["source"] = source.clone();
                    }
                }
                item
            })
            .collect(),
    )
}

fn base(s: &Snapshot<'_>, field: &str) -> Map<String, Value> {
    let validity = if field == "structure" {
        json!("per_relation_review")
    } else {
        s.validity[field].as_str().unwrap_or("unknown").into()
    };
    let mut out = Map::new();
    out.insert("result".into(), json!("pass"));
    out.insert("command".into(), json!("checkpoint_items"));
    out.insert("work_id".into(), s.task.clone());
    out.insert("capsule_sha256".into(), json!(s.capsule_sha256));
    out.insert("field".into(), json!(field));
    if field == "structure" && !s.settlement.is_null() {
        out.insert("settlement".into(), s.settlement.clone());
    }
    out.insert("basis_validity".into(), validity);
    // Snapshot text may stay fixed while resources or source observations move.
    // A consumer must not join pages/chunks from different observations.
    let observation = json!({"basis":s.now_identity,"review":s.structure_review,
        "undeclared":s.structure_undeclared,"validity":s.validity,"sources":s.obligation_sources});
    out.insert(
        "observation_sha256".into(),
        json!(crate::checkpoint_format::digest(
            observation.to_string().as_bytes()
        )),
    );
    out
}

/// Read one page. `size` measures the complete result the caller will send
/// (for MCP: the wrapped tool result), so the budget is the whole response.
pub fn page(
    s: &Snapshot<'_>,
    q: &Request<'_>,
    size: impl Fn(&Value) -> usize,
) -> Result<Value, String> {
    if !ITEM_FIELDS.contains(&q.field) {
        return Err("unsupported details field".into());
    }
    if !(MIN_BYTES..=MAX_BYTES).contains(&q.budget) {
        return Err(format!(
            "details.max_bytes must be between {MIN_BYTES} and {MAX_BYTES}"
        ));
    }
    let mut out = base(s, q.field);
    let items = match items_of(s, q.field) {
        Items::Unknown(state) => {
            if q.from != 0 || q.chunk_offset.is_some() {
                return Err("invalid details position".into());
            }
            out.insert("state".into(), state["state"].clone());
            out.insert("reason".into(), state["reason"].clone());
            out.insert("total".into(), Value::Null);
            out.insert("items".into(), json!([]));
            out.insert("next_from".into(), Value::Null);
            // Not read to the end: there is nothing known to read.
            out.insert("complete".into(), json!(false));
            return Ok(Value::Object(out));
        }
        Items::Known(items) => items,
    };
    out.insert("state".into(), json!("known"));
    out.insert("total".into(), json!(items.len()));
    if q.from > items.len() || (q.from == items.len() && q.chunk_offset.is_some()) {
        return Err("invalid details position".into());
    }
    if let Some(offset) = q.chunk_offset {
        return chunk(out, &items[q.from], q.from, offset, q.budget, &size);
    }
    let reply = |out: &Map<String, Value>, taken: &[Value], next: usize| {
        let mut o = out.clone();
        o.insert("from".into(), json!(q.from));
        o.insert("items".into(), Value::Array(taken.to_vec()));
        let done = next >= items.len();
        o.insert(
            "next_from".into(),
            if done { Value::Null } else { json!(next) },
        );
        // Complete means: this field of this capsule has no item left after
        // this page. It says nothing about the task being complete.
        o.insert("complete".into(), json!(done));
        Value::Object(o)
    };
    let mut end = q.from;
    while end < items.len() && size(&reply(&out, &items[q.from..=end], end + 1)) <= q.budget {
        end += 1;
    }
    if end > q.from || q.from == items.len() {
        return Ok(reply(&out, &items[q.from..end], end));
    }
    // The next item does not fit this page. Do not move past it.
    let needed = size(&reply(&out, &items[q.from..=q.from], q.from + 1));
    let mut o = reply(&out, &[], q.from);
    o["blocked"] =
        json!({"ref": items[q.from]["ref"], "needed_bytes": needed, "how": way_past(needed)});
    o["complete"] = json!(false);
    Ok(o)
}

/// What a caller does about an item that needs `needed` bytes. A client that
/// cannot ask for more than COMMON_MAX_BYTES is always given a step it can take.
fn way_past(needed: usize) -> &'static str {
    if needed <= COMMON_MAX_BYTES {
        "retry with max_bytes >= needed_bytes"
    } else if needed <= MAX_BYTES {
        "retry with max_bytes >= needed_bytes, or read it in chunks with offset 0"
    } else {
        "item exceeds the result limit: read it in chunks with offset 0"
    }
}

/// Lossless chunks of one item. A chunk is transport, not a requirement: the
/// item counts as obtained only when the concatenated chunks hash to
/// `item_sha256`. The JSON item includes source and current applicability;
/// the nested text_sha256 remains the text/source lookup key, not this digest.
fn chunk(
    out: Map<String, Value>,
    item: &Value,
    position: usize,
    offset: usize,
    budget: usize,
    size: &impl Fn(&Value) -> usize,
) -> Result<Value, String> {
    let text = item.to_string();
    if offset >= text.len() || !text.is_char_boundary(offset) {
        return Err("invalid details chunk_offset".into());
    }
    let digest = crate::checkpoint_format::digest(text.as_bytes());
    let reply = |end: usize| {
        let mut o = out.clone();
        o.insert("from".into(), json!(position));
        o.insert("items".into(), json!([]));
        o.insert("next_from".into(), json!(position));
        o.insert("complete".into(), json!(false));
        o.insert(
            "chunk".into(),
            json!({"ref": item["ref"], "item_sha256": digest, "encoding":"json_item", "total_bytes": text.len(),
                   "offset": offset, "text": &text[offset..end],
                   "next_offset": if end == text.len() { Value::Null } else { json!(end) },
                   "assembled": "join only one observation; verify item_sha256, then parse the complete JSON item"}),
        );
        Value::Object(o)
    };
    // Largest UTF-8 boundary that keeps the whole result within budget.
    let (mut low, mut high) = (offset, text.len());
    while low < high {
        let mut mid = low + (high - low).div_ceil(2);
        while !text.is_char_boundary(mid) {
            mid -= 1;
        }
        if mid <= low {
            mid = low + text[low..].chars().next().map_or(1, char::len_utf8);
            if mid > high {
                break;
            }
        }
        if size(&reply(mid)) <= budget {
            low = mid;
        } else {
            high = mid - 1;
            while high > low && !text.is_char_boundary(high) {
                high -= 1;
            }
        }
    }
    if low == offset {
        return Err("details metadata exceeds budget".into());
    }
    Ok(reply(low))
}

/// N1c: resolve `unresolved_done` items that carry a snapshot `ref` against
/// the parent this save is composed from. A reference names a position in that
/// exact capsule of that task; any other capsule is a stale read (refresh),
/// never re-mapped onto a newer list. Resolution happens before composition and
/// the publisher's parent check makes the whole save atomic.
pub fn resolve_done_refs(
    partial: &Value,
    parent_digest: Option<&str>,
    parent_task: &Value,
    open: &[Value],
) -> Result<Option<Value>, String> {
    let Some(done) = partial.get("unresolved_done").and_then(Value::as_array) else {
        return Ok(None);
    };
    if !done.iter().any(|d| d.get("ref").is_some()) {
        return Ok(None);
    }
    let mut resolved = Vec::with_capacity(done.len());
    for item in done {
        let Some(map) = item.as_object() else {
            resolved.push(item.clone());
            continue;
        };
        let Some(r) = map.get("ref") else {
            resolved.push(item.clone());
            continue;
        };
        let r = r.as_object().ok_or("field_invalid:unresolved_done.ref")?;
        if r.keys().any(|k| {
            !matches!(
                k.as_str(),
                "task" | "capsule_sha256" | "field" | "position" | "text_sha256"
            )
        }) {
            return Err("field_invalid:unresolved_done.ref".into());
        }
        if r.get("field").and_then(Value::as_str) != Some("unresolved") {
            return Err("field_invalid:unresolved_done.ref".into());
        }
        let position = r
            .get("position")
            .and_then(Value::as_u64)
            .and_then(|p| usize::try_from(p).ok())
            .ok_or("field_invalid:unresolved_done.ref")?;
        let digest = r
            .get("capsule_sha256")
            .and_then(Value::as_str)
            .ok_or("field_invalid:unresolved_done.ref")?;
        if r.get("task").unwrap_or(&Value::Null) != parent_task {
            return Err("checkpoint_ref_task_mismatch".into());
        }
        if Some(digest) != parent_digest {
            return Err("checkpoint_ref_stale".into());
        }
        let stored = open
            .get(position)
            .and_then(Value::as_str)
            .ok_or("checkpoint_ref_stale")?;
        if let Some(expected) = r.get("text_sha256") {
            let expected = expected
                .as_str()
                .ok_or("field_invalid:unresolved_done.ref")?;
            if crate::memory_save::obligation_sources::text_digest(stored) != expected {
                return Err("checkpoint_ref_mismatch".into());
            }
        }
        if let Some(index) = map.get("index") {
            if index.as_u64() != Some(position as u64) {
                return Err("checkpoint_ref_mismatch".into());
            }
        }
        let mut item = map.clone();
        item.remove("ref");
        item.insert("index".into(), json!(position));
        resolved.push(Value::Object(item));
    }
    let mut out = partial.clone();
    out["unresolved_done"] = Value::Array(resolved);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_parts() -> (Value, Value, Value, Value, Value) {
        let capsule = json!({"fields": {
            "unresolved": {"state": "known", "value": ["a", "b", "a", "c"]},
            "constraints": {"state": "unknown", "reason": "not_provided"},
            "objective": {"state": "known", "value": "goal"},
            "next": {"state": "known", "value": {"kind": "instruction", "text": "go"}}},
            "structure": {"relations": [{"id": "r1.1", "kind": "boundary", "text": "do not edit tests/ unless asked", "accepted": "user"}]}});
        (
            capsule,
            json!("work-x"),
            json!({"unresolved": "fresh"}),
            json!({"relations": {"r1.1": [{"kind": "missing", "resource": "spec.md"}]}}),
            json!({}),
        )
    }

    fn snap<'a>(p: &'a (Value, Value, Value, Value, Value)) -> Snapshot<'a> {
        Snapshot {
            task: &p.1,
            capsule: &p.0,
            capsule_sha256: "sha256:aa",
            validity: &p.2,
            structure_review: &p.3,
            structure_undeclared: &Value::Null,
            now_identity: &Value::Null,
            obligation_sources: &p.4,
            settlement: &Value::Null,
        }
    }

    fn len(v: &Value) -> usize {
        v.to_string().len()
    }

    fn q(field: &str, from: usize, budget: usize) -> Request<'_> {
        Request {
            field,
            from,
            budget,
            chunk_offset: None,
        }
    }

    #[test]
    fn pages_hold_whole_items_and_references_name_the_snapshot() {
        let p = snapshot_parts();
        let r = page(&snap(&p), &q("unresolved", 0, 4096), len).unwrap();
        assert_eq!(r["total"], 4);
        assert_eq!(r["complete"], true);
        assert_eq!(r["items"][2]["text"], "a");
        assert_eq!(r["items"][2]["ref"]["position"], 2);
        assert_eq!(r["items"][2]["ref"]["capsule_sha256"], "sha256:aa");
        // Same text, different references: duplicates stay distinct items.
        assert_ne!(r["items"][0]["ref"], r["items"][2]["ref"]);
        assert_eq!(r["items"][0]["text_sha256"], r["items"][2]["text_sha256"]);
        // Reading the same snapshot twice gives the same references.
        assert_eq!(r, page(&snap(&p), &q("unresolved", 0, 4096), len).unwrap());
    }

    #[test]
    fn unknown_is_not_an_empty_list() {
        let p = snapshot_parts();
        let r = page(&snap(&p), &q("constraints", 0, 4096), len).unwrap();
        assert_eq!(r["state"], "unknown");
        assert_eq!(r["reason"], "not_provided");
        assert!(r["total"].is_null());
        assert_eq!(r["complete"], false);
    }

    #[test]
    fn structure_reads_relations_with_their_review() {
        let p = snapshot_parts();
        let r = page(&snap(&p), &q("structure", 0, 4096), len).unwrap();
        assert_eq!(r["items"][0]["ref"]["relation_id"], "r1.1");
        assert_eq!(
            r["items"][0]["relation"]["text"],
            "do not edit tests/ unless asked"
        );
        assert_eq!(r["items"][0]["review"][0]["kind"], "missing");
        assert_eq!(r["basis_validity"], "per_relation_review");
    }

    #[test]
    fn single_fields_are_one_item() {
        let p = snapshot_parts();
        let r = page(&snap(&p), &q("next", 0, 4096), len).unwrap();
        assert_eq!(r["total"], 1);
        assert_eq!(r["items"][0]["text"]["text"], "go");
    }

    #[test]
    fn a_page_never_splits_or_skips_an_item() {
        let long = "x".repeat(3000);
        let mut p = snapshot_parts();
        p.0["fields"]["unresolved"]["value"] = json!(["short", long, "after"]);
        let first = page(&snap(&p), &q("unresolved", 0, 2048), len).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 1);
        assert_eq!(first["next_from"], 1);
        let blocked = page(&snap(&p), &q("unresolved", 1, 2048), len).unwrap();
        assert_eq!(blocked["items"], json!([]));
        assert_eq!(blocked["next_from"], 1, "does not move past the item");
        let needed = blocked["blocked"]["needed_bytes"].as_u64().unwrap() as usize;
        assert!(needed > 2048 && needed <= MAX_BYTES);
        let whole = page(&snap(&p), &q("unresolved", 1, needed), len).unwrap();
        assert_eq!(whole["items"][0]["text"], json!(long));
        assert!(len(&whole) <= needed);
    }

    #[test]
    fn an_item_past_the_common_limit_can_be_read_either_way() {
        let long = "x".repeat(20000);
        let mut p = snapshot_parts();
        p.0["fields"]["unresolved"]["value"] = json!([long]);
        let blocked = page(&snap(&p), &q("unresolved", 0, COMMON_MAX_BYTES), len).unwrap();
        let needed = blocked["blocked"]["needed_bytes"].as_u64().unwrap() as usize;
        assert!(needed > COMMON_MAX_BYTES && needed <= MAX_BYTES);
        assert_eq!(
            blocked["blocked"]["how"],
            "retry with max_bytes >= needed_bytes, or read it in chunks with offset 0"
        );
        let whole = page(&snap(&p), &q("unresolved", 0, needed), len).unwrap();
        assert_eq!(whole["items"][0]["text"], json!(long));
        let (mut joined, mut offset) = (String::new(), Some(0usize));
        while let Some(at) = offset {
            let request = Request {
                field: "unresolved",
                from: 0,
                budget: COMMON_MAX_BYTES,
                chunk_offset: Some(at),
            };
            let r = page(&snap(&p), &request, len).unwrap();
            assert!(len(&r) <= COMMON_MAX_BYTES);
            joined.push_str(r["chunk"]["text"].as_str().unwrap());
            offset = r["chunk"]["next_offset"].as_u64().map(|n| n as usize);
            if let Some(next) = offset {
                assert!(next > at, "chunks must advance");
            }
        }
        let item: Value = serde_json::from_str(&joined).unwrap();
        assert_eq!(item, whole["items"][0]);
        assert_eq!(
            way_past(COMMON_MAX_BYTES),
            "retry with max_bytes >= needed_bytes"
        );
        assert_eq!(
            way_past(MAX_BYTES + 1),
            "item exceeds the result limit: read it in chunks with offset 0"
        );
    }

    #[test]
    fn oversize_items_chunk_losslessly_and_terminate() {
        let long: String = "边界".repeat(11000) + "，但不得修改 tests/";
        let mut p = snapshot_parts();
        p.0["fields"]["unresolved"]["value"] = json!([long]);
        let key = crate::memory_save::obligation_sources::text_digest(&long);
        p.4 = json!({key: {"session":"source-session","quote":"preserve this source"}});
        let blocked = page(&snap(&p), &q("unresolved", 0, MAX_BYTES), len).unwrap();
        assert!(blocked["blocked"]["needed_bytes"].as_u64().unwrap() as usize > MAX_BYTES);
        let mut joined = String::new();
        let mut offset = Some(0usize);
        let mut steps = 0;
        let mut digest = String::new();
        while let Some(at) = offset {
            steps += 1;
            assert!(steps < 100, "chunks must terminate");
            let r = page(
                &snap(&p),
                &Request {
                    field: "unresolved",
                    from: 0,
                    budget: 4096,
                    chunk_offset: Some(at),
                },
                len,
            )
            .unwrap();
            assert!(len(&r) <= 4096);
            assert_eq!(r["complete"], false);
            joined.push_str(r["chunk"]["text"].as_str().unwrap());
            digest = r["chunk"]["item_sha256"].as_str().unwrap().to_owned();
            offset = r["chunk"]["next_offset"].as_u64().map(|n| n as usize);
        }
        assert_eq!(
            serde_json::from_str::<Value>(&joined).unwrap()["text"],
            long
        );
        assert_eq!(digest, crate::checkpoint_format::digest(joined.as_bytes()));
    }

    #[test]
    fn budget_and_positions_are_checked() {
        let p = snapshot_parts();
        assert!(page(&snap(&p), &q("unresolved", 0, 1000), len).is_err());
        assert!(page(&snap(&p), &q("unresolved", 9, 4096), len).is_err());
        assert!(page(&snap(&p), &q("stage", 0, 4096), len).is_err());
        let end = page(&snap(&p), &q("unresolved", 4, 4096), len).unwrap();
        assert_eq!(end["items"], json!([]));
        assert_eq!(end["complete"], true);
    }

    fn done(r: Value) -> Value {
        json!({"unresolved_done": [{"ref": r, "evidence": {"locator": "x"}}]})
    }

    #[test]
    fn references_close_only_in_their_own_snapshot() {
        let open = vec![json!("a"), json!("b"), json!("a")];
        let task = json!("work-x");
        let r = |pos: usize, cap: &str, t: Value| json!({"task": t, "capsule_sha256": cap, "field": "unresolved", "position": pos});
        let ok = resolve_done_refs(
            &done(r(2, "sha256:aa", task.clone())),
            Some("sha256:aa"),
            &task,
            &open,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            ok["unresolved_done"][0]["index"], 2,
            "the second 'a', not the first"
        );
        assert!(ok["unresolved_done"][0].get("ref").is_none());
        assert_eq!(
            resolve_done_refs(
                &done(r(0, "sha256:old", task.clone())),
                Some("sha256:aa"),
                &task,
                &open
            ),
            Err("checkpoint_ref_stale".into())
        );
        assert_eq!(
            resolve_done_refs(
                &done(r(0, "sha256:aa", json!("work-y"))),
                Some("sha256:aa"),
                &task,
                &open
            ),
            Err("checkpoint_ref_task_mismatch".into())
        );
        assert_eq!(
            resolve_done_refs(
                &done(r(5, "sha256:aa", task.clone())),
                Some("sha256:aa"),
                &task,
                &open
            ),
            Err("checkpoint_ref_stale".into())
        );
        let mut wrong = r(1, "sha256:aa", task.clone());
        wrong["text_sha256"] = json!(crate::memory_save::obligation_sources::text_digest("a"));
        assert_eq!(
            resolve_done_refs(&done(wrong), Some("sha256:aa"), &task, &open),
            Err("checkpoint_ref_mismatch".into())
        );
        let mut other = r(0, "sha256:aa", task.clone());
        other["field"] = json!("constraints");
        assert!(resolve_done_refs(&done(other), Some("sha256:aa"), &task, &open).is_err());
        // No parent capsule: every reference is stale.
        assert_eq!(
            resolve_done_refs(&done(r(0, "sha256:aa", task.clone())), None, &task, &open),
            Err("checkpoint_ref_stale".into())
        );
        // Requests without references pass through untouched.
        let plain = json!({"unresolved_done": [{"index": 0, "evidence": {"locator": "x"}}]});
        assert_eq!(
            resolve_done_refs(&plain, Some("sha256:aa"), &task, &open),
            Ok(None)
        );
    }
}
