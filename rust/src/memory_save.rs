//! Native auto/merge using the existing capsule selection and store.
//! Not a new ledger or an authority over knowledge/obligations.
use crate::{
    autosave, checkpoint_format, checkpoint_prepare, checkpoint_store, git_basis, hook_runtime,
    memory_merge, rules, session, work_selection::Selection,
};
use serde_json::{Map, Value};
use std::path::Path;

struct Base {
    fields: Value,
    binding: checkpoint_prepare::CompositionBinding,
    workspace: String,
    /// The observation the base was composed from; publication starts from it.
    observed: Value,
}

fn base(
    prefix: &Path,
    workspace: &Path,
    explicit_phase: bool,
    work: Selection<'_>,
) -> Result<Base, String> {
    checkpoint_prepare::admission(prefix)?;
    let observed = git_basis::inspect(workspace, None)?;
    base_observed(prefix, explicit_phase, &observed, work)
}

fn base_observed(
    prefix: &Path,
    explicit_phase: bool,
    observed: &Value,
    work: Selection<'_>,
) -> Result<Base, String> {
    let identity = &observed["identity"];
    let workspace_text = identity["workspace"]
        .as_str()
        .ok_or("workspace_identity_invalid")?;
    let selected =
        checkpoint_store::read_selected_snapshot_allow_retired_for_work(prefix, identity, work)?;
    let binding =
        checkpoint_prepare::composition_binding(prefix, selected.as_ref(), explicit_phase)?;
    let mut fields = Map::new();
    if let Some(snapshot) = &selected {
        let parent = &snapshot["capsule"];
        // A new line after completed work keeps the selected CAS token, but not
        // its completed objective and obligations. Explicit reopen may inherit.
        if !binding.new_work {
            // Combined plan G: a branch switch, rebase or reset keeps the
            // task; conclusions keep their own basis (inherited_field_basis).
            if let Some(reason) = checkpoint_store::continuation_lost(prefix, parent, identity)? {
                return Err(format!("inheritance_basis_lost:{reason}"));
            }
            let normalized = parent["fields"]
                .as_object()
                .ok_or("capsule_fields_invalid")?;
            for key in [
                "objective",
                "constraints",
                "stage",
                "unresolved",
                "evidenceRefs",
                "next",
            ] {
                let value = normalized.get(key).ok_or("capsule_fields_invalid")?;
                fields.insert(
                    key.into(),
                    if value["state"] == "known" {
                        value["value"].clone()
                    } else {
                        value.clone()
                    },
                );
            }
        }
    }
    Ok(Base {
        fields: Value::Object(fields),
        binding,
        workspace: workspace_text.into(),
        observed: observed.clone(),
    })
}

fn publish(
    prefix: &Path,
    workspace: &Path,
    base: &Base,
    fields: &Value,
    now: &str,
    origin: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    let raw = checkpoint_format::python_json(fields, false, false)?;
    checkpoint_prepare::save_bound_for_work(
        prefix,
        workspace,
        &raw,
        now,
        &base.binding,
        Some(&base.observed),
        origin,
        work,
    )
}

pub fn auto(
    prefix: &Path,
    workspace: &Path,
    sid: Option<&str>,
    note: Option<&str>,
    now: &str,
    origin: &str,
) -> Result<Value, String> {
    auto_for_work(
        prefix,
        workspace,
        sid,
        note,
        now,
        origin,
        Selection::Default,
    )
}

