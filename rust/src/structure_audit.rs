//! W5 step 6: a read-only audit of the relations that are in force.
//!
//! Relations accepted before step 4 carry no mapping, approval or confirmed
//! fields; some of them were registered from material (before S0), from an
//! answer such as "好的" (before D4), from a conditional sentence, or as a
//! hard block without a verified mapping. This audit re-reads each accepted
//! relation's original record with today's rules and names what it finds as
//! risks. It writes nothing: no capsule, no revision, no approval. A risk is
//! not a revocation; an empty risk list says only that these rules found
//! nothing, never that the relation's meaning is right.
//!
//! Two source chains are kept apart: the record a relation was first
//! registered from, and the confirmation that later put it in force
//! (`user_confirmed`). A relation confirmed by the user is judged by its
//! confirmation (binding, identity, locatable source); its first source may
//! legitimately be the agent's words or an approval (r29.1 is the model).
use serde_json::{json, Value};

use crate::task_structure::TaskIdentity;

/// Rule set identity carried by every result, with the rules it composes.
pub const RULE: &str = "structure-audit/v1";

/// The fixed risk names (plus `mapping_would_fail:<reason>`).
pub const RISKS: [&str; 8] = [
    "source_material",
    "source_unlocatable",
    "quote_is_answer",
    "text_conditional",
    "boundary_unmapped",
    "mapping_would_fail",
    "numeric_text_mismatch",
    "confirm_unbound",
];

/// One recorded instruction of the task, read cold (every session, folded
/// ones included), with what `prompt-source/v1` says about it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub text: String,
    pub class: String,
    pub complete: bool,
    pub ts: String,
    pub session: String,
    pub line: u64,
}

