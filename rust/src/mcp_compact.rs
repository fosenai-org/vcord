//! Model-facing projection of Cord MCP tool results (C2a).
//!
//! Hosts hand `structuredContent` to the model, so every audit field of a full
//! result is carried in every later request. A host registration opts in with
//! `CORD_PLG_MCP_DETAIL=compact`; the server then returns, for the three Cord
//! tools, one projection of the same native result: what the model acts on, and
//! the receipt fields the host hooks read. Machine clients (the environment
//! runtime, acceptance tests) start their own server without the variable and
//! keep the full result. Nothing is computed here: fields are copied or dropped.
use serde_json::{json, Map, Value};

const DETAIL_ENV: &str = "CORD_PLG_MCP_DETAIL";
/// Characters of verification output kept for the model; the full output stays
/// in the native receipt and its digest.
const OUTPUT_TAIL_CHARS: usize = 1000;

pub(crate) fn requested() -> bool {
    std::env::var(DETAIL_ENV).as_deref() == Ok("compact")
}

/// Any key that explains a refusal or the way out is kept wherever it appears.
fn explains(key: &str) -> bool {
    key.contains("reason") || key.contains("refus") || key.starts_with("next") || key == "error"
}

/// Flags whose false value is the default and carries nothing; any other
/// boolean (e.g. `eligible: false`) is a fact and is kept.
const DEFAULT_FALSE: [&str; 4] = ["human_action_required", "timed_out", "cancelled", "reused"];

fn present(key: &str, value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b || !DEFAULT_FALSE.contains(&key),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(_) => true,
    }
}