pub fn auto_for_work(
    prefix: &Path,
    workspace: &Path,
    sid: Option<&str>,
    note: Option<&str>,
    now: &str,
    origin: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    auto_fold_for_work(
        prefix,
        workspace,
        sid,
        note,
        now,
        origin,
        work,
        session::Fold::Always,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn auto_fold_for_work(
    prefix: &Path,
    workspace: &Path,
    sid: Option<&str>,
    note: Option<&str>,
    now: &str,
    origin: &str,
    work: Selection<'_>,
    fold: session::Fold,
) -> Result<Value, String> {
    let _timing = crate::timing::span("save.auto");
    checkpoint_prepare::admission(prefix)?;
    let observed = git_basis::inspect(workspace, None)?;
    let workspace_text = observed["identity"]["workspace"]
        .as_str()
        .ok_or("workspace_identity_invalid")?;
    session::ensure_file_store(prefix)?;
    let latest = if sid.is_none() {
        session::latest_open_for_work(prefix, workspace_text, work)?
    } else {
        Value::Null
    };
    let chosen = sid.or(latest.as_str());
    // New-format sessions fold only the unprocessed suffix. The bounded view
    // goes to the same composer and existing CAS publisher; it is not a second
    // checkpoint owner or a claim of an atomic source-to-publication transaction.
    let base = base_observed(prefix, false, &observed, work)?;
    let (rules, digest) = rules::load_rules_for(prefix, Path::new(&base.workspace), None)?;
    if let Some(id) = chosen {
        if id.is_empty() || crate::hook_state::safe_id(id)? != id {
            return Err("session_id_not_canonical".into());
        }
        return session::with_file_projection_for_work(
            prefix,
            id,
            &base.workspace,
            &rules,
            &digest,
            |facts, count| {
                let fields = autosave::compose_projection(&base.fields, facts, count, note)?;
                publish(prefix, workspace, &base, &fields, now, origin, work)
            },
            work,
            fold,
        );
    }
    let fields = autosave::compose(&base.fields, &Value::Null, note)?;
    publish(prefix, workspace, &base, &fields, now, origin, work)
}

pub fn merge(prefix: &Path, workspace: &Path, partial: &[u8], now: &str) -> Result<Value, String> {
    merge_with_origin(prefix, workspace, partial, now, "memory_save_merge")
}

pub fn merge_with_origin(
    prefix: &Path,
    workspace: &Path,
    partial: &[u8],
    now: &str,
    origin: &str,
) -> Result<Value, String> {
    merge_with_origin_for_work(prefix, workspace, partial, now, origin, Selection::Default)
}

pub fn merge_with_origin_for_work(
    prefix: &Path,
    workspace: &Path,
    partial: &[u8],
    now: &str,
    origin: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    let _timing = crate::timing::span("save.merge");
    // Parse once before selecting so malformed input cannot influence selection.
    if partial.len() > 8192 {
        return Err("summary_too_large".into());
    }
    let input = checkpoint_format::parse_exact(partial).map_err(|reason| {
        if reason == "duplicate_json_key" {
            reason
        } else {
            "fields_json_invalid".into()
        }
    })?;
    checkpoint_prepare::admission(prefix)?;
    // P-R: an obligation may name the instruction it comes from. The source is
    // declared by the agent and only checked here to exist (a recorded prompt
    // of a session of this workspace); the obligation text itself stays a
    // bounded string, so every consumer of `unresolved` is unchanged.
    let has_phase = input.get("phase").is_some_and(|p| !p.is_null());
    let input = input
        .as_object()
        .cloned()
        .ok_or_else(|| "fields_json_invalid".to_string())?;
    let mut input = input;
    let project_ref = input.remove("project_ref");
    if let Some(reference) = &project_ref {
        crate::checkpoint_store::project::validate_ref(reference)?;
    }
    let structure_delta = input.remove("structure_delta").filter(|d| !d.is_null());
    let (input, interpretations, rejected_readings) = interpretations::split(input)?;
    let (input, backings, rejected_backings) =
        requirement_backing::split(prefix, workspace, input)?;
    // R1: when every claim was malformed and nothing else was asked, the save
    // is refused as before (nothing to publish); otherwise the rest is saved
    // and the left-out items are named in the result.
    if (!rejected_readings.is_empty() || !rejected_backings.is_empty())
        && interpretations.is_empty()
        && backings.is_empty()
        && input.keys().all(|k| k == "workspace")
    {
        let first = rejected_readings
            .first()
            .or(rejected_backings.first())
            .map(|(_, r)| r.clone())
            .unwrap_or_default();
        return Err(first);
    }
    let (partial, sources) = obligation_sources::split(prefix, workspace, input, partial)?;
    let coverage_timing = crate::timing::span("save.coverage");
    let coverage = session::capture_declared_for_work(prefix, workspace, work)?;
    drop(coverage_timing);
    let base_timing = crate::timing::span("save.base");
    let base = base(prefix, workspace, has_phase, work)?;
    drop(base_timing);
    // W3 N1c: a completion may name a snapshot ref from memory_start details.
    // It resolves against the exact parent this save composes from (the
    // publisher's parent check keeps the whole save atomic); any other
    // capsule asks for a refresh and nothing is written.
    let partial = {
        let request =
            checkpoint_format::parse_exact(&partial).map_err(|_| "fields_json_invalid")?;
        let open = base.fields["unresolved"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        match crate::checkpoint_items::resolve_done_refs(
            &request,
            base.binding.digest.as_deref(),
            &serde_json::json!(work.id()),
            &open,
        )? {
            Some(resolved) => serde_json::to_vec(&resolved).map_err(|e| e.to_string())?,
            None => partial,
        }
    };
    let (fields, trimmed) = memory_merge::compose_trimming(&base.fields, &partial)?;
    let sources = obligation_sources::bind(&fields, sources)?;
    // Flow relief: a claim (backing or reading) whose text names no single
    // requirement no longer refuses the whole save. It is kept beside the save
    // as unbound — never counted as coverage — and the result says how to bind
    // it. Identity (work_id), unknown checks/runs and malformed input still
    // refuse before anything is written; the count of unbound claims is bounded.
    let (backings, mut unbound_backings) = requirement_backing::bind(&fields, backings);
    let (interpretations, mut unbound_readings) = interpretations::bind(&fields, interpretations);
    // R1: an unbound claim keeps its own text and stays unbound. The latest
    // recorded instruction is kept beside it as context only — the nearest in
    // time, not a confirmed source: nothing is bound by adjacency.
    let nearest = if unbound_backings.is_empty() && unbound_readings.is_empty() {
        None
    } else {
        crate::task_report::latest_instruction(prefix, workspace, work).map(|ins| {
            let first_line: String = ins["text"]
                .as_str()
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect();
            serde_json::json!({"session": ins["session"], "sha256": ins["sha256"], "ts": ins["ts"],
                               "first_line": first_line, "relation": "nearest_in_time_unconfirmed"})
        })
    };
    if unbound_backings.len() + unbound_readings.len() > unbound_claims::UNBOUND_MAX {
        return Err("requirement_claims_unbound_too_many".into());
    }
    let mut fields = fields;
    if let Some(reference) = project_ref {
        fields["project_ref"] = reference;
    }
    let structure_revision = structure_delta
        .as_ref()
        .and_then(|d| d["read_revision"].as_u64())
        .map(|r| r + 1);
    if let Some(delta) = structure_delta {
        fields["structure_delta"] = delta;
    }
    let publish_timing = crate::timing::span("save.compose_publish");
    let mut result = publish(prefix, workspace, &base, &fields, now, origin, work)?;
    drop(publish_timing);
    // Step 4c: typed relation references resolve against the structure this
    // save published (so a relation registered in the same save can be named).
    let published = relation_refs::published_capsule(&result);
    let (backings, interpretations) = {
        let structure = &published["structure"];
        let (mut b, ub) = relation_refs::resolve(
            structure,
            work,
            backings,
            |b| &mut b.relation,
            |b| &mut b.text,
            |b, r| b.relation_ref = Some(r),
            "backed_by_relation_not_found",
            "backed_by_ambiguous",
        );
        let (mut i, ui) = relation_refs::resolve(
            structure,
            work,
            interpretations,
            |i| &mut i.relation,
            |i| &mut i.text,
            |i, r| i.relation_ref = Some(r),
            "interpretation_relation_not_found",
            "interpretation_ambiguous",
        );
        // A text claim that named no constraint and no open obligation may
        // name a relation of the published structure. This adds no refusal
        // after publication: a claim it does not bind stays an unbound claim,
        // and a structure that cannot be read binds nothing. The count that
        // refuses before publication was taken above and is not taken again.
        let (found, still) = relation_refs::fallback(
            structure,
            work,
            std::mem::take(&mut unbound_backings),
            |b| &mut b.text,
            |b, r| b.relation_ref = Some(r),
            "backed_by_item_not_found",
            "backed_by_ambiguous",
        );
        b.extend(found);
        unbound_backings = still;
        let (found, still) = relation_refs::fallback(
            structure,
            work,
            std::mem::take(&mut unbound_readings),
            |i| &mut i.text,
            |i, r| i.relation_ref = Some(r),
            "interpretation_item_not_found",
            "interpretation_ambiguous",
        );
        i.extend(found);
        // Resolution partitions the request by addressing form. Restore its
        // order before recording: the last declaration for a relation wins,
        // independently of whether it was named by text, digest or id.
        b.sort_by_key(|claim| claim.input_index);
        i.sort_by_key(|claim| claim.input_index);
        unbound_readings = still;
        unbound_backings.extend(ub);
        unbound_readings.extend(ui);
        (b, i)
    };
    if let Some(revision) = structure_revision {
        result["structure_revision"] = Value::from(revision);
    }
    if let Some(notice) = capacity_notice(&published) {
        result["capacity"] = notice;
    }
    if let Some(notice) = structure_revision.and_then(|r| undeclared_notice(&published, r)) {
        result["dependencies_undeclared"] = notice;
    }
    let acknowledge_timing = crate::timing::span("save.acknowledge");
    session::acknowledge_declared(prefix, coverage, &mut result);
    drop(acknowledge_timing);
    if trimmed > 0 {
        result["evidence_trimmed"] = Value::from(trimmed);
    }
    if !sources.is_empty() {
        obligation_sources::record(prefix, &result, work, &sources, now)?;
        result["obligation_sources_recorded"] = Value::from(sources.len());
    }
    if !backings.is_empty() {
        requirement_backing::record(prefix, &result, work, &backings, now)?;
        result["requirement_backings_recorded"] = Value::from(backings.len());
    }
    if !interpretations.is_empty() {
        interpretations::record(prefix, &result, work, &interpretations, now)?;
        result["requirement_interpretations_recorded"] = Value::from(interpretations.len());
    }
    if !rejected_readings.is_empty() || !rejected_backings.is_empty() {
        let mut items: Vec<Value> = rejected_readings
            .iter()
            .map(|(i, r)| serde_json::json!({"claim": "interpretation", "index": i, "reason": r}))
            .collect();
        items.extend(
            rejected_backings
                .iter()
                .map(|(i, r)| serde_json::json!({"claim": "backing", "index": i, "reason": r})),
        );
        result["claims_rejected"] = serde_json::json!({
            "items": items,
            "note": "these claims were malformed or too long and were left out; the rest of the save was published",
        });
    }
    if !unbound_backings.is_empty() || !unbound_readings.is_empty() {
        let summary = unbound_claims::record(
            prefix,
            &result,
            work,
            &unbound_backings,
            &unbound_readings,
            nearest.as_ref(),
            now,
        )?;
        let n = summary.len();
        result["requirement_claims_unbound"] = Value::Array(summary);
        result["next_claims"] = Value::from(format!(
            "{n} claim(s) saved but not bound to a requirement, so not counted as coverage. To count one, save it again naming the requirement as requirement_candidates lists it: relation = its id for a task-structure relation, text = its ref or its complete text for a constraint or open obligation."
        ));
    }
    Ok(result)
}

/// Flow relief: claims whose text names no single requirement. Kept as a
/// ledger row (`kind: requirement_claim_unbound`) beside the save so the
/// agent's work is not lost and the report can count them; nothing reads them
/// as backing, and they never become obligations or pending items.
pub(crate) mod unbound_claims {
    use super::interpretations::Interpretation;
    use super::requirement_backing::Backing;
    use crate::{checkpoint_ledger, work_selection::Selection};
    use serde_json::{json, Value};
    use std::path::Path;

    pub(crate) const UNBOUND_MAX: usize = 10;
    /// Characters of the given text kept in the row (the text did not match a
    /// requirement, so it is the agent's wording, not a requirement's).
    const TEXT_MAX: usize = 400;

    /// `r<revision>.<n>`, alone or after `relation:`.
    fn relation_id_shape(text: &str) -> Option<&str> {
        let id = text.trim();
        let id = id.strip_prefix("relation:").map_or(id, str::trim);
        let (revision, n) = id.strip_prefix('r')?.split_once('.')?;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        (digits(revision) && digits(n)).then_some(id)
    }

    fn short(reason: &str) -> &'static str {
        if reason.ends_with("_ambiguous") {
            "ambiguous"
        } else if reason.ends_with("_relation_not_found") {
            // A typed reference to a relation this structure does not hold.
            "relation_not_found"
        } else {
            "not_found"
        }
    }

    pub(crate) fn record(
        prefix: &Path,
        result: &Value,
        work: Selection<'_>,
        backings: &[(Backing, String)],
        readings: &[(Interpretation, String)],
        nearest: Option<&Value>,
        now: &str,
    ) -> Result<Vec<Value>, String> {
        let mut claims = Vec::new();
        for (b, reason) in backings {
            claims.push(json!({
                "claim": "backing", "reason": short(reason),
                "text": b.text.chars().take(TEXT_MAX).collect::<String>(),
                "check": b.check, "run": b.run, "criterion": b.criterion,
                "paths": b.unchanged.as_ref().map(|u| json!({"unchanged": u})),
            }));
        }
        for (i, reason) in readings {
            claims.push(json!({
                "claim": "interpretation", "reason": short(reason),
                "text": i.text.chars().take(TEXT_MAX).collect::<String>(),
                "reading": i.reading,
                "unspecified": super::interpretations::unspecified_json(&i.unspecified),
            }));
        }
        let row = json!({
            "kind": "requirement_claim_unbound",
            "ts": now,
            "capsule_sha256": result["capsule_sha256"],
            "work_id": work.id(),
            "claims": claims,
            "nearest_instruction": nearest,
        });
        checkpoint_ledger::append(prefix, &row)?;
        Ok(claims
            .iter()
            .map(|c| {
                let given = c["text"].as_str().unwrap_or("");
                let mut summary = json!({"claim": c["claim"], "reason": c["reason"],
                       "text": given.chars().take(60).collect::<String>()});
                // Text is never read as a relation id: a requirement may say
                // exactly that. When it found nothing, the row says how a
                // relation is named.
                if c["reason"] == "not_found" {
                    if let Some(id) = relation_id_shape(given) {
                        summary["use"] = json!({"relation": id});
                    }
                }
                if let Some(n) = nearest {
                    summary["nearest_instruction"] =
                        json!({"first_line": n["first_line"], "relation": n["relation"]});
                }
                summary
            })
            .collect())
    }
}

/// Step 4c: claims may name a task-structure relation by a typed reference
/// (`relation: "r1.2"`) instead of restating its text. The reference binds the
/// relation's text, plus `{work_id, id, revision}` of the structure the save
/// published; a relation that is not there (or revoked) leaves the claim
/// unbound with the reason. Two tasks' "r1.2" never bind to each other: the
/// structure read is this save's own.
/// SR-6b-1: said in the receipt before a limit is reached, because at the
/// limit the whole save is refused and its stage note and next step go with
/// it. Counted on the capsule this save published. Nothing is said while
/// every count is under seven eighths of its limit.
pub(crate) fn capacity_notice(capsule: &Value) -> Option<Value> {
    use crate::task_structure::{capacity, PROPOSALS_MAX, RELATIONS_MAX};
    let (current, proposals) = capacity(&capsule["structure"]);
    let open = &capsule["fields"]["unresolved"];
    let unresolved = if open["state"] == "known" {
        open["value"].as_array().map_or(0, Vec::len)
    } else {
        0
    };
    let near = |count: usize, limit: usize| {
        (count >= limit - limit / 8).then(|| {
            serde_json::json!({"current": count, "limit": limit,
                "left": limit.saturating_sub(count)})
        })
    };
    let mut notice = Map::new();
    let mut said = Vec::new();
    if let Some(n) = near(current, RELATIONS_MAX) {
        notice.insert("relations".into(), n);
        said.push("At the limit of current relations a change set that adds one is refused whole and nothing in that save is written. A relation leaves the current set when the user revokes it in their own words or the agent retracts its own proposal; one may be retracted and one added in the same set.");
    }
    if let Some(n) = near(proposals, PROPOSALS_MAX) {
        notice.insert("proposals".into(), n);
        said.push("At the limit of unconfirmed proposals a registration that stays a proposal is refused the same way. The agent's own finished or mistaken proposals can be retracted; a registration that takes effect from the user's words, and a path boundary proposed from them, are not counted here.");
    }
    if let Some(n) = near(unresolved, crate::memory_merge::LIST_LIMIT) {
        notice.insert("unresolved".into(), n);
        said.push("At the limit of open obligations a save that adds one is refused whole. Close finished ones with unresolved_done and evidence.");
    }
    (!notice.is_empty()).then(|| {
        notice.insert("at_the_limit".into(), Value::from(said.join(" ")));
        Value::Object(notice)
    })
}

/// SR-1: said in the receipt of the save that registered a requirement
/// without `depends_on`, with the change set that declares it. A hint, never
/// a refusal: the save is published either way. The change set is a
/// form to fill in per relation, not an answer: an empty `add` says "none",
/// and only the agent can know whether that is true of each one. Absent when every relation
/// registered by this save declared its dependencies (`[]` is a declaration)
/// or holds on no resource (a boundary, a suggestion).
pub(crate) fn undeclared_notice(capsule: &Value, revision: u64) -> Option<Value> {
    let relations = crate::task_structure::registered_undeclared(&capsule["structure"], revision);
    if relations.is_empty() {
        return None;
    }
    let changes: Vec<Value> = relations
        .iter()
        .map(|id| serde_json::json!({"op": "depends_on_revise", "target": id, "add": []}))
        .collect();
    Some(serde_json::json!({
        "relations": relations,
        "declare": {"structure_delta": {"read_revision": revision, "changes": changes}},
        "meaning": "Registered without depends_on: what each of these holds on is unknown, not none. Decide each relation on its own. Keep its empty add only if you checked that it holds on no file, dataset or schema. If it holds on some, put them in its add. If you are not sure, remove it from `declare`: it stays unknown, which is the truth. Save `declare` whole only when every relation in it was checked to hold on nothing. A path that does not exist can still be declared; a missing file is not a reason for an empty add. Declaring does not confirm a proposal.",
    }))
}

pub(crate) mod relation_refs {
    use crate::work_selection::Selection;
    use serde_json::{json, Map, Value};

    pub(crate) fn text_or_relation(
        object: &Map<String, Value>,
        field: &str,
    ) -> Result<(String, Option<String>), String> {
        let text = object
            .get("text")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty());
        let relation = object
            .get("relation")
            .and_then(Value::as_str)
            .map(str::trim)
            // An id, or the stable reference of the relation's text. Nothing
            // longer is taken as a relation.
            .filter(|r| !r.is_empty() && (r.len() <= 32 || digest_ref(r).is_some()));
        match (text, relation, object.get("relation")) {
            (Some(t), None, None) => Ok((t.to_owned(), None)),
            (None, Some(r), _) => Ok((String::new(), Some(r.to_owned()))),
            _ => Err(format!("field_invalid:{field}")),
        }
    }

    /// The capsule this save published, read once for everything that is
    /// said about it in the receipt.
    pub(crate) fn published_capsule(result: &Value) -> Value {
        result["capsule_path"]
            .as_str()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .unwrap_or(Value::Null)
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn resolve<T>(
        structure: &Value,
        work: Selection<'_>,
        items: Vec<T>,
        relation: impl Fn(&mut T) -> &mut Option<String>,
        text: impl Fn(&mut T) -> &mut String,
        set_ref: impl Fn(&mut T, Value),
        not_found: &str,
        ambiguous: &str,
    ) -> (Vec<T>, Vec<(T, String)>) {
        let (mut bound, mut unbound) = (Vec::new(), Vec::new());
        for mut item in items {
            let Some(id) = relation(&mut item).clone() else {
                bound.push(item);
                continue;
            };
            // The relation field names a relation only: by its id, or by the
            // reference of its text. It never falls back to a constraint.
            let hits = match digest_ref(&id) {
                Some(hex) => live(structure, |r| {
                    digest_of(r).is_some_and(|d| d.starts_with(&hex))
                }),
                None => live(structure, |r| r["id"] == id.as_str()),
            };
            match hits.as_slice() {
                [one] => {
                    bind(&mut item, one, structure, work, &text, &set_ref);
                    bound.push(item);
                }
                found => {
                    *text(&mut item) = format!("relation {id}");
                    let reason = if found.is_empty() {
                        not_found
                    } else {
                        ambiguous
                    };
                    unbound.push((item, reason.to_owned()));
                }
            }
        }
        (bound, unbound)
    }

    /// A text claim that named no constraint and no open obligation is looked
    /// for among the relations of the structure this save published: by its
    /// complete text, normalized as a requirement's text is, or by the stable
    /// reference of that text. Only a claim that found nothing is taken here;
    /// an ambiguous one stays ambiguous and one already bound is not looked at
    /// again. Exactly one relation binds, as a typed reference to this capsule's
    /// structure; several are ambiguous; none leaves the claim as it was. A
    /// malformed reference is not tried as text.
    #[allow(clippy::type_complexity)]
    pub(crate) fn fallback<T>(
        structure: &Value,
        work: Selection<'_>,
        unbound: Vec<(T, String)>,
        text: impl Fn(&mut T) -> &mut String,
        set_ref: impl Fn(&mut T, Value),
        not_found: &str,
        ambiguous: &str,
    ) -> (Vec<T>, Vec<(T, String)>) {
        let (mut bound, mut still) = (Vec::new(), Vec::new());
        for (mut item, reason) in unbound {
            if reason != not_found {
                still.push((item, reason));
                continue;
            }
            let given = text(&mut item).clone();
            let hits = match (given.starts_with("sha256:"), digest_ref(&given)) {
                (true, Some(hex)) => live(structure, |r| {
                    digest_of(r).is_some_and(|d| d.starts_with(&hex))
                }),
                (true, None) => Vec::new(),
                (false, _) => {
                    let wanted = crate::checkpoint_fields::normalized(&given, usize::MAX);
                    live(structure, |r| {
                        r["text"].as_str().is_some_and(|t| {
                            crate::checkpoint_fields::normalized(t, usize::MAX) == wanted
                        })
                    })
                }
            };
            match hits.as_slice() {
                [one] => {
                    bind(&mut item, one, structure, work, &text, &set_ref);
                    bound.push(item);
                }
                [] => still.push((item, reason)),
                _ => still.push((item, ambiguous.to_owned())),
            }
        }
        (bound, still)
    }

    /// `sha256:` and 12 to 64 hex digits, lower-cased; anything else is not a
    /// reference.
    pub(crate) fn digest_ref(given: &str) -> Option<String> {
        let hex = given.strip_prefix("sha256:")?;
        ((12..=64).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hex.to_ascii_lowercase())
    }

    /// The hex digest of a relation's text, by the one algorithm requirement
    /// references use.
    fn digest_of(relation: &Value) -> Option<String> {
        relation["text"]
            .as_str()
            .map(|t| super::obligation_sources::text_digest(t)[7..].to_owned())
    }

    fn live<'s>(structure: &'s Value, matches: impl Fn(&Value) -> bool) -> Vec<&'s Value> {
        structure["relations"]
            .as_array()
            .into_iter()
            .flatten()
            // A settled requirement is not in force: a declaration naming it
            // stays unbound and counts for no coverage.
            .filter(|r| {
                r["accepted"] != "revoked" && !crate::task_structure::settled(r) && matches(r)
            })
            .collect()
    }

    fn bind<T>(
        item: &mut T,
        relation: &Value,
        structure: &Value,
        work: Selection<'_>,
        text: &impl Fn(&mut T) -> &mut String,
        set_ref: &impl Fn(&mut T, Value),
    ) {
        *text(item) = relation["text"].as_str().unwrap_or("").to_owned();
        set_ref(
            item,
            json!({"work_id": work.id(), "id": relation["id"], "revision": structure["revision"]}),
        );
    }
}