/// Where the audit reads original records. Errors are reported as an
/// unreadable source, never as "no record".
pub trait Instructions {
    fn records(&self, prompt_sha256: &str) -> Result<Vec<Instruction>, String>;
    fn incomplete(&self) -> Vec<Value> {
        Vec::new()
    }
    fn coverage(&self) -> Value {
        Value::Null
    }
    fn confirmation(&self, source: &Value) -> Result<Vec<Instruction>, String> {
        let sha = source["prompt_sha256"]
            .as_str()
            .ok_or("confirmation_digest_missing")?;
        let scoped = ["session", "line", "text_sha256"]
            .iter()
            .any(|key| source.get(key).is_some());
        if !scoped {
            return self.records(sha);
        } // legacy unique-source fallback only
        let session = source["session"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("confirmation_locator_invalid")?;
        let line = source["line"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or("confirmation_locator_invalid")?;
        let text_sha = source["text_sha256"]
            .as_str()
            .ok_or("confirmation_locator_invalid")?;
        if text_sha != sha {
            return Err("confirmation_locator_invalid".into());
        }
        Ok(self
            .records(sha)?
            .into_iter()
            .filter(|r| {
                r.session == session
                    && r.line == line
                    && crate::checkpoint_format::digest(r.text.as_bytes()) == text_sha
            })
            .collect())
    }
}

/// Shared explicit diagnostic entry: no start rendering or ledger publication.
pub fn read(
    prefix: &std::path::Path,
    workspace: &std::path::Path,
    work: Option<&str>,
    expected: Option<&str>,
) -> Result<Value, String> {
    let context = crate::work_selection::TaskContext::select_readonly(prefix, workspace, work)?;
    let digest = context.anchor_digest();
    if expected.is_some_and(|sha| sha != digest) {
        return Err("checkpoint changed or belongs to another task; refresh memory_start".into());
    }
    let capsule = crate::checkpoint_store::read_verified_digest(prefix, digest)?;
    let reader = crate::session::audit_sources(prefix, &context);
    let task = TaskIdentity {
        work_id: context.work_id.clone(),
        generation: context.generation.clone(),
    };
    let report = audit(capsule.get("structure"), &task, digest, &reader);
    if crate::work_selection::TaskContext::select_readonly(prefix, workspace, work)?.anchor_digest()
        != digest
    {
        return Err("checkpoint changed during audit; refresh memory_start".into());
    }
    Ok(report)
}

/// The complete audit of one task's structure at one capsule.
pub fn audit(
    structure: Option<&Value>,
    task: &TaskIdentity,
    capsule_sha256: &str,
    reader: &dyn Instructions,
) -> Value {
    let empty = json!({"revision": 0, "relations": []});
    let structure = structure.unwrap_or(&empty);
    let relations: Vec<&Value> = structure["relations"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let mut rows = Vec::new();
    let mut unknown = 0usize;
    // A settled requirement is out of force: there is nothing of it to audit.
    for relation in relations
        .iter()
        .filter(|r| r["accepted"] == "accepted" && !crate::task_structure::settled(r))
    {
        let row = audit_relation(structure, relation, task, reader);
        if row["unknown"].is_string() {
            unknown += 1;
        }
        rows.push(row);
    }
    let concerns: Vec<Value> = rows
        .iter()
        .filter(|r| r["unknown"].is_string() || r["risk"].as_array().is_some_and(|v| !v.is_empty()))
        .map(|r| json!({"id": r["id"], "risk": r["risk"], "unknown": r["unknown"]}))
        .collect();
    let incomplete = reader.incomplete();
    let complete = unknown == 0 && incomplete.is_empty();
    let mut report = json!({
        "result": if complete { "pass" } else { "inconclusive" },
        "command": "structure_audit",
        "rule": RULE,
        "rules": {
            "prompt_source": crate::prompt_source::RULE_VERSION,
            "boundary_map": crate::boundary_map::RULE,
            "approval": "numeric-limit/v1",
            "confirm": "cord-confirm/v1",
        },
        "work_id": task.work_id,
        "generation": task.generation,
        "capsule_sha256": capsule_sha256,
        "revision": structure["revision"],
        "scope": {"relations": relations.len(), "accepted": rows.len(), "unknown": unknown},
        "complete": complete,
        "writes": "none",
        "source_coverage": reader.coverage(),
        "incomplete": incomplete.iter().take(8).collect::<Vec<_>>(),
        "incomplete_omitted": incomplete.len().saturating_sub(8),
        "relations": rows,
        "concerns": concerns,
        "advice": "Risks do not revoke. The user may type lift rX.Y; the agent cites it in a save. Missing sources cause structure_source_unlocatable: restore the source first. A new confirmed proposal does not lift the old relation.",
        "meaning": "risk=[] means these rules found nothing; it is not proof of the relation's meaning."
    });
    report["observation_sha256"] = json!(crate::checkpoint_format::digest(
        report.to_string().as_bytes()
    ));
    report
}

fn audit_relation(
    structure: &Value,
    relation: &Value,
    task: &TaskIdentity,
    reader: &dyn Instructions,
) -> Value {
    let id = relation["id"].as_str().unwrap_or("");
    let kind = relation["kind"].as_str().unwrap_or("");
    let interpretation = crate::task_structure::interpretation(relation);
    let mut risk: Vec<String> = Vec::new();
    let mut unknown: Option<String> = None;
    let mut source_now: Option<String> = None;
    let mut confirmed_now: Option<Value> = None;

    if interpretation == "user_confirmed" {
        // Judged by the confirmation; the first source is shown, not judged.
        match relation.get("confirmed").filter(|c| c.is_object()) {
            None => risk.push("confirm_unbound".into()),
            Some(confirmed) => {
                let source = &confirmed["source"];
                let bound = source["work_id"].as_str() == Some(task.work_id.as_str())
                    && source["generation"].as_str() == task.generation.as_deref();
                let identity = crate::task_structure::proposal_identity(structure, task, id);
                if !bound || identity.as_deref() != confirmed["identity"].as_str() {
                    risk.push("confirm_unbound".into());
                }
                match source["prompt_sha256"]
                    .as_str()
                    .map(|_| reader.confirmation(source))
                {
                    None => risk.push("confirm_unbound".into()),
                    Some(Err(_)) => unknown = Some("source_unreadable".into()),
                    Some(Ok(found)) => match found.as_slice() {
                        [] => risk.push("source_unlocatable".into()),
                        [one] => {
                            confirmed_now =
                                Some(json!({"class": one.class, "complete": one.complete}));
                            if one.class != "user" || !one.complete {
                                risk.push("source_material".into());
                            }
                        }
                        _ => unknown = Some("source_ambiguous".into()),
                    },
                }
            }
        }
    } else if relation["source"]["kind"] != "user" {
        source_now = relation["source"]["source_class"]
            .as_str()
            .or(relation["source"]["kind"].as_str())
            .map(str::to_owned);
        risk.push("source_material".into());
    } else {
        let quote = relation["source"]["quote"].as_str().unwrap_or("");
        let text = relation["text"].as_str().unwrap_or("");
        match relation["source"]["prompt_sha256"]
            .as_str()
            .map(|sha| reader.records(sha))
        {
            None => risk.push("source_unlocatable".into()),
            Some(Err(_)) => unknown = Some("source_unreadable".into()),
            Some(Ok(found)) => match found.as_slice() {
                [] => risk.push("source_unlocatable".into()),
                [one] => {
                    source_now = Some(one.class.clone());
                    if one.class != "user" || !one.complete {
                        risk.push("source_material".into());
                    } else {
                        rules_for_user_words(relation, kind, &one.text, quote, text, &mut risk);
                    }
                }
                _ => unknown = Some("source_ambiguous".into()),
            },
        }
    }
    risk.sort();
    risk.dedup();
    json!({
        "id": id, "kind": kind,
        "since_revision": relation["since_revision"],
        "interpretation": interpretation,
        "source": {"kind": relation["source"]["kind"], "quote": relation["source"]["quote"],
            "prompt_sha256": relation["source"]["prompt_sha256"], "class_now": source_now},
        "confirmed": relation.get("confirmed").filter(|c| c.is_object()).map(|c| json!({
            "revision": c["revision"], "method": c["method"],
            "source": {"session": c["source"]["session"], "line": c["source"]["line"],
                "prompt_sha256": c["source"]["prompt_sha256"]},
            "source_now": confirmed_now})),
        "mapping": relation["mapping"]["status"],
        "risk": risk,
        "unknown": unknown,
    })
}

/// The rules of steps 3 and 4 run again over the complete original message
/// (not the quote alone), for a relation registered on the direct path.
fn rules_for_user_words(
    relation: &Value,
    kind: &str,
    message: &str,
    quote: &str,
    text: &str,
    risk: &mut Vec<String>,
) {
    if crate::approval::is_answer_source(message, Some(quote))
        || crate::approval::is_approval(message)
    {
        risk.push("quote_is_answer".into());
    }
    let paths: Vec<String> = relation["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str().map(str::to_owned))
        .collect();
    if kind == "boundary" && !paths.is_empty() {
        if relation["mapping"]["status"] == "verified" {
            return;
        }
        risk.push("boundary_unmapped".into());
        use crate::boundary_map::{map, Verdict};
        match map(message, quote, &paths) {
            Verdict::Verified { .. } => {}
            Verdict::Unverified(reason) => risk.push(format!("mapping_would_fail:{reason}")),
            Verdict::PurePermission => risk.push("mapping_would_fail:pure_permission".into()),
        }
        if crate::boundary_map::prohibition_effect(text) == Err("conditional") {
            risk.push("text_conditional".into());
        }
    } else if kind != "suggestion" {
        use crate::approval::NumericRefusal as R;
        match crate::approval::numeric_exception(message, quote, text) {
            Ok(_) | Err(R::NotNumeric) => {}
            Err(R::TextMismatch) => risk.push("numeric_text_mismatch".into()),
            Err(R::Environment) => risk.push("text_conditional".into()),
            Err(reason) => risk.push(format!(
                "mapping_would_fail:{}",
                format!("{reason:?}").to_lowercase()
            )),
        }
    }
}

/// Whole-row pages measured after transport wrapping. A successful non-final
/// page always advances; an oversized row gives an actionable, bounded error.
pub fn page(
    full: &Value,
    from: usize,
    budget: usize,
    rendered_bytes: impl Fn(&Value) -> usize,
) -> Result<Value, String> {
    let rows = full["relations"]
        .as_array()
        .ok_or("structure_audit_invalid")?;
    if from > rows.len() {
        return Err("invalid details from".into());
    }
    let make = |end: usize| {
        let mut page = full.clone();
        page["relations"] = json!(rows[from..end]);
        page["concerns_total"] = json!(full["concerns"].as_array().map_or(0, Vec::len));
        page["concerns"] = json!(rows[from..end]
            .iter()
            .filter(
                |r| r["unknown"].is_string() || r["risk"].as_array().is_some_and(|v| !v.is_empty())
            )
            .map(|r| json!({"id":r["id"],"risk":r["risk"],"unknown":r["unknown"]}))
            .collect::<Vec<_>>());
        page["delivered"] = json!({"from":from,"count":end-from,"total":rows.len(),"next_from":if end < rows.len() {json!(end)} else {Value::Null}});
        page
    };
    let minimum = (from + 1).min(rows.len());
    let mut page = make(minimum);
    let needed = rendered_bytes(&page);
    if needed > budget {
        let error = json!({"result": if needed > 16384 {"audit_row_exceeds_max_bytes"} else {"budget_too_small"},
            "command": "structure_audit",
            "needed_bytes":needed,"maximum_bytes":16384,"from":from,
            "capsule_sha256":full["capsule_sha256"],"observation_sha256":full["observation_sha256"],
            "next":if needed > 16384 {"Use memory audit-structure in the CLI; this whole row exceeds the MCP maximum."} else {"Retry the same from and observation_sha256 with max_bytes=needed_bytes."}});
        return if rendered_bytes(&error) <= budget {
            Ok(error)
        } else {
            Err(format!(
                "audit metadata exceeds budget; needed_bytes={needed}; use memory audit-structure"
            ))
        };
    }
    for end in minimum + 1..=rows.len() {
        let candidate = make(end);
        if rendered_bytes(&candidate) > budget {
            break;
        }
        page = candidate;
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Records(Vec<(String, Instruction)>);
    impl Instructions for Records {
        fn records(&self, sha: &str) -> Result<Vec<Instruction>, String> {
            if sha == "sha256:broken" {
                return Err("read failed".into());
            }
            Ok(self
                .0
                .iter()
                .filter(|(s, _)| s == sha)
                .map(|(_, i)| i.clone())
                .collect())
        }
    }
    fn rec(sha: &str, text: &str, class: &str, complete: bool) -> (String, Instruction) {
        (
            sha.into(),
            Instruction {
                text: text.into(),
                class: class.into(),
                complete,
                ts: "2026-11-01T00:00:00Z".into(),
                session: "s".into(),
                line: 1,
            },
        )
    }
    fn task() -> TaskIdentity {
        TaskIdentity {
            work_id: "work-a".into(),
            generation: Some("g1".into()),
        }
    }
    fn old(id: &str, kind: &str, text: &str, source: Value, paths: Value) -> Value {
        // The shape before step 4: no mapping, approval, confirmed or interpretation.
        json!({"id": id, "kind": kind, "text": text, "source": source, "target": null,
            "scope": null, "paths": paths, "accepted": "accepted", "applicable": true,
            "inapplicable_reason": null, "stale_reasons": [], "since_revision": 1,
            "depends_on": [], "next_edge": 0})
    }
    fn user(quote: &str, sha: &str) -> Value {
        json!({"kind": "user", "quote": quote, "prompt_sha256": sha})
    }
    fn risks(report: &Value, id: &str) -> Vec<String> {
        report["relations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap()["risk"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn old_direct_path_risks_are_named_and_normal_relations_stay_clean() {
        let structure = json!({"revision": 9, "relations": [
            old("r1.1", "requirement", "Public API stays stable", user("Keep the public API stable.", "sha256:ok"), Value::Null),
            old("r1.2", "requirement", "Tests stay green", json!({"kind":"material","quote":"keep tests green","prompt_sha256":"sha256:pasted","source_class":"unknown"}), Value::Null),
            old("r1.3", "requirement", "Ship on Friday", user("好的", "sha256:answer"), Value::Null),
            old("r1.4", "boundary", "Do not modify docs/", user("Do not modify docs/.", "sha256:docs"), json!(["docs/"])),
            old("r1.5", "boundary", "Do not modify docs/ unless asked", user("Do not modify docs/ unless asked.", "sha256:cond"), json!(["docs/"])),
            old("r1.6", "requirement", "cap budget at 7 CNY", user("cap budget at 6 CNY", "sha256:six"), Value::Null),
            old("r1.7", "requirement", "Gone", user("something", "sha256:missing"), Value::Null),
            old("r1.8", "requirement", "Pasted", user("keep it", "sha256:wrapped"), Value::Null),
            old("r1.9", "requirement", "Twice", user("twice", "sha256:twice"), Value::Null),
            old("r1.10", "requirement", "Broken", user("broken", "sha256:broken"), Value::Null),
            {"id": "r2.1", "kind": "requirement", "text": "x", "source": user("y", "sha256:ok"),
             "accepted": "proposed", "since_revision": 2},
            {"id": "r3.1", "kind": "requirement", "text": "x", "source": user("y", "sha256:ok"),
             "accepted": "revoked", "since_revision": 3},
        ]});
        let reader = Records(vec![
            rec("sha256:ok", "Keep the public API stable.", "user", true),
            rec(
                "sha256:pasted",
                "<pasted_content>keep tests green</pasted_content>",
                "unknown",
                true,
            ),
            rec("sha256:answer", "好的", "user", true),
            rec("sha256:docs", "Do not modify docs/.", "user", true),
            rec(
                "sha256:cond",
                "Do not modify docs/ unless asked.",
                "user",
                true,
            ),
            rec("sha256:six", "cap budget at 6 CNY.", "user", true),
            rec(
                "sha256:wrapped",
                "<system-reminder>x</system-reminder> keep it",
                "unknown",
                true,
            ),
            rec("sha256:twice", "twice", "user", true),
            rec("sha256:twice", "twice", "user", true),
        ]);
        let report = audit(Some(&structure), &task(), "sha256:cap", &reader);
        assert_eq!(report["result"], "inconclusive");
        assert_eq!(report["complete"], false);
        assert_eq!(
            report["scope"],
            json!({"relations": 12, "accepted": 10, "unknown": 2})
        );
        assert_eq!(report["writes"], "none");
        assert!(risks(&report, "r1.1").is_empty());
        assert_eq!(risks(&report, "r1.2"), ["source_material"]);
        assert_eq!(risks(&report, "r1.3"), ["quote_is_answer"]);
        // Unmapped but mappable: only the missing mapping is a risk.
        assert_eq!(risks(&report, "r1.4"), ["boundary_unmapped"]);
        let conditional = risks(&report, "r1.5");
        assert!(
            conditional.contains(&"boundary_unmapped".to_owned()),
            "{conditional:?}"
        );
        assert!(
            conditional.contains(&"text_conditional".to_owned()),
            "{conditional:?}"
        );
        assert!(
            conditional
                .iter()
                .any(|r| r.starts_with("mapping_would_fail:")),
            "{conditional:?}"
        );
        assert_eq!(risks(&report, "r1.6"), ["numeric_text_mismatch"]);
        assert_eq!(risks(&report, "r1.7"), ["source_unlocatable"]);
        assert_eq!(risks(&report, "r1.8"), ["source_material"]);
        let rows = report["relations"].as_array().unwrap();
        let by = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap();
        assert_eq!(by("r1.9")["unknown"], "source_ambiguous");
        assert_eq!(by("r1.10")["unknown"], "source_unreadable");
        assert_eq!(by("r1.8")["source"]["class_now"], "unknown");
        // Proposed and revoked relations are not in force: not audited.
        assert!(rows.iter().all(|r| r["id"] != "r2.1" && r["id"] != "r3.1"));
        let concerns: Vec<&str> = report["concerns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            concerns,
            ["r1.2", "r1.3", "r1.4", "r1.5", "r1.6", "r1.7", "r1.8", "r1.9", "r1.10"]
        );
        assert_eq!(
            report["concerns"][0],
            json!({"id": "r1.2", "risk": ["source_material"], "unknown": null})
        );
        assert!(report["advice"]
            .as_str()
            .unwrap()
            .contains("structure_source_unlocatable"));
    }

    #[test]
    fn a_verified_mapping_and_a_user_confirmation_are_not_risks() {
        let mut mapped = old(
            "r1.1",
            "boundary",
            "Do not modify docs/",
            user("Do not modify docs/.", "sha256:docs"),
            json!(["docs/"]),
        );
        mapped["mapping"] = json!({"status": "verified", "rule": crate::boundary_map::RULE});
        mapped["interpretation"] = json!("user");
        // r29.1 shape: the agent proposed, Cord displayed, the user said 同意.
        let mut confirmed = json!({"id": "r2.1", "kind": "requirement", "text": "Add 0.4 day",
            "source": {"kind": "agent", "quote": null, "prompt_sha256": null},
            "target": null, "scope": null, "paths": null, "accepted": "accepted",
            "interpretation": "user_confirmed", "since_revision": 2, "depends_on": [],
            "stale_reasons": [], "applicable": true});
        let t = task();
        let structure_for_identity = json!({"relations": [confirmed.clone()]});
        let identity =
            crate::task_structure::proposal_identity(&structure_for_identity, &t, "r2.1").unwrap();
        confirmed["confirmed"] = json!({"revision": 3, "method": "approval", "identity": identity,
            "source": {"kind": "user", "quote": "同意", "prompt_sha256": crate::checkpoint_format::digest("同意".as_bytes()),
                "work_id": "work-a", "generation": "g1", "session": "s", "line": 1, "text_sha256": crate::checkpoint_format::digest("同意".as_bytes())}});
        let mut unbound = confirmed.clone();
        unbound["id"] = json!("r2.2");
        unbound["confirmed"]["source"]["generation"] = json!("g0");
        let structure = json!({"revision": 3, "relations": [mapped, confirmed, unbound]});
        let reader = Records(vec![
            rec(
                &crate::checkpoint_format::digest("同意".as_bytes()),
                "同意",
                "user",
                true,
            ),
            rec("sha256:docs", "Do not modify docs/.", "user", true),
        ]);
        let report = audit(Some(&structure), &t, "sha256:cap", &reader);
        assert_eq!(report["result"], "pass");
        assert!(risks(&report, "r1.1").is_empty());
        assert!(risks(&report, "r2.1").is_empty());
        assert_eq!(
            report["relations"][1]["confirmed"]["source_now"]["class"],
            "user"
        );
        assert_eq!(report["relations"][1]["source"]["kind"], "agent");
        // Identity is over the relation's own fields; r2.2 differs by id, so
        // its stored identity (r2.1's) does not match, and its generation is wrong.
        assert_eq!(risks(&report, "r2.2"), ["confirm_unbound"]);
    }

    #[test]
    fn pages_hold_whole_rows_and_name_the_rest() {
        let relations: Vec<Value> = (1..=6)
            .map(|i| {
                old(
                    &format!("r1.{i}"),
                    "requirement",
                    "t",
                    user("q", "sha256:ok"),
                    Value::Null,
                )
            })
            .collect();
        let structure = json!({"revision": 1, "relations": relations});
        let reader = Records(vec![rec("sha256:ok", "q", "user", true)]);
        let full = audit(Some(&structure), &task(), "sha256:cap", &reader);
        let budget = page(&full, 0, 16384, |v| v.to_string().len())
            .unwrap()
            .to_string()
            .len()
            - 1;
        let first = page(&full, 0, budget, |v| v.to_string().len()).unwrap();
        let n = first["delivered"]["count"].as_u64().unwrap() as usize;
        assert!((1..6).contains(&n), "{first}");
        assert_eq!(first["delivered"]["next_from"], json!(n));
        assert!(first.to_string().len() <= budget);
        let last = page(&full, 5, 16384, |v| v.to_string().len()).unwrap();
        assert_eq!(
            last["delivered"],
            json!({"from": 5, "count": 1, "total": 6, "next_from": null})
        );
        assert_eq!(last["capsule_sha256"], full["capsule_sha256"]);
        assert!(page(&full, 7, 4096, |v| v.to_string().len()).is_err());
        assert!(page(&full, 0, 10, |v| v.to_string().len()).is_err());
    }
    #[test]
    fn confirmation_requires_its_whole_scoped_locator() {
        let sha = crate::checkpoint_format::digest("同意".as_bytes());
        let first = rec(&sha, "同意", "user", true);
        let mut other = first.clone();
        other.1.line = 9;
        let reader = Records(vec![first, other]);
        let source = json!({"prompt_sha256":sha,"text_sha256":sha,"session":"s","line":1});
        assert_eq!(reader.confirmation(&source).unwrap().len(), 1);
        let mut absent = source.clone();
        absent["line"] = json!(2);
        assert!(reader.confirmation(&absent).unwrap().is_empty());
        let mut partial = source.clone();
        partial.as_object_mut().unwrap().remove("text_sha256");
        assert!(reader.confirmation(&partial).is_err());
        assert_eq!(
            reader
                .confirmation(&json!({"prompt_sha256":sha}))
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn wrapped_pages_retry_without_zero_progress_or_overspending() {
        let full = audit(
            Some(&json!({"revision":1,"relations":[
                old("r1.1", "requirement", "t", user(&"界".repeat(500), "sha256:ok"), Value::Null)
            ]})),
            &task(),
            "sha256:cap",
            &Records(vec![rec("sha256:ok", "q", "user", true)]),
        );
        let size = |v: &Value| {
            crate::task_report::history_page::mcp_result(v)
                .to_string()
                .len()
        };
        let small = page(&full, 0, 2048, size).unwrap();
        assert_eq!(small["result"], "budget_too_small");
        assert_eq!(small["command"], "structure_audit");
        assert!(small.get("delivered").is_none());
        let needed = small["needed_bytes"].as_u64().unwrap() as usize;
        let retry = page(&full, 0, needed, size).unwrap();
        assert_eq!(retry["delivered"]["count"], 1);
        assert_eq!(size(&retry), needed);
        assert!(size(&small) <= 2048);
        let mut huge = full.clone();
        huge["relations"][0]["source"]["quote"] = json!("界".repeat(10000));
        let rejected = page(&huge, 0, 16384, size).unwrap();
        assert_eq!(rejected["result"], "audit_row_exceeds_max_bytes");
        assert!(size(&rejected) <= 16384);
    }
}