fn pick(source: &Value, keys: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(object) = source.as_object() {
        for (key, value) in object {
            if (keys.contains(&key.as_str()) || explains(key)) && present(key, value) {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    out
}

fn workflow(source: &Value) -> Option<Value> {
    let wf = source.get("workflow").filter(|w| w.is_object())?;
    let mut out = pick(
        wf,
        &["spec", "phase", "requested", "next_phase", "blocking"],
    );
    if let Some(completion) = wf.get("current_completion").filter(|c| c.is_object()) {
        out.insert(
            "completion".into(),
            Value::Object(pick(completion, &["status", "eligible", "blocking"])),
        );
    }
    Some(Value::Object(out))
}

fn start(source: &Value) -> Value {
    let mut out = pick(
        source,
        &[
            "result",
            "mode",
            "work_id",
            "workspace",
            "human_action_required",
            "other_task_changes",
            // R1: the view was not sent again (unchanged since this connection returned it).
            "view_unchanged",
            // W2: the task identity and, outside a workspace, where saved work is.
            "task",
            "workspaces_recent",
            "scan_complete",
        ],
    );
    let view = &source["agent_view"];
    if view["text"].is_string() {
        out.insert("view".into(), view["text"].clone());
    } else if let Some(since) = source["view_unchanged"]["since"].as_str() {
        // R1: say it in words, as the full form does.
        out.insert(
            "view".into(),
            json!(format!(
                "The first screen is unchanged since this connection returned it at {since}: nothing new. Pass full: true to get it again."
            )),
        );
    } else if view.is_object() {
        out.insert("view_unavailable".into(), view["reason_class"].clone());
    }
    // W3 N3: the same undelivered set as the full form.
    if view["view_incomplete"].is_object() {
        out.insert("view_incomplete".into(), view["view_incomplete"].clone());
    }
    if present("capsule_resource", &view["capsule_resource"]) {
        out.insert("view_resource".into(), view["capsule_resource"].clone());
    }
    if let Some(wf) = workflow(source) {
        out.insert("workflow".into(), wf);
    }
    Value::Object(out)
}

fn save(source: &Value) -> Value {
    let mut out = pick(
        source,
        &[
            "result",
            "work_id",
            "capsule_sha256",
            "human_action_required",
            "task_operation",
            "parent_work_id",
            "evidence_trimmed",
            "evidence_basis",
            "decision_frame",
            "obligation_sources_recorded",
            "source_candidates",
            "requirement_candidates",
            // Which capsule the list was read from, or that it could not be made.
            "requirement_candidates_source",
            "requirement_candidates_unavailable",
            // Flow relief: kept claims that name no requirement, and (through
            // `explains`) `next_claims`, the way to bind them.
            "requirement_claims_unbound",
            // R1: malformed claims left out of an otherwise published save.
            "claims_rejected",
            // SR-6b-1: present only near a limit; it is the warning itself.
            "capacity",
            // SR-1: present only when this save registered a requirement
            // without depends_on; it carries the change set that declares it.
            "dependencies_undeclared",
            "proposal_notice",
            "requirement_backings_recorded",
            "requirement_interpretations_recorded",
            // Present only when the save's own session facts stayed pending.
            "session_coverage",
            // User-facing text must survive compact projection byte-for-byte.
            "user_report",
        ],
    );
    // P2: the account, not the names; memory_start's view lists them. The C1
    // criterion account stays in full detail and on the first screen only: the
    // compact save must remain at most half its full form (compact_is_smaller).
    let unbacked = pick(&source["unbacked_requirements"], &["count", "total"]);
    if !unbacked.is_empty() {
        out.insert("unbacked_requirements".into(), Value::Object(unbacked));
    }
    // C1: the completion report keeps every per-requirement status and the
    // accounts; the claim texts (criterion, reading, unspecified) are dropped —
    // the full report is in memory report and the ledger.
    if let Some(report) = source.get("completion_report").filter(|r| r.is_object()) {
        let mut compact = pick(
            report,
            &[
                "schema",
                "result",
                "requirements",
                "instructions_without_source_link",
                "last_verification",
                "edits_after_last_verification",
                "cost",
                "note",
                // Declared conflicts and unchecked risks are what the reader
                // must see; short by construction (400-character points).
                "conflicts",
                "unchecked",
            ],
        );
        let per: Vec<Value> = report["per_requirement"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| Value::Object(pick(row, &["kind", "relation", "text", "status", "by"])))
            .collect();
        compact.insert("per_requirement".into(), Value::Array(per));

        out.insert("completion_report".into(), Value::Object(compact));
    }
    if let Some(wf) = workflow(source) {
        out.insert("workflow".into(), wf);
    }
    Value::Object(out)
}

fn verify(source: &Value) -> Value {
    let mut out = pick(
        source,
        &[
            "kind",
            "id",
            "command",
            "result",
            "exit_code",
            "tier",
            "reused",
            "timed_out",
            "cancelled",
            "signal",
            "duration_ms",
            "facts_sha256",
            "continuation",
        ],
    );
    if let Some(tail) = source["output_tail"].as_str() {
        let chars: Vec<char> = tail.chars().collect();
        let kept: String = chars[chars.len().saturating_sub(OUTPUT_TAIL_CHARS)..]
            .iter()
            .collect();
        out.insert("output_tail".into(), json!(kept));
    }
    // The recording's identity fields (schema, source, status, ids, event
    // references): the host hook resolves its observation of this reply by
    // them, and the agent names the run by `execution_id` (memory_save
    // backed_by). Keeping only the status left installed hosts with
    // unresolved observations.
    let recording = pick(
        &source["recording"],
        &[
            "schema",
            "source",
            "status",
            "work_id",
            "observation_id",
            "execution_id",
            "event_ref",
            "execution_ref",
        ],
    );
    if !recording.is_empty() {
        out.insert("recording".into(), Value::Object(recording));
    }
    Value::Object(out)
}

/// The compact form of one tool result, or the result unchanged when it is not
/// one of the projected shapes (bounded history pages, plain failures).
pub(crate) fn project(tool: &str, result: &Value) -> Value {
    let source = &result["structuredContent"];
    if !source.is_object() {
        return result.clone();
    }
    let mut compact = match tool {
        // Bounded pages (history, field details, whole items) are already the
        // model-facing shape; compacting them as a first screen drops the
        // very text they were asked for.
        "memory_start"
            if source.get("entries").is_none()
                && source.get("page").is_none()
                && !matches!(
                    source["command"].as_str(),
                    Some("checkpoint_detail" | "checkpoint_items" | "structure_audit")
                ) =>
        {
            start(source)
        }
        "memory_save" => save(source),
        "verify" => verify(source),
        _ => return result.clone(),
    };
    if let Some(context) = source.get("task_context") {
        // The selected identity is actionable; the connection/source metadata
        // is invariant for this transport and remains in the full result.
        // Unbound/refusal explanations must still reach the model.
        compact["task_context"] = if context["work_id"].is_string() {
            Value::Object(pick(context, &["work_id"]))
        } else {
            context.clone()
        };
    }
    // W1: the installation state is the way out, whichever tool it is on. A
    // refusal names both generations; a change that landed during the call
    // keeps its object and makes the reconnect the next step, so an ordinary
    // `next` never hides it.
    for key in ["installation", "installation_changed_during_call"] {
        if let Some(state) = source.get(key).filter(|v| v.is_object()) {
            compact[key] = state.clone();
        }
    }
    if source["installation_changed_during_call"].is_object() {
        compact["next"] = json!("reconnect_mcp");
    }
    if source["human_action_required"] == true
        || (source["installation"].is_object() && source["human_action_required"].is_boolean())
    {
        compact["human_action_required"] = source["human_action_required"].clone();
    }
    if let Some(policy) = source.get("host_recovery") {
        compact["host_recovery"] = policy.clone();
    }
    if let Some(recovery) = source
        .get("recovery")
        .filter(|v| v.is_object() && source["installation"].is_object())
    {
        compact["recovery"] = recovery.clone();
        compact["next"] = source["next"].clone();
    }
    // W1: a closing connection tells the model to call again, not to stop.
    if let Some(state) = source.get("connection").filter(|v| v.is_string()) {
        compact["connection"] = state.clone();
    }
    // Text and structured content are the same JSON, whichever one a host passes on.
    let text = compact.to_string();
    let mut out =
        json!({"content": [{"type": "text", "text": text}], "structuredContent": compact});
    if result["isError"] == true {
        out["isError"] = json!(true);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(sc: Value) -> Value {
        json!({"content": [{"type": "text", "text": "full"}], "structuredContent": sc})
    }

    #[test]
    fn task_context_keeps_identity_and_unbound_explanations_without_repeated_metadata() {
        for tool in ["memory_start", "memory_save", "verify"] {
            let full = wrap(json!({"result":"pass", "task_context":{
                "work_id":"work-0123456789abcdef0123456789abcdef",
                "binding":"mcp_connection", "trusted_user_input":false
            }}));
            let compact = project(tool, &full);
            assert_eq!(
                compact["structuredContent"]["task_context"],
                json!({"work_id":"work-0123456789abcdef0123456789abcdef"})
            );
            assert_eq!(
                serde_json::from_str::<Value>(compact["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
                compact["structuredContent"]
            );
            let unbound = wrap(json!({"result":"ready", "task_context":{
                "binding":"unbound", "reason":"no_active_saved_task",
                "trusted_user_input":false
            }}));
            assert_eq!(
                project(tool, &unbound)["structuredContent"]["task_context"],
                unbound["structuredContent"]["task_context"]
            );
            let refused = wrap(json!({"result":"failed", "task_context":{
                "work_id":"work-1", "reason":"conflict", "next":"select explicitly"
            }}));
            assert_eq!(
                project(tool, &refused)["structuredContent"]["task_context"],
                refused["structuredContent"]["task_context"]
            );
        }
    }

    #[test]
    fn start_keeps_view_state_and_completion_drops_audit_copies() {
        let full = wrap(json!({
            "result": "ready", "mode": "resume", "work_id": "work-1", "workspace": "/app",
            "binding": "not_run", "call_id": "not_run", "native_effect": "not_run", "receipt": "not_run",
            "next": "", "human_action_required": false, "instruction": "Continue...",
            "continuation": {"capsule_sha256": "sha256:aa", "capsule_locator": "file:///x"},
            "agent_view": {"text": "# Cord task state\n- to leave work: required_verification:final:current_receipt_missing\n",
                           "budget": 8192, "bytes": 90, "policy": "v0", "renderer": "agent-projection/3",
                           "capsule_sha256": "sha256:aa", "sections_given": ["continuation"]},
            "workflow": {"spec": "final-task/v0", "phase": "work", "next_phase": "finish", "entered_head": "abc",
                         "history": [], "verification_results": {"final": "missing"},
                         "blocking": ["required_verification:final:current_receipt_missing"],
                         "current_completion": {"status": "blocked", "eligible": false,
                             "authority": "native_workflow_adjudicator", "blocking": ["x"], "verification_results": {}}}
        }));
        let c = project("memory_start", &full);
        let sc = &c["structuredContent"];
        assert_eq!(sc["work_id"], "work-1");
        assert_eq!(sc["mode"], "resume");
        assert!(sc["view"]
            .as_str()
            .unwrap()
            .contains("current_receipt_missing"));
        assert_eq!(c["content"][0]["text"], json!(sc.to_string()));
        assert_eq!(
            sc["workflow"]["blocking"][0],
            "required_verification:final:current_receipt_missing"
        );
        assert_eq!(sc["workflow"]["completion"]["eligible"], false);
        for gone in [
            "binding",
            "call_id",
            "native_effect",
            "receipt",
            "continuation",
            "instruction",
            "next",
            "human_action_required",
        ] {
            assert!(sc.get(gone).is_none(), "{gone} kept");
        }
        assert!(sc["workflow"].get("verification_results").is_none());
        assert!(sc.to_string().len() < full["structuredContent"].to_string().len() / 2);
    }

    #[test]
    fn save_keeps_hook_receipt_and_refusal() {
        let full = wrap(
            json!({"result": "pass", "capsule_sha256": "sha256:bb", "work_id": "work-1",
            "capsule_locator": "file:///y", "checkpoint_kind": "workspace_continuation",
            "next": "cord-plg --json start", "workflow": {"phase": "work", "requested": "finish",
            "refused": "required_verification:final:missing", "blocking": ["a"], "spec": "s",
            "verification_results": {"final": "missing"}}}),
        );
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["result"], "pass");
        assert_eq!(sc["capsule_sha256"], "sha256:bb");
        assert_eq!(
            sc["workflow"]["refused"],
            "required_verification:final:missing"
        );
        assert_eq!(sc["next"], "cord-plg --json start");
        assert!(sc.get("capsule_locator").is_none());
    }

    #[test]
    fn completion_keeps_relation_ids_when_previews_are_identical() {
        let rows = json!([
            {"kind":"relation","relation":"r1.1","text":"same preview","status":{"value":"current","tag":"fact"},"by":{"check":"unit"}},
            {"kind":"relation","relation":"r1.2","text":"same preview","status":{"value":"failed","tag":"fact"},"by":{"check":"lint"}}
        ]);
        let full = wrap(json!({"result":"pass", "completion_report": {"per_requirement": rows}}));
        let actual = project("memory_save", &full);
        assert_eq!(
            actual["structuredContent"]["completion_report"]["per_requirement"],
            rows
        );
    }

    #[test]
    fn save_keeps_where_the_candidates_came_from() {
        let source = json!({"capsule_sha256": "sha256:bb", "same_as_saved": false});
        let full = wrap(
            json!({"result": "pass", "capsule_sha256": "sha256:aa", "work_id": "work-1",
            "requirement_candidates": [{"kind": "relation", "relation": "r1.1", "ref": "sha256:5eb555323660", "text": "t"}],
            "requirement_candidates_source": source,
            "requirement_candidates_unavailable": "refresh with memory_start"}),
        );
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["requirement_candidates"][0]["relation"], "r1.1");
        assert_eq!(sc["requirement_candidates_source"], source);
        assert_eq!(
            sc["requirement_candidates_unavailable"],
            "refresh with memory_start"
        );
    }

    #[test]
    fn save_keeps_the_undeclared_dependencies_notice() {
        let notice = json!({"relations": ["r3.1"], "meaning": "unknown, not none",
            "declare": {"structure_delta": {"read_revision": 3, "changes": [
                {"op": "depends_on_revise", "target": "r3.1", "add": []}]}}});
        let full = wrap(
            json!({"result": "pass", "capsule_sha256": "sha256:bb", "work_id": "work-1",
            "dependencies_undeclared": notice}),
        );
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["dependencies_undeclared"], notice);
    }

    #[test]
    fn save_keeps_an_unconfirmed_session_coverage() {
        let coverage = json!({"result":"inconclusive","reason":"session_lock_timeout: session s was being written"});
        let full =
            wrap(json!({"result":"pass","capsule_sha256":"sha256:aa","session_coverage":coverage}));
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["session_coverage"], coverage);
    }

    #[test]
    fn save_keeps_the_capacity_notice() {
        let notice = json!({"unresolved": {"current": 30, "limit": 32, "left": 2},
            "at_the_limit": "Close finished ones with unresolved_done and evidence."});
        let full = wrap(
            json!({"result": "pass", "capsule_sha256": "sha256:bb", "work_id": "work-1",
            "capacity": notice}),
        );
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["capacity"], notice);
    }

    #[test]
    fn save_keeps_the_evidence_basis() {
        let full = wrap(
            json!({"result": "pass", "capsule_sha256": "sha256:bb", "work_id": "work-1",
            "evidence_basis": {"recorded_runs": 2, "pass": 2, "fail": 0, "agent_chosen_runs": 2,
                               "declared_runs": 0, "declared_checks": 0}}),
        );
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["evidence_basis"]["declared_checks"], 0);
        assert_eq!(sc["evidence_basis"]["recorded_runs"], 2);
    }

    #[test]
    fn save_keeps_unavailable_counts_and_the_existing_way_out() {
        let full = wrap(
            json!({"result":"pass", "next":"inspect; declared checks unavailable: invalid JSON",
            "evidence_basis":{"recorded_runs":0, "declared_checks":null}}),
        );
        let compact = project("memory_save", &full);
        assert!(compact["structuredContent"]["evidence_basis"]["declared_checks"].is_null());
        assert_eq!(
            compact["structuredContent"]["next"],
            full["structuredContent"]["next"]
        );
        assert_eq!(
            serde_json::from_str::<Value>(compact["content"][0]["text"].as_str().unwrap()).unwrap(),
            compact["structuredContent"]
        );
    }

    #[test]
    fn save_keeps_the_decision_frame() {
        let full = wrap(
            json!({"result": "pass", "capsule_sha256": "sha256:bb", "work_id": "work-1",
            "decision_frame": {"open": 2, "closed": 1, "steps_since_last_closure": 37, "edits_after_last_verification": 3}}),
        );
        let sc = project("memory_save", &full)["structuredContent"].clone();
        assert_eq!(sc["decision_frame"]["open"], 2);
        assert_eq!(sc["decision_frame"]["steps_since_last_closure"], 37);
    }

    #[test]
    fn verify_keeps_outcome_and_bounded_tail() {
        let full = wrap(
            json!({"kind": "cord-plg-verify", "result": "fail", "exit_code": 1, "command": "pytest",
            "output_tail": "x".repeat(3000), "basis": {"head": "h"}, "execution_interval": {"a": 1},
            "public_verification": {"route": "r"}, "verification_request_id": "id", "output_sha256": "sha256:cc",
            "recording": {"status": "recorded", "work_id": "work-1", "event": {"big": "yes"}},
            "timed_out": false, "cancelled": false}),
        );
        let sc = project("verify", &full)["structuredContent"].clone();
        assert_eq!(sc["result"], "fail");
        assert_eq!(sc["exit_code"], 1);
        assert_eq!(sc["output_tail"].as_str().unwrap().len(), OUTPUT_TAIL_CHARS);
        assert_eq!(
            sc["recording"],
            json!({"status": "recorded", "work_id": "work-1"})
        );
        for gone in [
            "basis",
            "execution_interval",
            "public_verification",
            "verification_request_id",
            "timed_out",
        ] {
            assert!(sc.get(gone).is_none(), "{gone} kept");
        }
    }

    #[test]
    fn installation_refusal_and_change_survive_on_every_tool() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        for tool in ["memory_start", "memory_save", "verify"] {
            let refused = json!({"isError": true, "content": [{"type":"text","text":"no"}],
                "structuredContent": {"result": "failed", "reason_class": "installation_upgraded",
                    "human_action_required": false, "connection": "closing", "next": "reconnect_mcp",
                    "installation": {"started": {"native_sha256": a, "install_id": "one"},
                                     "now": {"started": null, "native_sha256": b, "install_id": "two"}}}});
            let c = project(tool, &refused);
            let sc = &c["structuredContent"];
            assert_eq!(c["isError"], true, "{tool}");
            assert_eq!(sc["reason_class"], "installation_upgraded");
            assert_eq!(sc["next"], "reconnect_mcp");
            assert_eq!(sc["connection"], "closing", "{tool}");
            // A closing connection asks the model to call again, not a human.
            assert_ne!(sc["human_action_required"], true, "{tool}");
            assert_eq!(sc["installation"]["started"]["native_sha256"], a);
            assert_eq!(sc["installation"]["now"]["native_sha256"], b);
            let text: Value =
                serde_json::from_str(c["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(text, *sc, "{tool}");

            let raced = wrap(
                json!({"result": "pass", "capsule_sha256": "sha256:cc", "exit_code": 0,
                "next": "cord-plg --json start",
                "user_report": {"status": "unavailable", "reason": "installation_upgraded_during_call", "capsule_sha256": "sha256:cc"},
                "installation_changed_during_call": {"started": {"native_sha256": a}, "now": {"native_sha256": b}, "next": "reconnect_mcp"}}),
            );
            let sc = project(tool, &raced)["structuredContent"].clone();
            assert_eq!(sc["result"], "pass", "{tool}: the native result stands");
            assert_eq!(
                sc["installation_changed_during_call"]["now"]["native_sha256"],
                b
            );
            assert_eq!(
                sc["next"], "reconnect_mcp",
                "{tool}: an ordinary next must not hide the reconnect"
            );
            if tool == "memory_save" {
                assert_eq!(
                    sc["user_report"]["reason"],
                    "installation_upgraded_during_call"
                );
                assert_eq!(sc["capsule_sha256"], "sha256:cc");
            }
        }
    }

    #[test]
    fn errors_history_pages_and_unknown_tools_pass_through_or_stay_errors() {
        let failed = json!({"content": [{"type":"text","text":"no"}], "isError": true,
            "structuredContent": {"result": "failed", "reason_class": "work_id_binding_conflict", "reason": "x",
                                  "next_call": {"name": "memory_start"}}});
        let c = project("memory_save", &failed);
        assert_eq!(c["isError"], true);
        assert_eq!(
            c["structuredContent"]["reason_class"],
            "work_id_binding_conflict"
        );
        assert_eq!(c["structuredContent"]["next_call"]["name"], "memory_start");
        let page = wrap(json!({"command": "history", "entries": [1], "page": {"n": 1}}));
        assert_eq!(project("memory_start", &page), page);
        // Field details and whole-item pages carry the text asked for.
        for command in ["checkpoint_detail", "checkpoint_items", "structure_audit"] {
            let detail = wrap(json!({"result": "pass", "command": command, "text": "kept",
                                     "items": [{"text": "kept"}], "capsule_sha256": "sha256:aa"}));
            assert_eq!(project("memory_start", &detail), detail);
        }
        // W5 step 6: an audit page and its bounded budget error are the
        // model-facing shape too; compacting them drops the rows asked for.
        let audit_error = wrap(
            json!({"result": "budget_too_small", "command": "structure_audit",
                                      "needed_bytes": 3000, "from": 1}),
        );
        assert_eq!(project("memory_start", &audit_error), audit_error);
        let plain = json!({"content": [{"type":"text","text":"message"}]});
        assert_eq!(project("verify", &plain), plain);
        assert_eq!(project("other", &page), page);
    }
}