/// C1: a requirement (a constraint or an open obligation) may carry the
/// agent's reading of it and the points the instruction left unspecified with
/// the choice the agent made. All of it is a claim: Cord checks only that the
/// requirement exists and that the texts are bounded, then records it as a
/// ledger row (`kind: requirement_interpretation`); a later declaration for the
/// same requirement supersedes the earlier one, which stays in the ledger.
pub(crate) mod interpretations {
    use super::obligation_sources::text_digest;
    use super::requirement_backing::bind_texts;
    use crate::{checkpoint_ledger, work_selection::Selection};
    use serde_json::{json, Map, Value};
    use std::path::Path;

    // Claims are stored whole (the end of a criterion can be its key condition);
    // only display is shortened. The limit guards the ledger, not the wording.
    pub(crate) const READING_MAX: usize = 2000;
    pub(crate) const POINT_MAX: usize = 400;
    pub(crate) const UNSPECIFIED_MAX: usize = 10;

    #[derive(Debug)]
    pub(crate) struct Interpretation {
        /// Original request order; never persisted as part of a claim.
        pub input_index: usize,
        pub text: String,
        pub reading: String,
        /// (point, choice, kind): kind is None for an ordinary choice, or
        /// `conflict` (the requirement conflicts with an existing test or
        /// constraint and the choice resolves it) or `unchecked` (a risk the
        /// agent saw and did not check). All claims.
        pub unspecified: Vec<(String, String, Option<String>)>,
        /// Step 4c: a typed reference to a task-structure relation instead of
        /// text; resolved after publication against that capsule's structure.
        pub relation: Option<String>,
        pub relation_ref: Option<Value>,
    }

    pub(crate) fn unspecified_json(items: &[(String, String, Option<String>)]) -> Vec<Value> {
        items
            .iter()
            .map(|(p, c, k)| match k {
                Some(k) => json!({"point": p, "choice": c, "kind": k}),
                None => json!({"point": p, "choice": c}),
            })
            .collect()
    }

    fn bounded(value: Option<&Value>, max: usize, field: &str) -> Result<String, String> {
        let text = value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("field_invalid:{field}"))?;
        if text.chars().count() > max {
            return Err(format!("field_too_long:{field}"));
        }
        Ok(text.to_owned())
    }

    pub(crate) fn split(
        mut input: Map<String, Value>,
    ) -> Result<
        (
            Map<String, Value>,
            Vec<Interpretation>,
            Vec<(usize, String)>,
        ),
        String,
    > {
        let Some(value) = input.remove("interpretations") else {
            return Ok((input, Vec::new(), Vec::new()));
        };
        let items = value
            .as_array()
            .ok_or_else(|| "field_invalid:interpretations".to_string())?;
        // R1: one malformed or overlong claim no longer refuses the whole save;
        // it is left out and named (field_* reason). Callers refuse when nothing
        // else was asked.
        let mut out = Vec::new();
        let mut rejected = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let parsed = (|| -> Result<Interpretation, String> {
                let object = item
                    .as_object()
                    .ok_or_else(|| "field_invalid:interpretations".to_string())?;
                if object
                    .keys()
                    .any(|k| !matches!(k.as_str(), "text" | "relation" | "reading" | "unspecified"))
                {
                    return Err("field_invalid:interpretations".into());
                }
                let (text, relation) =
                    super::relation_refs::text_or_relation(object, "interpretations")?;
                let reading = bounded(
                    object.get("reading"),
                    READING_MAX,
                    "interpretations.reading",
                )?;
                let mut unspecified = Vec::new();
                if let Some(list) = object.get("unspecified") {
                    let list = list
                        .as_array()
                        .ok_or_else(|| "field_invalid:interpretations.unspecified".to_string())?;
                    if list.len() > UNSPECIFIED_MAX {
                        return Err("field_too_long:interpretations.unspecified".into());
                    }
                    for entry in list {
                        let entry = entry.as_object().ok_or_else(|| {
                            "field_invalid:interpretations.unspecified".to_string()
                        })?;
                        if entry
                            .keys()
                            .any(|k| !matches!(k.as_str(), "point" | "choice" | "kind"))
                        {
                            return Err("field_invalid:interpretations.unspecified".into());
                        }
                        let kind = match entry.get("kind") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(k)) if k == "choice" => None,
                            Some(Value::String(k)) if k == "conflict" || k == "unchecked" => {
                                Some(k.clone())
                            }
                            Some(_) => {
                                return Err("field_invalid:interpretations.unspecified".into())
                            }
                        };
                        unspecified.push((
                            bounded(entry.get("point"), POINT_MAX, "interpretations.unspecified")?,
                            bounded(
                                entry.get("choice"),
                                POINT_MAX,
                                "interpretations.unspecified",
                            )?,
                            kind,
                        ));
                    }
                }
                Ok(Interpretation {
                    input_index: index,
                    text,
                    reading,
                    unspecified,
                    relation,
                    relation_ref: None,
                })
            })();
            match parsed {
                Ok(i) => out.push(i),
                Err(reason) if reason.starts_with("field_") => rejected.push((index, reason)),
                Err(reason) => return Err(reason),
            }
        }
        Ok((input, out, rejected))
    }

    /// Each interpreted text names exactly one requirement of the merged
    /// fields, or the item is returned as unbound with the reason.
    #[allow(clippy::type_complexity)]
    pub(crate) fn bind(
        fields: &Value,
        items: Vec<Interpretation>,
    ) -> (Vec<Interpretation>, Vec<(Interpretation, String)>) {
        // A typed relation reference is resolved after publication.
        let (mut bound, items): (Vec<Interpretation>, Vec<Interpretation>) =
            items.into_iter().partition(|i| i.relation.is_some());
        let texts = bind_texts(
            fields,
            items.iter().map(|i| i.text.as_str()),
            "interpretation_item_not_found",
            "interpretation_ambiguous",
        );
        let mut unbound = Vec::new();
        for (mut i, t) in items.into_iter().zip(texts) {
            match t {
                Ok(t) => {
                    i.text = t;
                    bound.push(i);
                }
                Err(reason) => unbound.push((i, reason)),
            }
        }
        (bound, unbound)
    }

    pub(crate) fn record(
        prefix: &Path,
        result: &Value,
        work: Selection<'_>,
        items: &[Interpretation],
        now: &str,
    ) -> Result<(), String> {
        let row = json!({
            "kind": "requirement_interpretation",
            "ts": now,
            "capsule_sha256": result["capsule_sha256"],
            "work_id": work.id(),
            "items": items.iter().map(|i| json!({
                "text_sha256": text_digest(&i.text),
                "text_prefix": i.text.chars().take(60).collect::<String>(),
                "reading": i.reading,
                "unspecified": unspecified_json(&i.unspecified),
                "relation_ref": i.relation_ref,
            })).collect::<Vec<_>>(),
        });
        checkpoint_ledger::append(prefix, &row)
    }
}

/// P2: a requirement (a constraint or an open obligation) may name the check
/// that backs it — a declared check id from `.cord/verify.json` or a recorded
/// Cord verification run. Cord checks only that the check or run exists; whether
/// the run is current (after the last edit) and passed is read at report time;
/// whether it covers the requirement is not judged here.
pub(crate) mod requirement_backing {
    use super::obligation_sources::text_digest;
    use crate::{
        checkpoint_fields, checkpoint_ledger, session, verify_record, work_selection::Selection,
    };
    use serde_json::{json, Map, Value};
    use std::path::Path;

    pub(crate) const CRITERION_MAX: usize = 2000;

    #[derive(Debug)]
    pub(crate) struct Backing {
        /// Original request order; never persisted as part of a claim.
        pub input_index: usize,
        pub text: String,
        pub check: Option<String>,
        pub run: Option<String>,
        /// C1: how the agent says this requirement is observed to hold — a claim,
        /// recorded beside the check or run (or alone, as a declaration).
        pub criterion: Option<String>,
        /// Process constraint: paths that must stay unchanged. The agent names
        /// which paths a requirement is about (a judgement); whether any of them
        /// changed is read from Git at report time (a fact), never declared.
        pub unchanged: Option<Vec<String>>,
        /// Step 4c: typed reference to a task-structure relation (see Interpretation).
        pub relation: Option<String>,
        pub relation_ref: Option<Value>,
    }

    pub(crate) const PATHS_MAX: usize = 10;
    pub(crate) const PATH_MAX: usize = 200;

    fn unchanged_of(value: &Value) -> Result<Vec<String>, String> {
        let object = value
            .as_object()
            .filter(|o| o.len() == 1)
            .ok_or_else(|| "field_invalid:backed_by.paths".to_string())?;
        let list = object
            .get("unchanged")
            .and_then(Value::as_array)
            .filter(|l| !l.is_empty() && l.len() <= PATHS_MAX)
            .ok_or_else(|| "field_invalid:backed_by.paths".to_string())?;
        list.iter()
            .map(|g| {
                let g = g
                    .as_str()
                    .map(str::trim)
                    .filter(|g| !g.is_empty() && g.chars().count() <= PATH_MAX)
                    .ok_or_else(|| "field_invalid:backed_by.paths".to_string())?;
                let relative = !g.starts_with('/')
                    && !g.starts_with('~')
                    && !g.contains('\\')
                    && !g.split('/').any(|seg| seg == ".." || seg == ".");
                if !relative {
                    return Err("field_invalid:backed_by.paths".to_string());
                }
                Ok(g.to_owned())
            })
            .collect()
    }

    pub(crate) fn split(
        prefix: &Path,
        workspace: &Path,
        mut input: Map<String, Value>,
    ) -> Result<(Map<String, Value>, Vec<Backing>, Vec<(usize, String)>), String> {
        let Some(value) = input.remove("backed_by") else {
            return Ok((input, Vec::new(), Vec::new()));
        };
        let items = value
            .as_array()
            .ok_or_else(|| "field_invalid:backed_by".to_string())?;
        // R1: a malformed or overlong item is left out and named (field_*);
        // an unknown check or run still refuses the whole save.
        let mut out = Vec::new();
        let mut rejected = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let parsed = (|| -> Result<Backing, String> {
                let object = item
                    .as_object()
                    .ok_or_else(|| "field_invalid:backed_by".to_string())?;
                if object.keys().any(|k| {
                    !matches!(
                        k.as_str(),
                        "text" | "relation" | "check" | "run" | "criterion" | "paths"
                    )
                }) {
                    return Err("field_invalid:backed_by".into());
                }
                let criterion = match object.get("criterion") {
                    None | Some(Value::Null) => None,
                    Some(value) => {
                        let text = value
                            .as_str()
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .ok_or_else(|| "field_invalid:backed_by".to_string())?;
                        if text.chars().count() > CRITERION_MAX {
                            return Err("field_too_long:backed_by.criterion".into());
                        }
                        Some(text.to_owned())
                    }
                };
                let (text, relation) = super::relation_refs::text_or_relation(object, "backed_by")?;
                let check = object
                    .get("check")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let run = object.get("run").and_then(Value::as_str).map(str::to_owned);
                let unchanged = match object.get("paths") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(unchanged_of(value)?),
                };
                // At most one of check/run/paths names the evidence; a criterion
                // alone is a declaration without a check yet.
                let named = [check.is_some(), run.is_some(), unchanged.is_some()]
                    .iter()
                    .filter(|b| **b)
                    .count();
                if named > 1 || (named == 0 && criterion.is_none()) {
                    return Err("field_invalid:backed_by".into());
                }
                let backing = Backing {
                    input_index: index,
                    text,
                    check,
                    run,
                    criterion,
                    unchanged,
                    relation,
                    relation_ref: None,
                };
                Ok(backing)
            })();
            match parsed {
                Ok(backing) => {
                    verify(prefix, workspace, &backing)?;
                    out.push(backing);
                }
                Err(reason) if reason.starts_with("field_") => rejected.push((index, reason)),
                Err(reason) => return Err(reason),
            }
        }
        Ok((input, out, rejected))
    }

    fn verify(prefix: &Path, workspace: &Path, b: &Backing) -> Result<(), String> {
        if let Some(id) = &b.check {
            let (_, declared) = verify_record::committed(workspace)
                .map_err(|_| "backed_by_unknown_check".to_string())?;
            if !declared.iter().any(|d| d.id == *id) {
                return Err("backed_by_unknown_check".into());
            }
        }
        if let Some(run) = &b.run {
            let valid = run.len() == 36
                && run.starts_with("mcp-")
                && run[4..]
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
            if !valid {
                return Err("backed_by_unknown_run".into());
            }
            let source = session::read(prefix, run)?;
            if source.is_null() {
                return Err("backed_by_unknown_run".into());
            }
            let here = workspace.to_string_lossy();
            let recorded = source["meta"]["workspace"].as_str().unwrap_or("");
            let same = recorded == here
                || std::fs::canonicalize(recorded)
                    .ok()
                    .zip(std::fs::canonicalize(workspace).ok())
                    .is_some_and(|(a, b)| a == b);
            if !same {
                return Err("backed_by_unknown_run".into());
            }
            let found =
                source["events"].as_array().into_iter().flatten().any(|e| {
                    e["cord_verification"]["observation_id"].as_str() == Some(run.as_str())
                });
            if !found {
                return Err("backed_by_unknown_run".into());
            }
        }
        Ok(())
    }

    fn list(fields: &Value, name: &str) -> Vec<String> {
        let items = match &fields[name] {
            Value::Array(items) => items.clone(),
            Value::Object(o) if o.get("state").and_then(Value::as_str) == Some("known") => o
                .get("value")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        items
            .iter()
            .filter_map(Value::as_str)
            .map(|t| checkpoint_fields::normalized(t, usize::MAX))
            .collect()
    }

    /// Each text must name exactly one requirement: a constraint or an open
    /// obligation of the merged fields. Shared by backings and interpretations.
    /// The requirement each item names: by its exact text, or by a stable
    /// reference — `sha256:<hex>` of the requirement text (as the first screen,
    /// save results and refusals list it), at least 12 hex digits, unique.
    /// Returns the requirement texts, in order, for recording.
    pub(crate) fn bind_texts<'a>(
        fields: &Value,
        texts: impl Iterator<Item = &'a str>,
        not_found: &str,
        ambiguous: &str,
    ) -> Vec<Result<String, String>> {
        let mut requirements = list(fields, "constraints");
        requirements.extend(list(fields, "unresolved"));
        let mut out = Vec::new();
        for text in texts {
            let hits: Vec<&String> = match text.strip_prefix("sha256:") {
                Some(hex) if hex.len() >= 12 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    let hex = hex.to_ascii_lowercase();
                    requirements
                        .iter()
                        .filter(|t| text_digest(t)[7..].starts_with(&hex))
                        .collect()
                }
                Some(_) => {
                    out.push(Err(not_found.into()));
                    continue;
                }
                None => {
                    let wanted = checkpoint_fields::normalized(text, usize::MAX);
                    requirements.iter().filter(|t| **t == wanted).collect()
                }
            };
            // The same requirement may appear as a constraint and an obligation.
            let mut unique: Vec<&String> = hits.clone();
            unique.dedup();
            out.push(match unique.len() {
                0 => Err(not_found.into()),
                1 if hits.len() == 1 => Ok(unique[0].clone()),
                _ => Err(ambiguous.into()),
            });
        }
        out
    }

    /// Bound backings (text resolved to the requirement) and unbound ones with
    /// the reason; the caller keeps the unbound ones as claims, not coverage.
    #[allow(clippy::type_complexity)]
    pub(crate) fn bind(
        fields: &Value,
        backings: Vec<Backing>,
    ) -> (Vec<Backing>, Vec<(Backing, String)>) {
        // A typed relation reference is resolved after publication.
        let (mut bound, backings): (Vec<Backing>, Vec<Backing>) =
            backings.into_iter().partition(|b| b.relation.is_some());
        let texts = bind_texts(
            fields,
            backings.iter().map(|b| b.text.as_str()),
            "backed_by_item_not_found",
            "backed_by_ambiguous",
        );
        let mut unbound = Vec::new();
        for (mut b, t) in backings.into_iter().zip(texts) {
            match t {
                Ok(t) => {
                    b.text = t;
                    bound.push(b);
                }
                Err(reason) => unbound.push((b, reason)),
            }
        }
        (bound, unbound)
    }

    pub(crate) fn record(
        prefix: &Path,
        result: &Value,
        work: Selection<'_>,
        backings: &[Backing],
        now: &str,
    ) -> Result<(), String> {
        let row = json!({
            "kind": "requirement_backing",
            "ts": now,
            "capsule_sha256": result["capsule_sha256"],
            "work_id": work.id(),
            "backings": backings.iter().map(|b| json!({
                "text_sha256": text_digest(&b.text),
                "text_prefix": b.text.chars().take(60).collect::<String>(),
                "check": b.check, "run": b.run, "criterion": b.criterion,
                "paths": b.unchanged.as_ref().map(|u| json!({"unchanged": u})),
                "relation_ref": b.relation_ref,
            })).collect::<Vec<_>>(),
        });
        checkpoint_ledger::append(prefix, &row)
    }
}

/// P-R: obligation statements stay bounded strings; their instruction sources
/// are recorded beside the save as a ledger row (`kind: obligation_source`),
/// never inside the capsule, so no capsule field or consumer changes shape.
pub(crate) mod obligation_sources {
    use crate::{checkpoint_fields, checkpoint_ledger, session, work_selection::Selection};
    use serde_json::{json, Map, Value};
    use sha2::{Digest, Sha256};
    use std::path::Path;

    #[derive(Debug)]
    pub(crate) struct Declared {
        pub text: String,
        pub session: String,
        pub sha256: String,
    }

    pub(crate) fn text_digest(text: &str) -> String {
        let normalized = checkpoint_fields::normalized(text, usize::MAX);
        format!("sha256:{:x}", Sha256::digest(normalized.as_bytes()))
    }

    fn source_of(value: &Value) -> Result<(String, String), String> {
        let object = value
            .as_object()
            .ok_or_else(|| "field_invalid:unresolved_source".to_string())?;
        if object
            .keys()
            .any(|k| !matches!(k.as_str(), "kind" | "session" | "sha256"))
        {
            return Err("field_invalid:unresolved_source".into());
        }
        if object.get("kind").is_some_and(|k| k != "prompt") {
            return Err("field_invalid:unresolved_source".into());
        }
        let session = object
            .get("session")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "field_invalid:unresolved_source".to_string())?;
        let sha = object
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|s| s.len() == 71 && s.starts_with("sha256:"))
            .ok_or_else(|| "field_invalid:unresolved_source".to_string())?;
        Ok((session.to_owned(), sha.to_owned()))
    }

    /// Take `{text, source}` items out of `unresolved_add` and the
    /// `unresolved_source` op out of the request; return the plain request
    /// (strings only) and the declared sources, each already checked to exist.
    pub(crate) fn split(
        prefix: &Path,
        workspace: &Path,
        mut input: Map<String, Value>,
        original: &[u8],
    ) -> Result<(Vec<u8>, Vec<Declared>), String> {
        let mut declared = Vec::new();
        let mut changed = false;
        if let Some(Value::Array(items)) = input.get("unresolved_add").cloned() {
            let mut plain = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Object(object) => {
                        changed = true;
                        if object
                            .keys()
                            .any(|k| !matches!(k.as_str(), "text" | "source"))
                        {
                            return Err("field_invalid:unresolved_add".into());
                        }
                        let text = object
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| "field_invalid:unresolved_add".to_string())?;
                        let (session, sha256) =
                            source_of(object.get("source").unwrap_or(&Value::Null))?;
                        declared.push(Declared {
                            text: text.to_owned(),
                            session,
                            sha256,
                        });
                        plain.push(Value::String(text.to_owned()));
                    }
                    other => plain.push(other),
                }
            }
            input.insert("unresolved_add".into(), Value::Array(plain));
        }
        if let Some(value) = input.remove("unresolved_source") {
            changed = true;
            let items = value
                .as_array()
                .ok_or_else(|| "field_invalid:unresolved_source".to_string())?;
            for item in items {
                let object = item
                    .as_object()
                    .ok_or_else(|| "field_invalid:unresolved_source".to_string())?;
                let text = object
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "field_invalid:unresolved_source".to_string())?;
                let (session, sha256) = source_of(object.get("source").unwrap_or(&Value::Null))?;
                declared.push(Declared {
                    text: text.to_owned(),
                    session,
                    sha256,
                });
            }
        }
        for item in &declared {
            verify(prefix, workspace, item)?;
        }
        // Operations handled here (and by requirement_backing before us) are
        // taken out of the request; the merge composer must not see them.
        let _ = (changed, original);
        let partial = serde_json::to_vec(&Value::Object(input)).map_err(|e| e.to_string())?;
        Ok((partial, declared))
    }

    /// The source must be a recorded prompt of a session of this workspace.
    /// Existence only: nothing here says the obligation "comes from" it.
    fn verify(prefix: &Path, workspace: &Path, item: &Declared) -> Result<(), String> {
        if crate::hook_state::safe_id(&item.session)? != item.session {
            return Err("unresolved_source_unknown".into());
        }
        let session = session::read(prefix, &item.session)?;
        if session.is_null() {
            return Err("unresolved_source_unknown".into());
        }
        let here = workspace.to_string_lossy();
        let recorded = session["meta"]["workspace"].as_str().unwrap_or("");
        if recorded != here && !recorded.is_empty() {
            // Sessions may record the canonical path; compare canonically too.
            let same = std::fs::canonicalize(recorded)
                .ok()
                .zip(std::fs::canonicalize(workspace).ok())
                .is_some_and(|(a, b)| a == b);
            if !same {
                return Err("unresolved_source_unknown".into());
            }
        }
        let found =
            session["events"].as_array().into_iter().flatten().any(|e| {
                e["kind"] == "prompt" && e["sha256"].as_str() == Some(item.sha256.as_str())
            });
        if !found {
            return Err("unresolved_source_unknown".into());
        }
        Ok(())
    }

    /// Each declared text must name an obligation that is open after the merge.
    pub(crate) fn bind(fields: &Value, declared: Vec<Declared>) -> Result<Vec<Declared>, String> {
        if declared.is_empty() {
            return Ok(declared);
        }
        // Inherited fields keep their stored shape (a plain list or the
        // {state, value} wrapper); declared ones are wrapped. Read both.
        let list = match &fields["unresolved"] {
            Value::Array(items) => items.clone(),
            Value::Object(o) if o.get("state").and_then(Value::as_str) == Some("known") => o
                .get("value")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let open: Vec<String> = list
            .iter()
            .filter_map(Value::as_str)
            .map(|t| checkpoint_fields::normalized(t, usize::MAX))
            .collect();
        for item in &declared {
            let wanted = checkpoint_fields::normalized(&item.text, usize::MAX);
            match open.iter().filter(|t| **t == wanted).count() {
                0 => return Err("unresolved_item_not_found".into()),
                1 => {}
                // Two identical open statements cannot carry different
                // sources under a text key; refuse rather than bind both.
                _ => return Err("unresolved_source_ambiguous".into()),
            }
        }
        Ok(declared)
    }

    pub(crate) fn record(
        prefix: &Path,
        result: &Value,
        work: Selection<'_>,
        declared: &[Declared],
        now: &str,
    ) -> Result<(), String> {
        let row = json!({
            "kind": "obligation_source",
            "ts": now,
            "capsule_sha256": result["capsule_sha256"],
            "work_id": work.id(),
            "sources": declared.iter().map(|d| json!({
                "text_sha256": text_digest(&d.text),
                "text_prefix": d.text.chars().take(60).collect::<String>(),
                "source": {"kind": "prompt", "session": d.session, "sha256": d.sha256},
            })).collect::<Vec<_>>(),
        });
        checkpoint_ledger::append(prefix, &row)
    }
}

/// `memory close`: the current continuation here, marked finished, through
/// the ordinary declared save (a new capsule; the old bytes stay). Its fields
/// are inherited exactly (known values as values, unknown as unknown with their
/// reason); open obligations need `carry_over`, as the save path decides.
pub fn close(
    prefix: &Path,
    workspace: &Path,
    carry_over: bool,
    now: &str,
    origin: &str,
) -> Result<Value, String> {
    close_for_work(
        prefix,
        workspace,
        carry_over,
        now,
        origin,
        Selection::Default,
    )
}

pub fn close_for_work(
    prefix: &Path,
    workspace: &Path,
    carry_over: bool,
    now: &str,
    origin: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    checkpoint_prepare::admission(prefix)?;
    let observed = git_basis::inspect(workspace, None)?;
    let selected =
        checkpoint_store::read_selected_snapshot_for_work(prefix, &observed["identity"], work)?
            .ok_or("no_continuation_for_this_directory")?;
    let fields = selected["capsule"]["fields"]
        .as_object()
        .ok_or("capsule_fields_invalid")?;
    let mut out = Map::new();
    for key in [
        "objective",
        "constraints",
        "stage",
        "unresolved",
        "evidenceRefs",
        "next",
    ] {
        let field = fields.get(key).ok_or("capsule_fields_invalid")?;
        out.insert(
            key.into(),
            if field["state"] == "known" {
                field["value"].clone()
            } else {
                serde_json::json!({"state":"unknown",
                    "reason":field["reason"].as_str().unwrap_or("not_provided")})
            },
        );
    }
    out.insert("closed".into(), Value::Bool(true));
    if carry_over {
        out.insert("carry_over".into(), Value::Bool(true));
    }
    let raw = checkpoint_format::python_json(&Value::Object(out), false, false)?;
    checkpoint_prepare::save_declared_for_work(prefix, workspace, &raw, now, origin, work)
}

/// Host entry shared by installed dispatch and parity tests.
pub fn hook(
    prefix: &Path,
    workspace: &Path,
    sub: &str,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
) -> Result<Value, String> {
    let _timing = crate::timing::span("save.hook");
    checkpoint_prepare::admission(prefix)?;
    let scope = git_basis::observe_scope(workspace)?;
    hook_in_scope(prefix, &scope, sub, event, now, unix_time, host)
}

/// Reuse the dispatcher's request-local scope observation, never cached HEAD
/// or dirty state. A save callback still observes and validates its own basis.
pub fn hook_in_scope(
    prefix: &Path,
    scope: &git_basis::WorkspaceScope,
    sub: &str,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
) -> Result<Value, String> {
    hook_in_scope_for_work(
        prefix,
        scope,
        sub,
        event,
        now,
        unix_time,
        host,
        Selection::Default,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn hook_in_scope_for_work(
    prefix: &Path,
    scope: &git_basis::WorkspaceScope,
    sub: &str,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
    work: Selection<'_>,
) -> Result<Value, String> {
    checkpoint_prepare::admission(prefix)?;
    let canonical = scope.workspace();
    let event_cwd = event["cwd"].as_str().ok_or("host_event_cwd_missing")?;
    let metadata =
        std::fs::symlink_metadata(event_cwd).map_err(|_| "host_event_cwd_unavailable")?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("directory_untrusted".into());
    }
    let source_cwd = std::fs::canonicalize(event_cwd).map_err(|_| "host_event_cwd_unavailable")?;
    // Same pathname is not proof of unchanged repository ownership: a nested
    // repository/provider can appear during admission. Recheck only scope,
    // never HEAD/dirty/touched bytes, immediately before session side effects.
    // In-process first: the nearest `.git` above the event cwd must still be
    // the scope's top (a nested repository appearing in between is caught the
    // same way). Only when discovery is redirected (GIT_DIR / GIT_WORK_TREE)
    // or ambiguous does it fall back to the Git-observed scope.
    match git_basis::find_top(Path::new(event_cwd)) {
        Some(top) if top.as_path() == scope.workspace() => {
            // Same refusals the Git-observed scope applies to the input path
            // and the top: a provider manifest claims the directory.
            git_basis::reject_non_git_basis(&source_cwd)?;
            git_basis::reject_non_git_basis(&top)?;
        }
        Some(_) => return Err("host_event_workspace_mismatch".into()),
        None => {
            let event_scope = git_basis::observe_scope(Path::new(event_cwd))?;
            if event_scope.stable() != scope.stable() {
                return Err("host_event_workspace_mismatch".into());
            }
        }
    }
    let mut normalized = event.clone();
    normalized["cwd"] = scope.stable()["workspace"].clone();
    // Preserve the host's supplied identity until run_for_work has checked it
    // against the process selection and any Cord tool_input.work_id.
    // Bind session ownership to the Git root without changing relative tool
    // paths from a host launched in a subdirectory. Never change process cwd.
    if matches!(
        normalized["tool_name"].as_str(),
        Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit")
    ) {
        for key in ["file_path", "notebook_path"] {
            if let Some(path) = normalized["tool_input"][key].as_str() {
                if Path::new(path).is_relative() {
                    normalized["tool_input"][key] = Value::String(
                        source_cwd
                            .join(path)
                            .to_str()
                            .ok_or("tool_path_not_utf8")?
                            .into(),
                    );
                }
            }
        }
    }
    hook_runtime::run_for_work(
        prefix,
        canonical,
        sub,
        &normalized,
        now,
        unix_time,
        host,
        |sid, note, selected, fold| {
            auto_fold_for_work(
                prefix,
                canonical,
                sid,
                Some(note),
                now,
                "hook_auto_save",
                selected,
                fold,
            )
        },
        work,
    )
}

/// Fast post-tool path (Claude 2026-09-23): an ordinary tool call (not a
/// verification) never saves a checkpoint, so it needs neither the repository
/// fingerprint nor any Git child — only the worktree top (found in-process) to
/// own the session, and the session append itself. A verification boundary
/// keeps the full path (it auto-saves). Returns None when the fast path does
/// not apply, so the caller falls back to the full, Git-observed path.
pub fn post_tool_fast(
    prefix: &Path,
    top: &Path,
    event: &Value,
    now: &str,
    unix_time: f64,
    host: &str,
) -> Result<Option<Value>, String> {
    let canonical = top.to_str().ok_or("workspace_path_not_utf8")?;
    let tool = crate::event::tool_event(event, canonical)?;
    if tool.get("command").is_some() {
        let (rules, _) = rules::load_rules_for(prefix, top, tool["command"].as_str())?;
        if !crate::derive::classify(&tool, &rules)?.is_null() {
            return Ok(None);
        }
    }
    checkpoint_prepare::admission(prefix)?;
    let event_cwd = event["cwd"].as_str().ok_or("host_event_cwd_missing")?;
    let metadata =
        std::fs::symlink_metadata(event_cwd).map_err(|_| "host_event_cwd_unavailable")?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("directory_untrusted".into());
    }
    let source_cwd = std::fs::canonicalize(event_cwd).map_err(|_| "host_event_cwd_unavailable")?;
    git_basis::reject_non_git_basis(&source_cwd)?;
    git_basis::reject_non_git_basis(top)?;
    let mut normalized = event.clone();
    normalized["cwd"] = Value::String(canonical.to_owned());
    if matches!(
        normalized["tool_name"].as_str(),
        Some("Edit" | "Write" | "MultiEdit" | "NotebookEdit")
    ) {
        for key in ["file_path", "notebook_path"] {
            if let Some(path) = normalized["tool_input"][key].as_str() {
                if Path::new(path).is_relative() {
                    normalized["tool_input"][key] = Value::String(
                        source_cwd
                            .join(path)
                            .to_str()
                            .ok_or("tool_path_not_utf8")?
                            .into(),
                    );
                }
            }
        }
    }
    hook_runtime::run(
        prefix,
        top,
        "post-tool",
        &normalized,
        now,
        unix_time,
        host,
        |_, _| Err("fast_path_never_saves".into()),
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn the_receipt_names_what_was_registered_without_dependencies() {
        // SR-1: only what this save registered, only what holds on resources
        // and says nothing; the change set it gives is one the structure accepts.
        use crate::task_structure::{apply, UserWords};
        let words = vec![
            ("sha256:a".to_owned(), "Keep the API stable.".to_owned()),
            ("sha256:b".to_owned(), "Never touch tests/.".to_owned()),
            ("sha256:c".to_owned(), "Log quietly.".to_owned()),
            ("sha256:d".to_owned(), "Ship on Friday.".to_owned()),
        ];
        let first = apply(
            None,
            &json!({"read_revision":0,"changes":[
                {"kind":"requirement","text":"Stable API","quote":"Keep the API stable."},
                {"kind":"boundary","text":"No tests","quote":"Never touch tests/.","paths":["tests/"]},
                {"kind":"requirement","text":"Quiet logs","quote":"Log quietly.","depends_on":[]},
                {"kind":"suggestion","text":"Maybe cache"}]}),
            &UserWords::new(&words),
        )
        .unwrap();
        let notice = undeclared_notice(&json!({"structure": first}), 1).unwrap();
        assert_eq!(notice["relations"], json!(["r1.1"]));
        assert!(notice["meaning"]
            .as_str()
            .unwrap()
            .contains("unknown, not none"));
        // A later save that registers nothing new says nothing about r1.1,
        // and one that registers another names only that one.
        assert_eq!(undeclared_notice(&json!({"structure": first}), 2), None);
        let second = apply(
            Some(&first),
            &json!({"read_revision":1,"changes":[
                {"kind":"requirement","text":"Friday","quote":"Ship on Friday."}]}),
            &UserWords::new(&words),
        )
        .unwrap();
        let later = undeclared_notice(&json!({"structure": second}), 2).unwrap();
        assert_eq!(later["relations"], json!(["r2.1"]));
        // What the receipt gives is a change set the structure accepts, and
        // after it nothing is left to say.
        let declared = apply(
            Some(&first),
            &notice["declare"]["structure_delta"],
            &UserWords::new(&words),
        )
        .unwrap();
        let r = declared["relations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "r1.1")
            .unwrap();
        assert_eq!(r["depends_on"], json!([]));
        assert_eq!(undeclared_notice(&json!({"structure": declared}), 1), None);
        assert_eq!(undeclared_notice(&json!({}), 1), None);
    }

    #[test]
    fn the_given_change_set_is_filled_in_per_relation_not_saved_blind() {
        // Three registered at once: one that holds on nothing, one that holds
        // on a file, one the agent is not sure of. The receipt names all
        // three; what is saved is decided for each, and the unsure one stays
        // unknown instead of being declared empty with the others.
        use crate::task_structure::{apply, UserWords};
        let words = vec![
            (
                "sha256:a".to_owned(),
                "Report hours at delivery.".to_owned(),
            ),
            ("sha256:b".to_owned(), "Keep the API stable.".to_owned()),
            ("sha256:c".to_owned(), "Log quietly.".to_owned()),
        ];
        let first = apply(
            None,
            &json!({"read_revision":0,"changes":[
                {"kind":"requirement","text":"Hours","quote":"Report hours at delivery."},
                {"kind":"requirement","text":"Stable API","quote":"Keep the API stable."},
                {"kind":"requirement","text":"Quiet logs","quote":"Log quietly."}]}),
            &UserWords::new(&words),
        )
        .unwrap();
        let notice = undeclared_notice(&json!({"structure": first}), 1).unwrap();
        assert_eq!(notice["relations"], json!(["r1.1", "r1.2", "r1.3"]));
        let meaning = notice["meaning"].as_str().unwrap();
        for said in [
            "each relation on its own",
            "remove it from `declare`",
            "only when every relation",
        ] {
            assert!(meaning.contains(said), "{meaning}");
        }
        assert!(!meaning.contains("as it is"), "{meaning}");
        let mut filled = notice["declare"]["structure_delta"].clone();
        let changes = filled["changes"].as_array_mut().unwrap();
        changes[1]["add"] = json!(["src/api.rs"]);
        changes.remove(2);
        struct Seen;
        impl crate::task_structure::Resources for Seen {
            fn observe(&self, _: &str) -> Result<Value, String> {
                Ok(json!({"kind":"path","content":"sha256:seen"}))
            }
        }
        let declared = crate::task_structure::apply_with(
            Some(&first),
            &filled,
            &UserWords::new(&words),
            &Seen,
        )
        .unwrap();
        let of = |id: &str| {
            declared["relations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(of("r1.1")["depends_on"], json!([]));
        assert_eq!(of("r1.2")["depends_on"][0]["resource"], "src/api.rs");
        assert!(of("r1.3")["depends_on"].is_null());
        assert_eq!(
            crate::task_structure::registered_undeclared(&declared, 1),
            vec!["r1.3".to_owned()]
        );
    }

    #[test]
    fn the_receipt_says_what_is_left_only_near_a_limit() {
        // SR-6b-1: seven eighths of each limit; under it nothing is said.
        let capsule = |in_force: usize, proposed: usize, open: usize| {
            let mut relations: Vec<Value> = (0..in_force)
                .map(|i| {
                    json!({"id":format!("a{i}"),"kind":"requirement","accepted":"accepted",
                    "source":{"kind":"user"}})
                })
                .collect();
            relations.extend((0..proposed).map(|i| {
                json!({"id":format!("p{i}"),"kind":"requirement","accepted":"proposed",
                    "source":{"kind":"agent"}})
            }));
            relations.push(json!({"id":"gone","kind":"requirement","accepted":"revoked"}));
            json!({"structure":{"relations":relations},
                "fields":{"unresolved":{"state":"known",
                    "value":(0..open).map(|i| format!("o{i}")).collect::<Vec<_>>()}}})
        };
        assert_eq!(capacity_notice(&capsule(42, 13, 27)), None);
        assert_eq!(capacity_notice(&json!({})), None);
        let n = capacity_notice(&capsule(43, 13, 27)).unwrap();
        assert_eq!(n["relations"], json!({"current":56,"limit":64,"left":8}));
        assert!(n.get("proposals").is_none() && n.get("unresolved").is_none());
        assert!(n["at_the_limit"]
            .as_str()
            .unwrap()
            .contains("refused whole"));
        let n = capacity_notice(&capsule(0, 14, 0)).unwrap();
        assert_eq!(n["proposals"], json!({"current":14,"limit":16,"left":2}));
        assert!(n.get("relations").is_none());
        let n = capacity_notice(&capsule(0, 0, 32)).unwrap();
        assert_eq!(n["unresolved"], json!({"current":32,"limit":32,"left":0}));
        assert!(n["at_the_limit"]
            .as_str()
            .unwrap()
            .contains("unresolved_done"));
        // A path boundary proposed from the user's words is a current
        // relation and not a counted proposal.
        let mut c = capsule(0, 13, 0);
        c["structure"]["relations"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"u","kind":"boundary",
            "accepted":"proposed","source":{"kind":"user"},"paths":["tests/"]}));
        assert_eq!(capacity_notice(&c), None);
    }
    #[test]
    fn unchanged_cwd_does_not_hide_changed_scope_before_recording() {
        use std::{
            fs,
            process::Command,
            time::{SystemTime, UNIX_EPOCH},
        };
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("cord-scope-recheck-{}-{nonce}", std::process::id()));
        let prefix = root.join("prefix");
        let workspace = root.join("workspace");
        let nested = workspace.join("nested");
        fs::create_dir_all(&prefix).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&workspace, &["init", "-q"]);
        let prefix = fs::canonicalize(prefix).unwrap();
        let nested = fs::canonicalize(nested).unwrap();
        let scope = git_basis::observe_scope(&nested).unwrap();
        let event = json!({"session_id":"scope-recheck","cwd":nested,"tool_name":"Read"});
        fs::write(nested.join("cord-basis.json"), "{}").unwrap();
        assert!(hook_in_scope(&prefix, &scope, "post-tool", &event, "now", 1.0, "test").is_err());
        fs::remove_file(nested.join("cord-basis.json")).unwrap();
        git(&nested, &["init", "-q"]);
        assert_eq!(
            hook_in_scope(&prefix, &scope, "post-tool", &event, "now", 1.0, "test").unwrap_err(),
            "host_event_workspace_mismatch"
        );
        assert!(!prefix.join("sessions").exists());
        assert!(!prefix.join("hook-state").exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn no_knowledge_from_absent_base() {
        let fields = autosave::compose(&json!({}), &Value::Null, None).unwrap();
        assert_eq!(fields["unresolved"]["state"], "unknown");
    }

    #[test]
    fn malformed_merge_keeps_public_error_reason_before_any_io() {
        assert_eq!(
            merge(
                Path::new("/not-opened"),
                Path::new("/not-opened"),
                b"not json",
                "now"
            )
            .unwrap_err(),
            "fields_json_invalid"
        );
    }
}

#[cfg(test)]
mod relation_ref_tests {
    use super::obligation_sources::text_digest;
    use super::relation_refs::{digest_ref, fallback, resolve, text_or_relation};
    use crate::work_selection::Selection;
    use serde_json::{json, Map, Value};

    #[derive(Debug, Clone)]
    struct Claim {
        text: String,
        relation: Option<String>,
        bound: Option<Value>,
    }
    fn claim(text: &str) -> (Claim, String) {
        (
            Claim {
                text: text.into(),
                relation: None,
                bound: None,
            },
            "not_found".into(),
        )
    }
    fn structure() -> Value {
        json!({"revision": 7, "relations": [
            {"id":"r1.1","kind":"requirement","accepted":"accepted","text":"Keep the API stable."},
            {"id":"r2.1","kind":"requirement","accepted":"proposed","text":"Use the single character."},
            {"id":"r3.1","kind":"requirement","accepted":"accepted","text":"Twice said."},
            {"id":"r3.2","kind":"requirement","accepted":"accepted","text":"Twice said."},
            {"id":"r4.1","kind":"requirement","accepted":"revoked","text":"No longer wanted."},
            {"id":"r5.1","kind":"requirement","accepted":"accepted","text":"r9.9"}]})
    }
    fn by_text(unbound: Vec<(Claim, String)>) -> (Vec<Claim>, Vec<(Claim, String)>) {
        fallback(
            &structure(),
            Selection::Default,
            unbound,
            |c| &mut c.text,
            |c, r| c.bound = Some(r),
            "not_found",
            "ambiguous",
        )
    }
    fn by_relation(id: &str) -> (Vec<Claim>, Vec<(Claim, String)>) {
        resolve(
            &structure(),
            Selection::Default,
            vec![Claim {
                text: String::new(),
                relation: Some(id.into()),
                bound: None,
            }],
            |c| &mut c.relation,
            |c| &mut c.text,
            |c, r| c.bound = Some(r),
            "relation_not_found",
            "ambiguous",
        )
    }
    fn reference(text: &str, digits: usize) -> String {
        text_digest(text)[..7 + digits].to_owned()
    }

    #[test]
    fn text_that_named_no_field_names_the_relation_with_that_text_or_reference() {
        let stable = "Keep the API stable.";
        for given in [
            stable.to_owned(),
            "  Keep the   API stable. ".to_owned(),
            reference(stable, 12),
            reference(stable, 64),
            reference(stable, 12)
                .to_uppercase()
                .replace("SHA256:", "sha256:"),
        ] {
            let (bound, still) = by_text(vec![claim(&given)]);
            assert!(still.is_empty(), "{given}");
            assert_eq!(bound[0].text, stable);
            assert_eq!(
                bound[0].bound,
                Some(json!({"work_id": null, "id": "r1.1", "revision": 7})),
                "{given}"
            );
        }
        // A proposal can be named; naming it changes nothing in it.
        let (bound, _) = by_text(vec![claim("Use the single character.")]);
        assert_eq!(bound[0].bound.as_ref().unwrap()["id"], "r2.1");
    }

    #[test]
    fn what_names_no_single_relation_stays_an_unbound_claim() {
        let stable = "Keep the API stable.";
        for (given, reason) in [
            ("Never said.", "not_found"),
            ("Keep the API", "not_found"),
            ("No longer wanted.", "not_found"),
            ("Twice said.", "ambiguous"),
            ("r1.1", "not_found"),
            ("relation:r1.1", "not_found"),
        ] {
            let (bound, still) = by_text(vec![claim(given)]);
            assert!(bound.is_empty(), "{given}");
            assert_eq!(still[0].1, reason, "{given}");
            assert_eq!(still[0].0.text, given, "the claim keeps its own text");
        }
        // A reference of the wrong shape is not tried as text, and one that is
        // nobody's stays unbound.
        for given in [
            reference(stable, 11),
            format!("{}0", reference(stable, 64)),
            "sha256:zzzzzzzzzzzz".to_owned(),
            "sha256:000000000000".to_owned(),
            reference("Twice said.", 12),
        ] {
            let (bound, still) = by_text(vec![claim(&given)]);
            assert!(bound.is_empty(), "{given}");
            let expected = if given == reference("Twice said.", 12) {
                "ambiguous"
            } else {
                "not_found"
            };
            assert_eq!(still[0].1, expected, "{given}");
        }
        // An ambiguous claim is not looked at again, whatever the relations hold.
        let (bound, still) = by_text(vec![(claim(stable).0, "ambiguous".into())]);
        assert!(bound.is_empty());
        assert_eq!(still[0].1, "ambiguous");
        // Text is never read as an id; a requirement whose text is exactly
        // that is still named by its text.
        let (bound, _) = by_text(vec![claim("r9.9")]);
        assert_eq!(bound[0].bound.as_ref().unwrap()["id"], "r5.1");
        // A structure that cannot be read binds nothing and refuses nothing.
        let (bound, still) = fallback(
            &Value::Null,
            Selection::Default,
            vec![claim(stable)],
            |c: &mut Claim| &mut c.text,
            |c, r| c.bound = Some(r),
            "not_found",
            "ambiguous",
        );
        assert!(bound.is_empty());
        assert_eq!(still[0].1, "not_found");
    }

    #[test]
    fn the_relation_field_takes_an_id_or_a_reference_and_only_relations() {
        let stable = "Keep the API stable.";
        for id in [
            "r1.1".to_owned(),
            reference(stable, 12),
            reference(stable, 64),
        ] {
            let (bound, still) = by_relation(&id);
            assert!(still.is_empty(), "{id}");
            assert_eq!(bound[0].text, stable);
            assert_eq!(bound[0].bound.as_ref().unwrap()["id"], "r1.1", "{id}");
        }
        for (id, reason) in [
            ("r9.1".to_owned(), "relation_not_found"),
            ("r4.1".to_owned(), "relation_not_found"),
            (reference("Never said.", 12), "relation_not_found"),
            (reference("No longer wanted.", 12), "relation_not_found"),
            ("sha256:zz".to_owned(), "relation_not_found"),
            (reference("Twice said.", 12), "ambiguous"),
        ] {
            let (bound, still) = by_relation(&id);
            assert!(bound.is_empty(), "{id}");
            assert_eq!(still[0].1, reason, "{id}");
            assert_eq!(still[0].0.text, format!("relation {id}"));
        }
    }

    #[test]
    fn the_relation_field_is_an_id_or_a_reference_of_12_to_64_hex_digits() {
        let item = |v: Value| -> Map<String, Value> { v.as_object().unwrap().clone() };
        let full = reference("Keep the API stable.", 64);
        assert_eq!(full.len(), 71);
        for relation in ["r1.1", full.as_str(), &full[..19]] {
            assert_eq!(
                text_or_relation(&item(json!({"relation": relation})), "backed_by").unwrap(),
                (String::new(), Some(relation.to_owned()))
            );
        }
        let longer = format!("{full}0");
        let padded = "r".repeat(33);
        for relation in [
            longer.as_str(),
            padded.as_str(),
            "sha256:not-a-digest-and-longer-than-an-id",
        ] {
            assert_eq!(
                text_or_relation(&item(json!({"relation": relation})), "backed_by").unwrap_err(),
                "field_invalid:backed_by",
                "{relation}"
            );
        }
        assert_eq!(
            text_or_relation(&item(json!({"text": "t", "relation": "r1.1"})), "backed_by")
                .unwrap_err(),
            "field_invalid:backed_by"
        );
        assert_eq!(
            digest_ref("sha256:ABCDEF012345"),
            Some("abcdef012345".into())
        );
        assert_eq!(digest_ref("sha256:abcdef01234"), None);
        assert_eq!(digest_ref("abcdef012345"), None);
    }
}

#[cfg(test)]
mod interpretation_tests {
    use super::interpretations::{bind, split, Interpretation};
    use serde_json::{json, Map, Value};

    fn input(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn split_takes_bounded_claims_and_refuses_the_rest() {
        let (rest, items, _) = split(input(json!({"stage_note": "s", "interpretations": [
            {"text": "keep the api", "reading": "public names unchanged", "unspecified": [{"point": "deprecation window", "choice": "none"}]}]})))
        .unwrap();
        assert!(rest.get("interpretations").is_none() && rest.contains_key("stage_note"));
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].unspecified,
            vec![("deprecation window".to_owned(), "none".to_owned(), None)]
        );
        let (_, kinds, _) = split(input(
            json!({"interpretations": [{"text": "t", "reading": "r", "unspecified": [
            {"point": "head format", "choice": "kept the visible test", "kind": "conflict"},
            {"point": "word boundary", "choice": "substring", "kind": "unchecked"},
            {"point": "p", "choice": "c", "kind": "choice"}]}]}),
        ))
        .unwrap();
        assert_eq!(kinds[0].unspecified[0].2.as_deref(), Some("conflict"));
        assert_eq!(kinds[0].unspecified[1].2.as_deref(), Some("unchecked"));
        assert_eq!(kinds[0].unspecified[2].2, None);
        assert_eq!(split(input(json!({"interpretations": [{"text": "t", "reading": "r", "unspecified": [{"point": "p", "choice": "c", "kind": "other"}]}]}))).map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default()).unwrap_or_else(|e| e), "field_invalid:interpretations.unspecified");
        let long = "x".repeat(2001);
        assert_eq!(
            split(input(
                json!({"interpretations": [{"text": "t", "reading": long}]})
            ))
            .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
            .unwrap_or_else(|e| e),
            "field_too_long:interpretations.reading"
        );
        assert_eq!(
            split(input(
                json!({"interpretations": [{"text": "t", "reading": "r", "extra": 1}]})
            ))
            .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
            .unwrap_or_else(|e| e),
            "field_invalid:interpretations"
        );
        assert_eq!(
            split(input(json!({"interpretations": [{"text": "t"}]})))
                .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
                .unwrap_or_else(|e| e),
            "field_invalid:interpretations.reading"
        );
        assert_eq!(split(input(json!({"interpretations": [{"text": "t", "reading": "r", "unspecified": [{"point": "p"}]}]}))).map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default()).unwrap_or_else(|e| e), "field_invalid:interpretations.unspecified");
        let many: Vec<Value> = (0..11)
            .map(|i| json!({"point": format!("p{i}"), "choice": "c"}))
            .collect();
        assert_eq!(
            split(input(
                json!({"interpretations": [{"text": "t", "reading": "r", "unspecified": many}]})
            ))
            .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
            .unwrap_or_else(|e| e),
            "field_too_long:interpretations.unspecified"
        );
    }

    #[test]
    fn bind_needs_exactly_one_requirement_with_that_text() {
        let fields = json!({"constraints": {"state": "known", "value": ["keep the api", "dup"]}, "unresolved": ["dup", "ship pager"]});
        let item = |t: &str| Interpretation {
            input_index: 0,
            text: t.into(),
            reading: "r".into(),
            unspecified: vec![],
            relation: None,
            relation_ref: None,
        };
        let unbound_reason = |t: &str| {
            let (bound, unbound) = bind(&fields, vec![item(t)]);
            assert!(bound.is_empty());
            unbound[0].1.clone()
        };
        let (bound, unbound) = bind(&fields, vec![item("keep the api"), item("ship pager")]);
        assert!(bound.len() == 2 && unbound.is_empty());
        // a stable reference (sha256 prefix of the requirement text) binds and records the text
        let r = crate::memory_save::obligation_sources::text_digest("ship pager");
        let (bound, _) = bind(&fields, vec![item(&r[..19])]);
        assert_eq!(bound[0].text, "ship pager");
        assert_eq!(
            unbound_reason("sha256:00000000000000"),
            "interpretation_item_not_found"
        );
        assert_eq!(
            unbound_reason("sha256:abc"),
            "interpretation_item_not_found"
        );
        assert_eq!(unbound_reason("nope"), "interpretation_item_not_found");
        assert_eq!(unbound_reason("dup"), "interpretation_ambiguous");
        // one unbound item does not unbind the others
        let (bound, unbound) = bind(&fields, vec![item("nope"), item("ship pager")]);
        assert_eq!((bound.len(), unbound.len()), (1, 1));
        assert_eq!(unbound[0].0.text, "nope");
    }
}

#[cfg(test)]
mod requirement_backing_tests {
    use super::requirement_backing::{bind, Backing};
    use serde_json::json;

    fn by(text: &str) -> Backing {
        Backing {
            input_index: 0,
            text: text.into(),
            check: Some("unit".into()),
            run: None,
            criterion: None,
            unchanged: None,
            relation: None,
            relation_ref: None,
        }
    }

    #[test]
    fn backing_accepts_a_criterion_alone_and_bounds_it() {
        let temp =
            std::env::temp_dir().join(format!("cord-backing-criterion-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let input = |v: serde_json::Value| v.as_object().unwrap().clone();
        let (_, b, _) = super::requirement_backing::split(&temp, &temp, input(serde_json::json!({"backed_by": [{"text": "keep the api", "criterion": "public names unchanged"}]}))).unwrap();
        assert_eq!(b[0].criterion.as_deref(), Some("public names unchanged"));
        assert!(b[0].check.is_none() && b[0].run.is_none());
        assert_eq!(
            super::requirement_backing::split(
                &temp,
                &temp,
                input(serde_json::json!({"backed_by": [{"text": "keep the api"}]}))
            )
            .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
            .unwrap_or_else(|e| e),
            "field_invalid:backed_by"
        );
        assert_eq!(
            super::requirement_backing::split(
                &temp,
                &temp,
                input(
                    serde_json::json!({"backed_by": [{"text": "t", "criterion": "x".repeat(2001)}]})
                )
            )
            .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
            .unwrap_or_else(|e| e),
            "field_too_long:backed_by.criterion"
        );
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn paths_backing_is_bounded_relative_and_exclusive() {
        let temp = std::env::temp_dir().join(format!("cord-backing-paths-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let split = |v: serde_json::Value| {
            super::requirement_backing::split(&temp, &temp, v.as_object().unwrap().clone())
        };
        let (_, b, _) = split(json!({"backed_by": [{"text": "no test edits", "paths": {"unchanged": ["tests/**", "conftest.py"]}}]})).unwrap();
        assert_eq!(
            b[0].unchanged.as_deref(),
            Some(&["tests/**".to_owned(), "conftest.py".to_owned()][..])
        );
        for bad in [
            json!({"unchanged": []}),
            json!({"unchanged": ["../up"]}),
            json!({"unchanged": ["/abs"]}),
            json!({"unchanged": ["a/./b"]}),
            json!({"unchanged": ["x".repeat(201)]}),
            json!({"changed": ["a"]}),
            json!({"unchanged": ["a"], "extra": 1}),
        ] {
            assert_eq!(
                split(json!({"backed_by": [{"text": "t", "paths": bad}]}))
                    .map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default())
                    .unwrap_or_else(|e| e),
                "field_invalid:backed_by.paths"
            );
        }
        assert_eq!(
            split(json!({"backed_by": [{"text": "t", "check": "unit", "paths": {"unchanged": ["a"]}}]})).map(|(_, _, r)| r.first().map(|x| x.1.clone()).unwrap_or_default()).unwrap_or_else(|e| e),
            "field_invalid:backed_by"
        );
        std::fs::remove_dir_all(&temp).unwrap();
    }

    #[test]
    fn bind_needs_exactly_one_constraint_or_open_obligation() {
        let fields = json!({"constraints": {"state": "known", "value": ["keep api", "dup"]},
                            "unresolved": ["ship", "dup"]});
        let (bound, unbound) = bind(&fields, vec![by("keep api"), by("ship")]);
        assert!(bound.len() == 2 && unbound.is_empty());
        let (bound, unbound) = bind(&fields, vec![by("missing"), by("dup"), by("ship")]);
        assert_eq!(bound.len(), 1);
        assert_eq!(unbound[0].1, "backed_by_item_not_found");
        assert_eq!(unbound[1].1, "backed_by_ambiguous");
    }
}

#[cfg(test)]
mod obligation_source_tests {
    use super::obligation_sources::{bind, text_digest, Declared};
    use serde_json::json;

    fn declared(text: &str) -> Declared {
        Declared {
            text: text.into(),
            session: "s".into(),
            sha256: format!("sha256:{}", "a".repeat(64)),
        }
    }

    #[test]
    fn text_digest_uses_the_stored_normalisation_and_is_case_sensitive() {
        assert_eq!(
            text_digest("fix  the\tpager"),
            text_digest(" fix the pager ")
        );
        assert_ne!(text_digest("fix the pager"), text_digest("Fix the pager"));
    }

    #[test]
    fn bind_requires_exactly_one_open_item_with_that_text() {
        let fields = json!({"unresolved": {"state": "known", "value": ["a", "b", "b"]}});
        assert!(bind(&fields, vec![declared("a")]).is_ok());
        assert_eq!(
            bind(&fields, vec![declared("c")]).unwrap_err(),
            "unresolved_item_not_found"
        );
        assert_eq!(
            bind(&fields, vec![declared("b")]).unwrap_err(),
            "unresolved_source_ambiguous"
        );
        assert!(bind(&fields, vec![]).unwrap().is_empty());
    }
}
