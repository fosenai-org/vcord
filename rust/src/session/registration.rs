//! Cold registration qualification. Originals stay in their existing journals;
//! the captured view is neither an authorization cache nor a writable registry.
use super::*;
use crate::task_structure::TaskIdentity;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const CHANGED: &str = "task_registration_sessions_changed";

#[derive(Debug)]
pub(crate) struct Sources {
    coverage: Vec<(PathBuf, bool, Value)>,
    /// The sessions root and the names in it when the sources were read.
    members: (PathBuf, Value),
    pub read_bytes: u64,
    pub prompts: usize,
    pub confirmations: usize,
    pub workers: Vec<Value>,
    /// Relations kept as history without the user's authority: set by words
    /// of unknown origin and ended by the user's own lift, or set by words
    /// that cannot be told apart among several identical records.
    pub ended_unproven: BTreeSet<String>,
    /// `{identity, members}` when this reading kept relations whose setting
    /// words cannot be told apart: the plan binds exactly these.
    pub unplaced_history: Option<Value>,
}

fn stamp(path: &Path, directory: bool) -> Result<Value, String> {
    let exists = if directory {
        checked_directory(path, "registration directory")?
    } else {
        ensure_regular_or_missing(path, "registration source")?
    };
    if exists.is_none() {
        return Ok(Value::Null);
    }
    journal::stamp(&open_read_no_follow(path, "registration coverage")?)
}

/// How many entries of the sessions root one listing may look at.
const MEMBER_LIMIT: usize = 16384;

/// A charge that refuses after `limit` entries, with the source budget's own
/// refusal.
fn within(limit: usize) -> impl Fn() -> Result<(), String> {
    let left = Cell::new(limit);
    move || {
        let next = left
            .get()
            .checked_sub(1)
            .ok_or("structure_source_incomplete:entry_limit")?;
        left.set(next);
        Ok(())
    }
}

/// The session directories in the sessions root, by name and sorted, from one
/// bounded enumeration. This one list is both what a registration reads and
/// what its recheck compares, so the two cannot differ. A directory's stamp
/// cannot show an entry added or renamed within one clock tick (its length
/// need not change), and a session added that way can carry words that make a
/// located source ambiguous: membership is compared by name, not inferred
/// from the stamp.
///
/// Only what can be a session counts: a directory other than the index. A
/// file in the root, or the index being created, is not a session and changes
/// nothing here. `charge` is called once per entry looked at, whatever it is.
fn members(root: &Path, charge: &dyn Fn() -> Result<(), String>) -> Result<Value, String> {
    if checked_directory(root, "registration directory")?.is_none() {
        return Ok(Value::Null);
    }
    let entries = fs::read_dir(root)
        .map_err(|error| format!("cannot list sessions root {}: {error}", root.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        charge()?;
        let entry = entry.map_err(|error| {
            format!(
                "cannot read an entry in sessions root {}: {error}",
                root.display()
            )
        })?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("session directory name is not UTF-8: {}", root.display()))?;
        if name == ".active-index" {
            continue;
        }
        let kind = entry.file_type().map_err(|error| {
            format!(
                "cannot inspect session directory {}: {error}",
                entry.path().display()
            )
        })?;
        if kind.is_symlink() {
            return Err(format!(
                "session directory must not be a symlink: {}",
                entry.path().display()
            ));
        }
        if kind.is_dir() {
            names.push(name);
        }
    }
    names.sort();
    Ok(json!(names))
}

thread_local! {
    static REFUSAL_PLACE: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

fn at(
    stage: &'static str,
    checkpoint: Option<&str>,
    relation: Option<&Value>,
    role: Option<&'static str>,
) {
    let mut place = json!({"stage": stage});
    // The history being read may be malformed: a value is passed on only in
    // the form Cord writes it.
    if let Some(digest) = checkpoint.filter(|d| crate::checkpoint_format::valid_digest(&json!(d))) {
        place["checkpoint"] = json!(digest);
    }
    if let Some(id) = relation
        .and_then(|r| r["id"].as_str())
        .filter(|id| written_relation_id(id))
    {
        place["relation"] = json!(id);
    }
    if let Some(role) = role {
        place["role"] = json!(role);
    }
    REFUSAL_PLACE.with(|slot| *slot.borrow_mut() = Some(place));
}

pub(crate) fn written_relation_id(id: &str) -> bool {
    let number = |n: &str| (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit());
    id.strip_prefix('r')
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(revision, index)| number(revision) && number(index))
}

fn recorded_source_kind(source: &Value) -> Option<&'static str> {
    ["user", "material", "agent"]
        .into_iter()
        .find(|kind| source["kind"] == *kind)
}

fn add_to_refusal_place(fields: Value) {
    REFUSAL_PLACE.with(|slot| {
        if let (Some(Value::Object(place)), Value::Object(fields)) =
            (slot.borrow_mut().as_mut(), fields)
        {
            place.extend(fields);
        }
    });
}

fn at_unqualified_source(source: &Value, now: &crate::prompt_source::Source) {
    add_to_refusal_place(json!({"source_now": now.to_json()}));
    if let Some(kind) = recorded_source_kind(source) {
        add_to_refusal_place(json!({"recorded_as": kind}));
    }
}

fn at_ambiguous_source(records: usize, has_place: bool) {
    add_to_refusal_place(
        json!({"records_with_this_digest": records, "source_has_place": has_place}),
    );
}

/// Taken once: `None` after a reading that qualified or before any reading.
pub(crate) fn refusal_diagnosis() -> Option<Value> {
    REFUSAL_PLACE.with(|slot| slot.borrow_mut().take())
}

#[cfg(test)]
thread_local! {
    // Runs for each session directory after its stamps are taken and before
    // it is read: the moment a source can go missing unseen. No environment
    // switch or production hook is exposed.
    static AFTER_CAPTURE: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
    // Runs once the sources are read and before they are rechecked: where a
    // source that was away can be back, with stamps a coarse clock cannot
    // tell from the ones recorded.
    static BEFORE_RECHECK: std::cell::RefCell<Option<Box<dyn Fn(&mut Sources)>>> = const { std::cell::RefCell::new(None) };
    // Runs once the sessions are listed and before any is looked at.
    static AFTER_LISTING: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

/// Records the stamp and returns it: what was there when it was taken.
fn capture(
    coverage: &mut Vec<(PathBuf, bool, Value)>,
    path: PathBuf,
    directory: bool,
) -> Result<Value, String> {
    let value = stamp(&path, directory)?;
    coverage.push((path, directory, value.clone()));
    Ok(value)
}

impl Sources {
    pub(crate) fn recheck(&self) -> Result<(), String> {
        for (path, directory, old) in &self.coverage {
            if stamp(path, *directory)? != *old {
                return Err(CHANGED.into());
            }
        }
        if members(&self.members.0, &within(MEMBER_LIMIT))? != self.members.1 {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    /// `chain` and `task` come from the store's complete verified primary
    /// inspection. Do not reselect a default or populate its generation cache.
    pub(crate) fn read(
        prefix: &Path,
        workspace: &str,
        work: Option<&str>,
        task: &TaskIdentity,
        chain: &[(String, Value)],
        limit: u64,
    ) -> Result<Self, String> {
        at("session_records", None, None, None);
        ensure_file_store(prefix)?;
        let budget = SourceBudget {
            remaining: Cell::new(limit),
            entries: Cell::new(16384),
        };
        let mut coverage = Vec::new();
        let root = sessions_root(prefix);
        capture(&mut coverage, root.clone(), true)?;
        // One enumeration, charged to the request's budget, names the
        // sessions that are read below and that the recheck compares.
        let listed = members(&root, &|| {
            query_budget::entry()?;
            budget.entry()
        })?;
        #[cfg(test)]
        AFTER_LISTING.with(|slot| {
            if let Some(hook) = slot.borrow().as_ref() {
                hook(&root);
            }
        });
        let mut dirs = Vec::new();
        for name in listed.as_array().into_iter().flatten() {
            let name = name.as_str().unwrap_or_default();
            let path = root.join(name);
            // Listed as a directory a moment ago: one that is gone or is no
            // longer one changed while it was being read.
            if !checked_metadata(&path, "session directory")?.is_some_and(|m| m.is_dir()) {
                return Err(CHANGED.into());
            }
            crate::timing::count("session.dirs_enumerated", 1);
            dirs.push((name.to_owned(), path));
        }
        let members = (root, listed);
        let mut words = TaskWords::new(prefix, workspace, work);
        words.stable = Some(Some(task.work_id.clone()));
        let mut prompts: BTreeMap<String, Vec<(String, u64, Value)>> = BTreeMap::new();
        let mut streams = BTreeMap::new();
        let mut workers = Vec::new();
        for (sid, directory) in dirs {
            capture(&mut coverage, directory.clone(), true)?;
            let had_meta = !capture(&mut coverage, directory.join("meta.json"), false)?.is_null();
            // The journal stamp's third field is its length: a journal with
            // content is where a session without metadata recovers it from.
            let had_journal = capture(&mut coverage, directory.join("events.jsonl"), false)?[2]
                .as_u64()
                .is_some_and(|length| length > 0);
            capture(&mut coverage, directory.join(".source-origin-v1"), false)?;
            #[cfg(test)]
            AFTER_CAPTURE.with(|slot| {
                if let Some(hook) = slot.borrow().as_ref() {
                    hook(&directory);
                }
            });
            let Some(meta) = read_meta_within(&directory, false, Some(&budget))? else {
                // No metadata can be recovered now. A directory that never
                // had any (no metadata, no journal or an empty one) is not a
                // session and is skipped. One that had metadata or a journal
                // with content when its stamps were taken lost it while it
                // was read; back under the same name with the same stamps,
                // the recheck would not see that it was never read. Each of
                // the two decides alone for some older record: one that
                // recovers its metadata from its journal has no metadata
                // file, and one whose metadata carries no cursor can have an
                // empty journal.
                if had_meta || had_journal {
                    return Err(CHANGED.into());
                }
                continue;
            };
            if meta.get("workspace").and_then(Value::as_str) != Some(workspace)
                || is_report_scope(&meta)
            {
                continue;
            }
            let events = read_events_numbered_within(&directory, true, true, Some(&budget))?;
            if crate::verification_events::is_unassigned_source(&meta) {
                let rows: Vec<_> = events.into_iter().map(|(_, ev)| ev).collect();
                if let Some(worker) = crate::verification_continuation::registration_reference(
                    &sid,
                    &rows,
                    workspace,
                    &task.work_id,
                )? {
                    workers.push(worker);
                }
                continue;
            }
            for (line, event) in &events {
                if words.owns(event) {
                    if let Some(sha) = event["sha256"].as_str() {
                        prompts.entry(sha.into()).or_default().push((
                            sid.clone(),
                            *line,
                            event.clone(),
                        ));
                    }
                }
            }
            streams.insert(sid, events);
        }
        let mut consumed = BTreeMap::new();
        let mut checked = BTreeSet::new();
        // What qualified only as the words that set one relation.
        let mut set_alone: BTreeSet<(String, String)> = BTreeSet::new();
        let mut ended_unproven = BTreeSet::new();
        // Kept only once the whole reading qualifies.
        let mut unplaced_members: BTreeSet<Unplaced> = BTreeSet::new();
        let mut based = BTreeSet::new();
        let capsules: BTreeMap<_, _> = chain.iter().map(|(d, c)| (d.as_str(), c)).collect();
        for (digest, capsule) in chain {
            let structure = &capsule["structure"];
            for relation in structure["relations"].as_array().into_iter().flatten() {
                at("relation_record", Some(digest), Some(relation), None);
                if !matches!(
                    relation["source"]["kind"].as_str(),
                    Some("user" | "material" | "agent")
                ) {
                    return Err("task_registration_source_invalid".into());
                }
                if relation["interpretation"] == "user_confirmed"
                    && !relation["confirmed"].is_object()
                {
                    return Err("task_registration_confirmation_invalid".into());
                }
                let is_settled = crate::task_structure::settled(relation);
                let mut refs = vec![
                    ("set", &relation["source"]),
                    ("revoked", &relation["revoked"]["source"]),
                    ("revoke_proposed", &relation["revoke_proposed"]["source"]),
                ];
                if is_settled {
                    refs.push(("settled", &relation["inapplicable_reason"]["source"]));
                }
                refs.extend(
                    relation["depends_on"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|e| ("dependency_reviewed", &e["reviewed"]["source"])),
                );
                for (role, source) in refs {
                    at("relation_source", Some(digest), Some(relation), Some(role));
                    if matches!(source["kind"].as_str(), Some("user" | "material"))
                        && !source["prompt_sha256"].is_string()
                    {
                        return Err("task_registration_source_invalid".into());
                    }
                    if !source["prompt_sha256"].is_string() {
                        continue;
                    }
                    let key = source.to_string();
                    let id = relation["id"].as_str().unwrap_or_default();
                    let setting = role == "set";
                    let own = (id.to_owned(), key.clone());
                    if checked.contains(&key) || (setting && set_alone.contains(&own)) {
                        continue;
                    }
                    let (_, _, event) = match locate(&prompts, source) {
                        Err(reason) if setting && reason == AMBIGUOUS => {
                            let Some(member) = Life::of(chain, &capsules, id).and_then(|life| {
                                life.ended_with_unplaced_words(&prompts, id, source)
                            }) else {
                                at("relation_source", Some(digest), Some(relation), Some(role));
                                locate(&prompts, source)?;
                                return Err(reason);
                            };
                            unplaced_members.insert(member);
                            set_alone.insert(own);
                            continue;
                        }
                        located => located?,
                    };
                    let verdict = crate::prompt_source::of_event(event);
                    if verdict.complete && (source["kind"] != "user" || verdict.authorizes()) {
                        checked.insert(key);
                        continue;
                    }
                    if setting
                        && Life::of(chain, &capsules, id)
                            .is_some_and(|life| life.ended_by_the_users_lift(&prompts, id, source))
                    {
                        ended_unproven.insert(id.to_owned());
                        set_alone.insert(own);
                        continue;
                    }
                    at("relation_source", Some(digest), Some(relation), Some(role));
                    at_unqualified_source(source, &verdict);
                    return Err("task_registration_source_unverifiable".into());
                }
                // SR-6b-2b: the instruction a settlement names as its basis
                // is this task's located original, complete and the user's
                // own, and holds the words quoted from it. Checked for a mark
                // this task proposed and for a requirement it settled.
                at("settlement_basis", Some(digest), Some(relation), None);
                let own = json!({"work_id": task.work_id, "generation": task.generation});
                let mut bases = Vec::new();
                if relation["accepted"] != "revoked"
                    && relation["settle_proposed"]["instance"]["task"] == own
                {
                    bases.push(&relation["settle_proposed"]["basis"]);
                }
                if is_settled {
                    bases.push(&relation["inapplicable_reason"]["basis"]);
                }
                for basis in bases {
                    if basis["kind"] != "instruction" || !based.insert(basis.to_string()) {
                        continue;
                    }
                    let at = json!({"prompt_sha256": basis["prompt_sha256"],
                        "session": basis["session"], "line": basis["line"]});
                    let quote = basis["quote"]
                        .as_str()
                        .ok_or("task_registration_settlement_invalid")?;
                    let (_, _, ev) = locate(&prompts, &at)?;
                    let verdict = crate::prompt_source::of_event(ev);
                    if !verdict.complete || !verdict.authorizes() {
                        return Err("task_registration_source_unverifiable".into());
                    }
                    if !ev["text"].as_str().is_some_and(|text| {
                        crate::task_structure::squash(text)
                            .contains(&crate::task_structure::squash(quote))
                    }) {
                        return Err("task_registration_settlement_invalid".into());
                    }
                }
                // SR-6b-2b: a settled requirement names the words that agreed
                // to its group. They are this task's own original, said after
                // the group was shown for consent, and used for nothing else.
                if is_settled {
                    at("settlement_consent", Some(digest), Some(relation), None);
                    const INVALID: &str = "task_registration_settlement_invalid";
                    let why = &relation["inapplicable_reason"];
                    let source = &why["source"];
                    let group = why["group"].as_str().ok_or(INVALID)?;
                    if source["session"].as_str().is_none() || source["line"].as_u64().is_none() {
                        return Err(INVALID.into());
                    }
                    let (sid, line, event) = locate(&prompts, source)?;
                    if !crate::prompt_source::of_event(event).authorizes()
                        || source["work_id"] != task.work_id
                        || source.get("generation") != Some(&json!(task.generation))
                        || source["kind"] != "user"
                        || source["text_sha256"] != source["prompt_sha256"]
                        || !why["instance"].is_object()
                    {
                        return Err(INVALID.into());
                    }
                    // Every member of one group carries the same words: that
                    // is one use. Another group, or a confirmation, is not.
                    let value = (
                        String::new(),
                        group.to_owned(),
                        source["text_sha256"].clone(),
                    );
                    if consumed
                        .insert((sid.clone(), *line), value.clone())
                        .is_some_and(|old| old != value)
                    {
                        return Err("task_registration_settlement_reused".into());
                    }
                    let events = streams.get(sid).ok_or("task_registration_source_missing")?;
                    let attributed = |ev: &Value| anchor_attributed(ev, work, &task.work_id);
                    let message = event["text"]
                        .as_str()
                        .ok_or("task_registration_source_missing")?;
                    let anchored = match why["method"].as_str() {
                        Some("exact") => {
                            crate::approval::settle_command(message)
                                .is_some_and(|(t, d)| t == task.work_id && d == group)
                                && settlement_shown_in(
                                    events,
                                    *line,
                                    &why["instance"],
                                    group,
                                    attributed,
                                )
                        }
                        Some("approval") => {
                            crate::approval::is_approval(message)
                                && settlement_in(events, *line, attributed, |ev| {
                                    ev["bound_task"]
                                        .as_str()
                                        .is_none_or(|bound| bound == task.work_id)
                                })
                                .is_some_and(|p| {
                                    !p.ambiguous
                                        && p.instance.as_ref() == Some(&why["instance"])
                                        && p.identity.as_deref() == Some(group)
                                })
                        }
                        _ => false,
                    };
                    if !anchored {
                        return Err("task_registration_observation_missing".into());
                    }
                }
                at("confirmation", Some(digest), Some(relation), None);
                let Some(confirmation) = relation.get("confirmed") else {
                    continue;
                };
                let source = &confirmation["source"];
                if source["session"].as_str().is_none() || source["line"].as_u64().is_none() {
                    return Err("task_registration_confirmation_invalid".into());
                }
                let (sid, line, event) = locate(&prompts, source)?;
                // A settlement's use of words is kept under the empty id.
                let id = relation["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or("task_registration_confirmation_invalid")?;
                let identity = crate::task_structure::proposal_identity(structure, task, id)
                    .ok_or("task_registration_confirmation_invalid")?;
                let effect = crate::task_structure::confirmable_effect(relation)
                    .map_err(|_| "task_registration_confirmation_invalid")?;
                if confirmation["effect"] != serde_json::to_value(&effect).unwrap()
                    || !crate::prompt_source::of_event(event).authorizes()
                    || source["work_id"] != task.work_id
                    || source.get("generation") != Some(&json!(task.generation))
                    || source["kind"] != "user"
                    || confirmation["identity"] != identity
                    || source["text_sha256"] != source["prompt_sha256"]
                {
                    return Err("task_registration_confirmation_invalid".into());
                }
                // A repeated snapshot is the same consumption, not another
                // authorization. One source cannot confirm two identities.
                let key = (sid.clone(), *line);
                let value = (
                    id.to_owned(),
                    identity.clone(),
                    source["text_sha256"].clone(),
                );
                if consumed
                    .insert(key, value.clone())
                    .is_some_and(|old| old != value)
                {
                    return Err("task_registration_confirmation_reused".into());
                }
                let events = streams.get(sid).ok_or("task_registration_source_missing")?;
                let attributed = |ev: &Value| anchor_attributed(ev, work, &task.work_id);
                let message = event["text"]
                    .as_str()
                    .ok_or("task_registration_source_missing")?;
                let anchored = match confirmation["method"].as_str() {
                    Some("exact") => {
                        crate::approval::confirm_command(message)
                            .is_some_and(|(t, d)| t == task.work_id && d == identity)
                            && provided_in(events, *line, id, &identity, attributed, |digest| {
                                chain
                                    .iter()
                                    .find(|(d, _)| d == digest)
                                    .is_some_and(|(_, cap)| {
                                        crate::task_structure::proposal_identity(
                                            &cap["structure"],
                                            task,
                                            id,
                                        )
                                        .as_deref()
                                            == Some(&identity)
                                    })
                            })
                    }
                    Some("approval") => {
                        crate::approval::is_approval(message)
                            && !effect
                                .as_ref()
                                .is_some_and(|e| e["effect"] == "deny_edit_paths")
                            && provision_in(events, *line, attributed, |ev| {
                                ev["bound_task"]
                                    .as_str()
                                    .is_none_or(|bound| bound == task.work_id)
                            })
                            .is_some_and(|p| {
                                !p.ambiguous
                                    && p.relation.as_deref() == Some(id)
                                    && p.identity.as_deref() == Some(&identity)
                            })
                    }
                    _ => false,
                };
                if !anchored {
                    return Err("task_registration_observation_missing".into());
                }
            }
            let parent = capsule["lineage"]["parent_capsule_sha256"]
                .as_str()
                .and_then(|d| capsules.get(d).copied());
            at("settlement_display", Some(digest), None, None);
            settled_as_shown(parent, capsule, task, work, &streams)?;
        }
        let mut unplaced_history = None;
        if !unplaced_members.is_empty() {
            at("unplaced_history", None, None, None);
            let head = head(chain);
            add_to_refusal_place(json!({"members": unplaced_members.len(),
                "members_max": UNPLACED_MEMBERS_MAX, "unique_head": head.is_some()}));
            let head = head
                .filter(|_| unplaced_members.len() <= UNPLACED_MEMBERS_MAX)
                .ok_or(UNPLACED_UNAVAILABLE)?;
            ended_unproven.extend(unplaced_members.iter().map(|m| m.relation.clone()));
            let members: Vec<&str> = unplaced_members
                .iter()
                .map(|m| m.relation.as_str())
                .collect();
            unplaced_history = Some(json!({
                "identity": unplaced_identity(task, head, &unplaced_members),
                "members": members}));
        }
        at("final_recheck", None, None, None);
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut result = Self {
            coverage,
            members,
            read_bytes: limit - budget.remaining.get(),
            prompts: checked.len(),
            confirmations: consumed.values().filter(|v| !v.0.is_empty()).count(),
            workers,
            ended_unproven,
            unplaced_history,
        };
        #[cfg(test)]
        BEFORE_RECHECK.with(|slot| {
            if let Some(hook) = slot.borrow().as_ref() {
                hook(&mut result);
            }
        });
        result.recheck()?;
        refusal_diagnosis();
        Ok(result)
    }
}

/// Check a settlement once at its transition. Surviving settled members
/// must keep their facts at every subsequent edge; capacity can remove them.
fn settled_as_shown(
    parent: Option<&Value>,
    capsule: &Value,
    task: &TaskIdentity,
    work: Option<&str>,
    streams: &BTreeMap<String, Vec<(u64, Value)>>,
) -> Result<(), String> {
    use crate::task_structure::{settle_group, settled, settlement_identity, SETTLE_RULE};
    const INVALID: &str = "task_registration_settlement_invalid";
    const UNSHOWN: &str = "task_registration_observation_missing";
    let structure = &capsule["structure"];
    let inherited: BTreeMap<_, _> = parent
        .into_iter()
        .flat_map(|p| p["structure"]["relations"].as_array())
        .flatten()
        .filter(|r| settled(r))
        .filter_map(|r| Some((r["id"].as_str()?, r)))
        .collect();
    let inherited_groups: BTreeSet<_> = inherited
        .values()
        .filter_map(|r| r["inapplicable_reason"]["group"].as_str())
        .collect();
    let mut groups: BTreeMap<&str, BTreeMap<&str, &Value>> = BTreeMap::new();
    for member in structure["relations"].as_array().into_iter().flatten() {
        let Some(id) = member["id"].as_str() else {
            if settled(member) {
                return Err(INVALID.into());
            }
            continue;
        };
        if let Some(&old) = inherited.get(id) {
            // Revoking a different relation may remove a stale reason here.
            if old != member
                && (!settled(member)
                    || old["accepted"] != member["accepted"]
                    || old["inapplicable_reason"] != member["inapplicable_reason"]
                    || crate::task_structure::proposal_identity(
                        &parent.unwrap()["structure"],
                        task,
                        id,
                    ) != crate::task_structure::proposal_identity(structure, task, id))
            {
                return Err(INVALID.into());
            }
        } else if settled(member) {
            let identity = member["inapplicable_reason"]["group"]
                .as_str()
                .ok_or(INVALID)?;
            if groups
                .entry(identity)
                .or_default()
                .insert(id, member)
                .is_some()
            {
                return Err(INVALID.into());
            }
        }
    }
    for (identity, members) in groups {
        if inherited_groups.contains(identity) {
            return Err(INVALID.into());
        }
        let proposed = settle_group(&parent.ok_or(INVALID)?["structure"], task).ok_or(INVALID)?;
        let mut before_settle = Vec::with_capacity(members.len());
        let first = &members.values().next().ok_or(INVALID)?["inapplicable_reason"];
        if proposed.members.len() != members.len() || proposed.instance != first["instance"] {
            return Err(INVALID.into());
        }
        for was in proposed.members {
            let mark = was["settle_proposed"].clone();
            let done = members
                .get(was["id"].as_str().ok_or(INVALID)?)
                .ok_or(INVALID)?;
            let now = &done["inapplicable_reason"];
            if now["item"] != mark["item"]
                || now["basis"] != mark["basis"]
                || now["instance"] != first["instance"]
                || now["source"] != first["source"]
                || now["method"] != first["method"]
                || now["revision"] != structure["revision"]
            {
                return Err(INVALID.into());
            }
            // Settle leaves the hashed relation fields intact. They include
            // dependency revisions made earlier in the very same save.
            let mut member = (*done).clone();
            member
                .as_object_mut()
                .ok_or(INVALID)?
                .remove("inapplicable_reason");
            member["applicable"] = json!(true);
            member["settle_proposed"] = mark;
            before_settle.push(member);
        }
        let pending = settle_group(&json!({"relations":before_settle}), task)
            .filter(|g| g.whole)
            .ok_or(INVALID)?;
        let backed: Vec<_> = pending
            .members
            .iter()
            .filter(|m| m["settle_proposed"]["basis"]["kind"] == "backing")
            .filter_map(|m| m["id"].as_str())
            .collect();
        let digest = |values: &serde_json::Map<String, Value>| {
            settlement_identity(structure, task, &pending, SETTLE_RULE, &|id| {
                values.get(id).cloned().unwrap_or_default()
            })
        };
        if backed.is_empty() && digest(&serde_json::Map::new()).as_deref() != Some(identity) {
            return Err(INVALID.into());
        }
        let source = &first["source"];
        let line = source["line"].as_u64().ok_or(INVALID)?;
        let events = source["session"]
            .as_str()
            .and_then(|s| streams.get(s))
            .ok_or("task_registration_source_missing")?;
        let matches = |ev: &Value| -> bool {
            let ids = members.keys().copied().collect::<Vec<_>>();
            if ev["members"] != json!(ids) {
                return false;
            }
            let Some(text) = ev["text"].as_str() else {
                return false;
            };
            if ev["text_sha256"] != crate::checkpoint_format::digest(text.as_bytes()) {
                return false;
            }
            let zh = text.starts_with("**Cord 结清提议 [");
            // A display of a group resting on a recorded check carries the
            // values it rendered and hashed; without them it shows nothing
            // that can be replayed.
            let none = serde_json::Map::new();
            let values = match ev.get("backing_at_display") {
                Some(v) => match v.as_object() {
                    Some(map) => map,
                    None => return false,
                },
                None => &none,
            };
            values.len() == backed.len()
                && backed.iter().all(|id| values.contains_key(*id))
                && (backed.is_empty() || digest(values).as_deref() == Some(identity))
                // A record without a layout was written before layouts
                // were named; one this version does not know replays nothing.
                && crate::hook_runtime::settlement_block(
                    &pending,
                    &task.work_id,
                    identity,
                    &|id| values.get(id).cloned().unwrap_or_default(),
                    zh,
                    match ev.get("layout") {
                        None => 1,
                        Some(layout) => layout.as_u64().unwrap_or(0),
                    },
                )
                .as_deref()
                    == Some(text)
        };
        let attributed = |ev: &Value| anchor_attributed(ev, work, &task.work_id);
        let shown = match first["method"].as_str() {
            Some("exact") => settlement_shown_matching(
                events,
                line,
                &pending.instance,
                identity,
                attributed,
                matches,
            ),
            Some("approval") => settlement_in(events, line, attributed, |ev| {
                ev["bound_task"]
                    .as_str()
                    .is_none_or(|id| id == task.work_id)
            })
            .filter(|p| {
                !p.ambiguous
                    && p.identity.as_deref() == Some(identity)
                    && p.instance.as_ref() == Some(&pending.instance)
            })
            .and_then(|p| events.iter().find(|(at, _)| *at == p.line))
            .is_some_and(|(_, ev)| matches(ev)),
            _ => false,
        };
        if !shown {
            return Err(UNSHOWN.into());
        }
    }
    Ok(())
}

const AMBIGUOUS: &str = "task_registration_source_ambiguous";

fn unplaced(source: &Value) -> bool {
    source.get("session").is_none() && source.get("line").is_none()
}

fn valid_time(event: &Value) -> Option<&str> {
    event["ts"]
        .as_str()
        .filter(|ts| crate::task_structure::valid_source_time(ts))
}

fn relation_in<'a>(capsule: &'a Value, id: &str) -> Option<&'a Value> {
    capsule["structure"]["relations"]
        .as_array()?
        .iter()
        .find(|relation| relation["id"] == id)
}

fn same_setting(before: &Value, after: &Value, revoking: bool) -> bool {
    if ["kind", "text", "scope", "target", "paths", "since_revision"]
        .iter()
        .any(|&field| before.get(field) != after.get(field))
    {
        return false;
    }
    let (old, new) = (&before["source"], &after["source"]);
    if old == new {
        return true;
    }
    if !revoking
        || !unplaced(old)
        || !new["session"].as_str().is_some_and(|s| !s.is_empty())
        || !new["line"].as_u64().is_some_and(|n| n > 0)
    {
        return false;
    }
    let Some(mut without_place) = new.as_object().cloned() else {
        return false;
    };
    without_place.remove("session");
    without_place.remove("line");
    old.as_object() == Some(&without_place)
}

struct Life<'a> {
    born: &'a str,
    revoked: Option<Revoked<'a>>,
    confirmed: bool,
}

/// The save that revoked a relation: its digest, its structure revision and
/// the relation as that save recorded it.
#[derive(Clone, Copy)]
struct Revoked<'a> {
    save: &'a str,
    revision: &'a Value,
    relation: &'a Value,
}

impl Revoked<'_> {
    fn by_a_revoke_at_its_own_revision(&self) -> bool {
        let ended = &self.relation["revoked"];
        ended["op"] == "revoke" && self.revision.is_u64() && ended["revision"] == *self.revision
    }
}

/// An ended relation whose setting words have no place among several of the
/// user's own records of them: kept as history without the user's authority.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Unplaced {
    relation: String,
    set_sha256: String,
    first_save: String,
    revoked_by: String,
    records: Vec<(String, u64)>,
}

impl<'a> Life<'a> {
    fn of(
        chain: &'a [(String, Value)],
        capsules: &BTreeMap<&str, &'a Value>,
        id: &str,
    ) -> Option<Self> {
        if id.is_empty() {
            return None;
        }
        let (mut born, mut revoked, mut confirmed) = (None, None, false);
        for (digest, capsule) in chain {
            let Some(relation) = relation_in(capsule, id) else {
                continue;
            };
            if matches!(
                capsule["lineage"]["kind"].as_str(),
                Some("fork" | "join" | "adopt")
            ) {
                return None;
            }
            confirmed |=
                relation["confirmed"].is_object() || relation["interpretation"] == "user_confirmed";
            let before = capsule["lineage"]["parent_capsule_sha256"]
                .as_str()
                .and_then(|parent| capsules.get(parent))
                .and_then(|parent| relation_in(parent, id));
            match before {
                None if born.replace(digest.as_str()).is_some() => return None,
                None => {}
                Some(before) => {
                    if before["accepted"] == "revoked" && relation["accepted"] != "revoked" {
                        return None;
                    }
                    let revoking =
                        before["accepted"] != "revoked" && relation["accepted"] == "revoked";
                    if !same_setting(before, relation, revoking) {
                        return None;
                    }
                    let here = Revoked {
                        save: digest,
                        revision: &capsule["structure"]["revision"],
                        relation,
                    };
                    if revoking && revoked.replace(here).is_some() {
                        return None;
                    }
                }
            }
        }
        Some(Self {
            born: born?,
            revoked,
            confirmed,
        })
    }

    /// The words that set the relation are this task's one complete record
    /// of unknown origin holding the quote; the relation was never confirmed;
    /// and the save that ended it recorded a revoke by the user's own whole
    /// message naming it, said strictly after those words.
    fn ended_by_the_users_lift(
        &self,
        prompts: &BTreeMap<String, Vec<(String, u64, Value)>>,
        id: &str,
        source: &Value,
    ) -> bool {
        let Some(revoked) = self.revoked else {
            return false;
        };
        let lift = &revoked.relation["revoked"]["source"];
        let records = source["prompt_sha256"]
            .as_str()
            .and_then(|sha| prompts.get(sha));
        let Some([set]) = records.map(Vec::as_slice) else {
            return false;
        };
        let original = crate::prompt_source::of_event(&set.2);
        if self.confirmed
            || source["kind"] != "user"
            || !original.complete
            || original.class != crate::prompt_source::Class::Unknown
            || !quoted(&set.2, &source["quote"])
            || !revoked.by_a_revoke_at_its_own_revision()
            || lift["kind"] != "user"
        {
            return false;
        }
        let Ok((session, line, event)) = locate(prompts, lift) else {
            return false;
        };
        if !quoted(event, &lift["quote"]) {
            return false;
        }
        let later = if *session == set.0 {
            *line > set.1
        } else {
            valid_time(event)
                .zip(valid_time(&set.2))
                .is_some_and(|(lifted, set)| lifted > set)
        };
        later
            && crate::prompt_source::of_event(event).authorizes()
            && event["text"]
                .as_str()
                .is_some_and(|text| crate::task_structure::lifts(text, id))
    }

    /// The relation was never confirmed and a save revoked it; the words
    /// that set it carry no place and are, in every record of them this task
    /// holds, the user's own complete message holding the quote. Which
    /// record the save quoted is not known. The revoke's own source is
    /// judged where every source is.
    fn ended_with_unplaced_words(
        &self,
        prompts: &BTreeMap<String, Vec<(String, u64, Value)>>,
        id: &str,
        source: &Value,
    ) -> Option<Unplaced> {
        let revoked = self.revoked?;
        let lift = &revoked.relation["revoked"]["source"];
        let lifted_by_the_user = lift["kind"] == "user"
            && locate(prompts, lift).is_ok_and(|(_, _, event)| {
                crate::prompt_source::of_event(event).authorizes() && quoted(event, &lift["quote"])
            });
        let set_sha256 = source["prompt_sha256"].as_str()?;
        let records = prompts.get(set_sha256)?;
        let qualifies = |(_, _, event): &(String, u64, Value)| {
            crate::prompt_source::of_event(event).authorizes() && quoted(event, &source["quote"])
        };
        if self.confirmed
            || source["kind"] != "user"
            || !unplaced(source)
            || !written_relation_id(id)
            || !revoked.by_a_revoke_at_its_own_revision()
            || !lifted_by_the_user
            || records.len() < 2
            || !records.iter().all(qualifies)
        {
            return None;
        }
        let mut records: Vec<_> = records
            .iter()
            .map(|(session, line, _)| (session.clone(), *line))
            .collect();
        records.sort();
        Some(Unplaced {
            relation: id.to_owned(),
            set_sha256: set_sha256.to_owned(),
            first_save: self.born.to_owned(),
            revoked_by: revoked.save.to_owned(),
            records,
        })
    }
}

fn quoted(event: &Value, quote: &Value) -> bool {
    event["text"]
        .as_str()
        .zip(quote.as_str())
        .is_some_and(|(text, quote)| {
            let quote = crate::task_structure::squash(quote);
            !quote.is_empty() && crate::task_structure::squash(text).contains(&quote)
        })
}

const UNPLACED_UNAVAILABLE: &str = "task_registration_unplaced_history_unavailable";
/// As many relations as one registration keeps without placing their words.
pub(crate) const UNPLACED_MEMBERS_MAX: usize = 8;
const UNPLACED_RULE: &str = "registration-unplaced-history/v1";

/// The one save of the chain that no other save names as its parent.
fn head(chain: &[(String, Value)]) -> Option<&str> {
    let parents: BTreeSet<&str> = chain
        .iter()
        .filter_map(|(_, capsule)| capsule["lineage"]["parent_capsule_sha256"].as_str())
        .collect();
    let mut heads = chain
        .iter()
        .map(|(digest, _)| digest.as_str())
        .filter(|digest| !parents.contains(digest));
    heads.next().filter(|_| heads.next().is_none())
}

/// Names what is kept: this task and generation, the head being registered
/// and exactly these members with the records each could mean.
fn unplaced_identity(task: &TaskIdentity, head: &str, members: &BTreeSet<Unplaced>) -> String {
    let members: Vec<Value> = members
        .iter()
        .map(|m| {
            json!({"relation": m.relation, "set_sha256": m.set_sha256,
                "first_save": m.first_save, "revoked_by": m.revoked_by, "records": m.records})
        })
        .collect();
    let kept = json!({"rule": UNPLACED_RULE, "work_id": task.work_id,
        "generation": task.generation, "head": head, "members": members});
    crate::checkpoint_format::digest(&serde_json::to_vec(&kept).expect("JSON values serialize"))
}

/// A record a Cord display left: none of them opens a registration window,
/// and the retired registration records among them stay markers of their
/// message.
pub(crate) fn registration_window_marker(e: &Value) -> bool {
    display_record(e)
        || retired_registration_record(e)
        || matches!(
            e["kind"].as_str(),
            Some("display_unbound" | "report_delivered")
        )
        || e["notice_id"] == "report_generation_failed"
}

/// A record the retired registration display left, or the notice that
/// replaces a `Cord registration:` line now.
pub(crate) fn retired_registration_record(e: &Value) -> bool {
    matches!(
        e["kind"].as_str(),
        Some(
            "registration_display_other"
                | "registration_decision_provided"
                | "registration_decision_withheld"
        )
    )
}

pub(crate) fn refusal_next(reason: &str) -> Option<&'static str> {
    match reason {
        UNPLACED_UNAVAILABLE => Some("More than 8 ended relations have setting words that cannot be told apart among identical records, or the registered head is not unique. Registration cannot keep them as history for this head."),
        _ => None,
    }
}

fn locate<'a>(
    prompts: &'a BTreeMap<String, Vec<(String, u64, Value)>>,
    source: &Value,
) -> Result<&'a (String, u64, Value), String> {
    let sha = source["prompt_sha256"]
        .as_str()
        .ok_or("task_registration_source_missing")?;
    let positioned = source.get("session").is_some() || source.get("line").is_some();
    let place = if positioned {
        Some((
            source["session"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("task_registration_source_invalid")?,
            source["line"]
                .as_u64()
                .filter(|l| *l > 0)
                .ok_or("task_registration_source_invalid")?,
        ))
    } else {
        None
    };
    if source.get("text_sha256").is_some_and(|s| s != sha) {
        return Err("task_registration_source_invalid".into());
    }
    let mut found = prompts
        .get(sha)
        .into_iter()
        .flatten()
        .filter(|(sid, line, _)| place.is_none_or(|(s, l)| sid == s && *line == l));
    let first = found.next().ok_or("task_registration_source_missing")?;
    let others = found.count();
    if others > 0 {
        at_ambiguous_source(others + 1, positioned);
        return Err(AMBIGUOUS.into());
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::TestDirectory;

    struct Fixture {
        dir: TestDirectory,
        task: TaskIdentity,
        /// The capsules before the ones a test reads: a settlement's parent.
        before: std::cell::RefCell<Vec<Value>>,
    }
    impl Fixture {
        fn new() -> Self {
            let dir = TestDirectory::new("registration-sources");
            open(dir.path(), "s", "/workspace", "test", None, "now").unwrap();
            Self {
                dir,
                before: Default::default(),
                task: TaskIdentity {
                    work_id: format!("work-{}", "a".repeat(32)),
                    generation: Some(format!("sha256:{}", "b".repeat(64))),
                },
            }
        }
        fn event(&self, sid: &str, mut ev: Value) -> u64 {
            if self.task.generation.is_none() {
                ev["work_id"] = json!(self.task.work_id);
            }
            record(self.dir.path(), sid, &ev, "now").unwrap();
            read_events_numbered_within(
                &self.dir.path().join("sessions").join(sid),
                true,
                true,
                None,
            )
            .unwrap()
            .last()
            .unwrap()
            .0
        }
        fn prompt(&self, sid: &str, text: &str) -> Value {
            let sha = crate::checkpoint_format::digest(text.as_bytes());
            let line = self.event(
                sid,
                json!({"kind":"prompt","text":text,"sha256":sha,"task_id":self.task.work_id}),
            );
            json!({"kind":"user","quote":text,"prompt_sha256":sha,"session":sid,"line":line})
        }
        fn read(&self, caps: &[Value]) -> Result<Sources, String> {
            let before = self.before.borrow().clone();
            let chain: Vec<_> = before
                .iter()
                .chain(caps)
                .map(|c| {
                    (
                        crate::checkpoint_format::digest(&serde_json::to_vec(c).unwrap()),
                        c.clone(),
                    )
                })
                .collect();
            Sources::read(
                self.dir.path(),
                "/workspace",
                self.task
                    .generation
                    .is_none()
                    .then_some(self.task.work_id.as_str()),
                &self.task,
                &chain,
                1024 * 1024,
            )
        }
        fn proposal(&self) -> Value {
            json!({"structure":{"relations":[{"id":"r1.1","kind":"requirement","text":"Keep checks","source":{"kind":"agent"},"accepted":"proposed","paths":[]}]}})
        }
        fn confirmation(&self, method: &str, anchor: &str, interrupt: bool) -> Value {
            let mut cap = self.proposal();
            let identity =
                crate::task_structure::proposal_identity(&cap["structure"], &self.task, "r1.1")
                    .unwrap();
            let sha = crate::checkpoint_format::digest(&serde_json::to_vec(&cap).unwrap());
            let ev = match anchor {
                "display" => {
                    json!({"kind":"proposal_provided","relation":"r1.1","identity":identity})
                }
                "start" => {
                    json!({"kind":"tool","start_accepted":true,"observed_capsule_sha256":sha})
                }
                "session" => json!({"kind":"started","observed_capsule_sha256":sha}),
                _ => json!({"kind":"tool","save_accepted":true,"capsule_sha256":sha}),
            };
            self.event("s", ev);
            if interrupt {
                self.prompt("s", "An intervening message");
            }
            let text = if method == "exact" {
                crate::task_structure::confirm_command(&self.task, &identity)
            } else {
                "同意".into()
            };
            let mut source = self.prompt("s", &text);
            source["work_id"] = json!(self.task.work_id);
            source["generation"] = json!(self.task.generation);
            source["text_sha256"] = source["prompt_sha256"].clone();
            let effect =
                crate::task_structure::confirmable_effect(&cap["structure"]["relations"][0])
                    .unwrap();
            cap["structure"]["relations"][0]["confirmed"] =
                json!({"method":method,"identity":identity,"source":source,"effect":effect});
            cap["structure"]["relations"][0]["accepted"] = json!("accepted");
            cap
        }
    }
    impl Fixture {
        /// One requirement settled by `method`. `shown` is the stage and rule
        /// of the display recorded before the words, if any.
        fn settlement(&self, method: &str, shown: Option<(&str, &str)>, interrupt: bool) -> Value {
            self.settlement_of(method, shown, interrupt, 1, Value::Null)
        }
        /// `members` requirements pending as one group in a parent capsule,
        /// shown, and settled in the capsule returned. `basis` is what the
        /// first member rests on.
        fn settlement_of(
            &self,
            method: &str,
            shown: Option<(&str, &str)>,
            interrupt: bool,
            members: usize,
            basis: Value,
        ) -> Value {
            self.settlement_with_display(
                method,
                shown,
                interrupt,
                members,
                basis,
                crate::task_structure::backing_basis(None),
                false,
            )
        }
        fn settlement_with_display(
            &self,
            method: &str,
            shown: Option<(&str, &str)>,
            interrupt: bool,
            members: usize,
            basis: Value,
            state: Value,
            zh: bool,
        ) -> Value {
            let said = self.prompt("s", "Ship it once.");
            let instance = json!({"task":{"work_id":self.task.work_id,
                "generation":self.task.generation},"revision": 2, "index": 0});
            let pending: Vec<Value> = (1..=members)
                .map(|n| {
                    json!({"id":format!("r1.{n}"),"kind":"requirement","text":format!("ship {n}"),
                        "source":said,"accepted":"accepted","applicable":true,"paths":[],
                        "settle_proposed":{"instance":instance,"of":members,"reason":"done",
                            "item":format!("shipped {n}"),
                            "basis":if n == 1 { basis.clone() } else { Value::Null }}})
                })
                .collect();
            let parent = json!({"structure":{"revision":2,"relations":pending}});
            let whole =
                crate::task_structure::settle_group(&parent["structure"], &self.task).unwrap();
            assert!(whole.whole);
            let group = crate::task_structure::settlement_identity(
                &parent["structure"],
                &self.task,
                &whole,
                crate::task_structure::SETTLE_RULE,
                &|_| state.clone(),
            )
            .unwrap();
            if let Some((stage, rule)) = shown {
                let text = crate::hook_runtime::settlement_block(
                    &whole,
                    &self.task.work_id,
                    &group,
                    &|_| state.clone(),
                    zh,
                    crate::hook_runtime::SETTLEMENT_LAYOUT,
                )
                .unwrap();
                let ids: Vec<String> = (1..=members).map(|n| format!("r1.{n}")).collect();
                let mut record = json!({"kind":"settlement_provided","stage":stage,"rule":rule,
                    "instance":instance,"identity":group,"members":ids,
                    "text_sha256":crate::checkpoint_format::digest(text.as_bytes()),
                    "text":text,"message_id":"m1","turn_id":"t",
                    "layout":crate::hook_runtime::SETTLEMENT_LAYOUT});
                if basis["kind"] == "backing" {
                    record["backing_at_display"] = json!({"r1.1": state});
                }
                self.event("s", record);
            }
            if interrupt {
                self.prompt("s", "An intervening message");
            }
            let text = if method == "exact" {
                format!("confirm settlement {} {group}", self.task.work_id)
            } else {
                "approve".into()
            };
            let mut source = self.prompt("s", &text);
            source["work_id"] = json!(self.task.work_id);
            source["generation"] = json!(self.task.generation);
            source["text_sha256"] = source["prompt_sha256"].clone();
            let done: Vec<Value> = parent["structure"]["relations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    let mut r = r.clone();
                    let mark = r
                        .as_object_mut()
                        .unwrap()
                        .remove("settle_proposed")
                        .unwrap();
                    r["applicable"] = json!(false);
                    r["inapplicable_reason"] = json!({"code":"settled","reason":"done",
                        "group":group,"instance":instance,"revision":3,"method":method,
                        "item":mark["item"],"basis":mark["basis"],"source":source});
                    r
                })
                .collect();
            let at = crate::checkpoint_format::digest(&serde_json::to_vec(&parent).unwrap());
            self.before.borrow_mut().push(parent);
            json!({"lineage":{"kind":"resume","parent_capsule_sha256":at},
                "structure":{"format":"settle/v1","revision":3,"relations":done}})
        }
    }
    const CONSENT: Option<(&str, &str)> = Some(("consent", crate::task_structure::SETTLE_RULE));
    #[test]
    fn a_settlement_is_qualified_by_the_consent_shown_before_its_words() {
        for (method, interrupt, qualifies) in [
            ("approval", false, true),
            ("approval", true, false),
            ("exact", false, true),
            ("exact", true, true),
        ] {
            let f = Fixture::new();
            let cap = f.settlement(method, CONSENT, interrupt);
            let result = f.read(&[cap.clone(), cap]);
            if qualifies {
                let read = result.unwrap();
                assert_eq!(read.confirmations, 0, "{method}");
                assert_eq!(read.prompts, 2, "{method}");
            } else {
                assert_eq!(result.unwrap_err(), "task_registration_observation_missing");
            }
        }
        // Nothing shown, or what an earlier version showed as a preview.
        for method in ["approval", "exact"] {
            for shown in [
                None,
                Some(("preview", crate::task_structure::SETTLE_PREVIEW_RULE)),
                Some(("consent", crate::task_structure::SETTLE_PREVIEW_RULE)),
            ] {
                let f = Fixture::new();
                let cap = f.settlement(method, shown, false);
                assert_eq!(
                    f.read(&[cap]).unwrap_err(),
                    "task_registration_observation_missing",
                    "{method} {shown:?}"
                );
            }
        }
    }
    #[test]
    fn a_settlement_names_this_tasks_own_words_and_the_group_that_was_shown() {
        let f = Fixture::new();
        let cap = f.settlement("approval", CONSENT, false);
        f.read(&[cap.clone()]).unwrap();
        fn reason(cap: &mut Value) -> &mut Value {
            &mut cap["structure"]["relations"][0]["inapplicable_reason"]
        }
        for (field, value) in [
            ("work_id", json!(format!("work-{}", "f".repeat(32)))),
            ("generation", json!("wrong")),
            ("kind", json!("agent")),
            ("text_sha256", json!("sha256:other")),
        ] {
            let mut bad = cap.clone();
            reason(&mut bad)["source"][field] = value;
            let err = f.read(&[bad]).unwrap_err();
            assert!(
                err == "task_registration_settlement_invalid"
                    || (field == "text_sha256" && err == "task_registration_source_invalid"),
                "{field}: {err}"
            );
        }
        // Words that are not there, and words that are not the user's.
        let mut bad = cap.clone();
        reason(&mut bad)["source"]["line"] = json!(999);
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_source_missing"
        );
        let mut bad = cap.clone();
        reason(&mut bad).as_object_mut().unwrap().remove("source");
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_settlement_invalid"
        );
        // Another group, another instance, or another method than was shown.
        let mut bad = cap.clone();
        reason(&mut bad)["group"] = json!(format!("sha256:{}", "d".repeat(64)));
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_observation_missing"
        );
        let mut bad = cap.clone();
        reason(&mut bad)["instance"]["revision"] = json!(9);
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_observation_missing"
        );
        let mut bad = cap;
        reason(&mut bad)["method"] = json!("exact");
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_observation_missing"
        );
    }
    #[test]
    fn the_words_that_settled_a_group_did_nothing_else() {
        // Two members of one group carry the same words: one use.
        let f = Fixture::new();
        let mut cap = f.settlement_of("approval", CONSENT, false, 2, Value::Null);
        assert_eq!(f.read(&[cap.clone()]).unwrap().confirmations, 0);
        // The same words under another group are a second use.
        cap["structure"]["relations"][1]["inapplicable_reason"]["group"] =
            json!(format!("sha256:{}", "d".repeat(64)));
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_settlement_reused"
        );
        // Words that confirmed a proposal cannot also have settled a group.
        let f = Fixture::new();
        let mut cap = f.confirmation("approval", "display", false);
        let used = cap["structure"]["relations"][0]["confirmed"]["source"].clone();
        cap["structure"]["relations"].as_array_mut().unwrap().push(
            json!({"id":"r1.2","kind":"requirement","text":"ship once","source":{"kind":"agent"},
                "accepted":"accepted","paths":[],"applicable":false,
                "inapplicable_reason":{"code":"settled","reason":"done",
                    "group":format!("sha256:{}", "c".repeat(64)),
                    "instance":{"revision":2,"index":0},"revision":3,"method":"approval",
                    "item":"shipped","basis":null,"source":used}}),
        );
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_settlement_reused"
        );
    }
    #[test]
    fn a_settlement_rests_on_an_instruction_that_is_still_this_tasks_original() {
        let basis = |f: &Fixture, quote: &str| {
            let at = f.prompt("s", "The one-time installation finished.");
            json!({"kind":"instruction","quote":quote,"prompt_sha256":at["prompt_sha256"],
                "session":"s","line":at["line"]})
        };
        let f = Fixture::new();
        let cap = f.settlement_of(
            "approval",
            CONSENT,
            false,
            1,
            basis(&f, "installation finished"),
        );
        assert_eq!(f.read(&[cap.clone()]).unwrap().confirmations, 0);
        // The pending mark alone is held to the same instruction.
        let pending = f.before.borrow()[0].clone();
        let alone = Fixture::new();
        let mut moved = pending.clone();
        moved["structure"]["relations"][0]["settle_proposed"]["basis"]["line"] = json!(999);
        assert_eq!(
            alone.read(&[moved]).unwrap_err(),
            "task_registration_source_missing"
        );
        fn reason(cap: &mut Value) -> &mut Value {
            &mut cap["structure"]["relations"][0]["inapplicable_reason"]["basis"]
        }
        // Not where it says, not holding the words, or no longer an
        // instruction of the user's: each refuses.
        let mut bad = cap.clone();
        reason(&mut bad)["line"] = json!(999);
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_source_missing"
        );
        let mut bad = cap.clone();
        reason(&mut bad)["quote"] = json!("something never said");
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_settlement_invalid"
        );
        let f = Fixture::new();
        let said = "<task-notification>\nThe one-time installation finished.";
        let sha = crate::checkpoint_format::digest(said.as_bytes());
        let line = f.event(
            "s",
            json!({"kind":"prompt","text":said,"sha256":sha,"task_id":f.task.work_id}),
        );
        let cap = f.settlement_of(
            "approval",
            CONSENT,
            false,
            1,
            json!({"kind":"instruction","quote":"installation finished","prompt_sha256":sha,
                "session":"s","line":line}),
        );
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_source_unverifiable"
        );
    }
    #[test]
    fn what_is_settled_is_what_was_pending_and_was_shown() {
        const INVALID: &str = "task_registration_settlement_invalid";
        let f = Fixture::new();
        let cap = f.settlement_of("approval", CONSENT, false, 2, Value::Null);
        f.read(&[cap.clone()]).unwrap();
        // A repeated snapshot, and a later one that still holds the group,
        // are the same settlement: checked where it first appears.
        let mut later = cap.clone();
        later["lineage"]["parent_capsule_sha256"] = json!(crate::checkpoint_format::digest(
            &serde_json::to_vec(&cap).unwrap()
        ));
        later["structure"]["relations"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        f.read(&[cap.clone(), later.clone()]).unwrap();
        later["structure"]["relations"][0]["inapplicable_reason"]["item"] =
            json!("a different matter");
        assert_eq!(f.read(&[cap.clone(), later]).unwrap_err(), INVALID);
        // Another matter than the one pending, a member that was not
        // pending, or a member left out.
        let mut bad = cap.clone();
        bad["structure"]["relations"][0]["inapplicable_reason"]["item"] = json!("another matter");
        assert_eq!(f.read(&[bad]).unwrap_err(), INVALID);
        let mut bad = cap.clone();
        bad["structure"]["relations"][1]["id"] = json!("r1.9");
        assert_eq!(f.read(&[bad]).unwrap_err(), INVALID);
        let mut bad = cap.clone();
        bad["structure"]["relations"]
            .as_array_mut()
            .unwrap()
            .remove(1);
        assert_eq!(f.read(&[bad]).unwrap_err(), INVALID);
        // No capsule before it, or one where the group was not pending.
        let mut bad = cap.clone();
        bad["lineage"]["parent_capsule_sha256"] = json!(format!("sha256:{}", "e".repeat(64)));
        assert_eq!(f.read(&[bad]).unwrap_err(), INVALID);
        // The matter changed in the pending mark too: no longer the group
        // whose identity was shown.
        let f = Fixture::new();
        let mut cap = f.settlement_of("approval", CONSENT, false, 2, Value::Null);
        let mut parent = f.before.borrow_mut().pop().unwrap();
        parent["structure"]["relations"][0]["settle_proposed"]["item"] = json!("shipped 2");
        cap["structure"]["relations"][0]["inapplicable_reason"]["item"] = json!("shipped 2");
        cap["lineage"]["parent_capsule_sha256"] = json!(crate::checkpoint_format::digest(
            &serde_json::to_vec(&parent).unwrap()
        ));
        f.before.borrow_mut().push(parent);
        assert_eq!(f.read(&[cap]).unwrap_err(), INVALID);
    }
    #[test]
    fn a_display_is_replayed_in_the_layout_it_was_written_in() {
        let f = Fixture::new();
        let cap = f.settlement_of("approval", CONSENT, false, 2, Value::Null);
        f.read(&[cap.clone()]).unwrap();
        let journal = f.dir.path().join("sessions/s/events.jsonl");
        let original = fs::read_to_string(&journal).unwrap();
        // The same words as an earlier version wrote them: no empty lines.
        let first = |ev: &Value| {
            let text = ev["text"].as_str().unwrap();
            assert!(text.contains("\n\n"));
            text.lines()
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let change_display = |change: &dyn Fn(&mut Value)| {
            let mut lines = Vec::new();
            for line in original.lines() {
                let mut event: Value = serde_json::from_str(line).unwrap();
                if event["kind"] == "settlement_provided" {
                    change(&mut event);
                    event["text_sha256"] = json!(crate::checkpoint_format::digest(
                        event["text"].as_str().unwrap().as_bytes()
                    ));
                }
                lines.push(event.to_string());
            }
            fs::write(&journal, lines.join("\n") + "\n").unwrap();
        };
        // A record from before layouts were named is the first layout.
        change_display(&|ev| {
            ev["text"] = json!(first(ev));
            ev.as_object_mut().unwrap().remove("layout");
        });
        f.read(&[cap.clone()]).unwrap();
        change_display(&|ev| {
            ev["text"] = json!(first(ev));
            ev["layout"] = json!(1);
        });
        f.read(&[cap.clone()]).unwrap();
        // The words of one layout under the name of another, or of none,
        // and a layout this version does not know, replay nothing.
        let refused: [&dyn Fn(&mut Value); 5] = [
            &|ev| {
                ev.as_object_mut().unwrap().remove("layout");
            },
            &|ev| ev["layout"] = json!(1),
            &|ev| {
                ev["text"] = json!(first(ev));
            },
            &|ev| ev["layout"] = json!(3),
            &|ev| ev["layout"] = json!("2"),
        ];
        for change in refused {
            change_display(change);
            assert_eq!(
                f.read(&[cap.clone()]).unwrap_err(),
                "task_registration_observation_missing"
            );
        }
    }
    #[test]
    fn a_group_resting_on_a_verification_is_held_to_what_the_display_recorded() {
        let f = Fixture::new();
        let cap = f.settlement_of("approval", CONSENT, false, 2, json!({"kind":"backing"}));
        f.read(&[cap.clone()]).unwrap();
        let journal = f.dir.path().join("sessions/s/events.jsonl");
        let original = fs::read_to_string(&journal).unwrap();
        let change_display = |change: &dyn Fn(&mut Value)| {
            let mut lines = Vec::new();
            for line in original.lines() {
                let mut event: Value = serde_json::from_str(line).unwrap();
                if event["kind"] == "settlement_provided" {
                    change(&mut event);
                    event["text_sha256"] = json!(crate::checkpoint_format::digest(
                        event["text"].as_str().unwrap().as_bytes()
                    ));
                }
                lines.push(event.to_string());
            }
            fs::write(&journal, lines.join("\n") + "\n").unwrap();
        };
        let missing = crate::task_structure::backing_basis(None);
        change_display(&|ev| ev["backing_at_display"] = json!({"r1.1": missing}));
        f.read(&[cap.clone()]).unwrap();
        // A display that kept no values for its recorded check replays nothing.
        change_display(&|ev| {
            ev.as_object_mut().unwrap().remove("backing_at_display");
        });
        assert_eq!(
            f.read(&[cap.clone()]).unwrap_err(),
            "task_registration_observation_missing"
        );
        // The text recorded is the block of this group, whole: another
        // matter under a member, with the text's digest made to agree, is
        // not what was shown.
        change_display(&|ev| {
            ev["text"] = json!(ev["text"]
                .as_str()
                .unwrap()
                .replace("shipped 2", "another one"))
        });
        assert_eq!(
            f.read(&[cap.clone()]).unwrap_err(),
            "task_registration_observation_missing"
        );
        for bad in [
            json!({}),
            json!({"r1.2":missing}),
            json!({"r1.1":{"state":"current"}}),
        ] {
            change_display(&|ev| ev["backing_at_display"] = bad.clone());
            assert_eq!(
                f.read(&[cap.clone()]).unwrap_err(),
                "task_registration_observation_missing"
            );
        }
        for ids in [json!(["r1.1"]), json!(["r1.1", "r1.1"])] {
            change_display(&|ev| ev["members"] = ids.clone());
            assert_eq!(
                f.read(&[cap.clone()]).unwrap_err(),
                "task_registration_observation_missing"
            );
        }
        for (from, to) in [
            ("shipped 1", "shipped 2"),
            ("not checked): shipped 2", "not checked): another one"),
            ("none can be read", "no matching run"),
        ] {
            change_display(&|ev| {
                let body = ev["text"].as_str().unwrap();
                assert!(body.contains(from));
                ev["text"] = json!(body.replace(from, to));
            });
            assert_eq!(
                f.read(&[cap.clone()]).unwrap_err(),
                "task_registration_observation_missing"
            );
        }
        // Both original matters are still present in a correctly hashed block.
        change_display(&|ev| {
            let text = ev["text"].as_str().unwrap();
            ev["text"] = json!(text
                .replace("shipped 1", "TEMP")
                .replace("shipped 2", "shipped 1")
                .replace("TEMP", "shipped 2"));
        });
        assert_eq!(
            f.read(&[cap.clone()]).unwrap_err(),
            "task_registration_observation_missing"
        );
        // The missing-check description and the no-basis description trade
        // places. Both remain visible, but belong to the wrong members.
        change_display(&|ev| {
            let text = ev["text"].as_str().unwrap();
            let missing_check = "No basis that can be looked up: the proposal names a recorded check and none can be read now (unverifiable)";
            let no_basis = "No basis that can be looked up";
            assert!(text.contains(missing_check));
            ev["text"] = json!(text
                .replace(missing_check, "TEMP")
                .replace(no_basis, missing_check)
                .replace("TEMP", no_basis));
        });
        assert_eq!(
            f.read(&[cap.clone()]).unwrap_err(),
            "task_registration_observation_missing"
        );
        fs::write(&journal, original).unwrap();
        f.read(&[cap]).unwrap();
    }
    #[test]
    fn a_path_list_is_replayed_as_shown_only_with_its_original_member_values() {
        for zh in [false, true] {
            let f = Fixture::new();
            let state = crate::task_structure::backing_basis(Some(&json!({
                "status":"current","by":{"paths":{"unchanged":["data/one, two", "docs/**"]}}
            })));
            let cap = f.settlement_with_display(
                "exact",
                CONSENT,
                false,
                2,
                json!({"kind":"backing"}),
                state.clone(),
                zh,
            );
            let missing = "task_registration_observation_missing";
            f.read(&[cap.clone()]).unwrap();
            let journal = f.dir.path().join("sessions/s/events.jsonl");
            let raw = fs::read_to_string(&journal).unwrap();
            for (paths, expected) in [
                (json!(["data/one, two", "docs/**"]), true),
                (json!(["data/one", "two", "docs/**"]), false),
            ] {
                let mut rows = Vec::new();
                for line in raw.lines() {
                    let mut ev: Value = serde_json::from_str(line).unwrap();
                    if ev["kind"] == "settlement_provided" {
                        let mut value = state.clone();
                        value["paths"] = paths.clone();
                        ev["backing_at_display"] = json!({"r1.1":value});
                    }
                    rows.push(ev.to_string());
                }
                fs::write(&journal, rows.join("\n") + "\n").unwrap();
                let got = f.read(&[cap.clone()]);
                if expected {
                    got.unwrap();
                } else {
                    assert_eq!(got.unwrap_err(), missing);
                }
            }
        }
    }

    #[test]
    fn scoped_originals_and_historical_duplicates_are_read_without_writes() {
        let f = Fixture::new();
        let source = f.prompt("s", "Keep the API stable.");
        let cap = json!({"structure":{"relations":[{"source":source}]}});
        let before = fs::read(f.dir.path().join("sessions/s/events.jsonl")).unwrap();
        let result = f.read(&[cap.clone(), cap]).unwrap();
        assert_eq!(result.prompts, 1);
        assert!(result.read_bytes > 0);
        assert_eq!(
            fs::read(f.dir.path().join("sessions/s/events.jsonl")).unwrap(),
            before
        );
        assert!(!f.dir.path().join("workspace-checkpoints").exists());
    }
    #[test]
    fn a_refusal_says_where_the_reading_stood_and_none_of_the_words() {
        let digest_of =
            |c: &Value| crate::checkpoint_format::digest(&serde_json::to_vec(c).unwrap());
        // A source that is of unknown origin under today's rule.
        let f = Fixture::new();
        let kept = f.prompt("s", "Keep checks");
        let pasted = f.prompt(
            "s",
            "<pasted_content id=\"1\">notes</pasted_content> keep the secret plan",
        );
        let cap = json!({"structure":{"relations":[
            {"id":"r1.1","source":kept},
            {"id":"r2.1","source":pasted}]}});
        assert_eq!(
            f.read(&[cap.clone()]).unwrap_err(),
            "task_registration_source_unverifiable"
        );
        let at = refusal_diagnosis().unwrap();
        assert_eq!(at["stage"], "relation_source");
        assert_eq!(at["relation"], "r2.1");
        assert_eq!(at["role"], "set");
        assert_eq!(at["checkpoint"], digest_of(&cap));
        assert_eq!(at["recorded_as"], "user");
        assert_eq!(at["source_now"]["class"], "unknown");
        assert_eq!(at["source_now"]["complete"], true);
        // The task's own names and fixed facts: no words, no place of a record.
        let said = at.to_string();
        for absent in ["secret", "notes", "quote", "session", "line", "/workspace"] {
            assert!(!said.contains(absent), "{absent}: {said}");
        }
        // It describes one refusal, and a reading that qualifies leaves none.
        assert!(refusal_diagnosis().is_none());
        f.read(&[
            json!({"structure":{"relations":[{"id":"r1.1","source":f.prompt("s", "Another")}]}}),
        ])
        .unwrap();
        assert!(refusal_diagnosis().is_none());

        // The words that revoked a relation are another role of the same relation.
        let f = Fixture::new();
        let set = f.prompt("s", "Keep checks");
        let lifted = f.prompt("s", "<system-reminder>x</system-reminder> lift r1.1");
        let cap = json!({"structure":{"relations":[
            {"id":"r1.1","source":set,"accepted":"revoked","revoked":{"op":"revoke","source":lifted}}]}});
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_source_unverifiable"
        );
        let at = refusal_diagnosis().unwrap();
        assert_eq!(
            (at["relation"].as_str(), at["role"].as_str()),
            (Some("r1.1"), Some("revoked"))
        );

        // A source with no place whose digest several records carry: how
        // many, never where.
        let f = Fixture::new();
        let mut source = f.prompt("s", "approve");
        f.prompt("s", "approve");
        f.prompt("s", "approve");
        for key in ["session", "line"] {
            source.as_object_mut().unwrap().remove(key);
        }
        let cap = json!({"structure":{"relations":[{"id":"r3.1","source":source}]}});
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_source_ambiguous"
        );
        let at = refusal_diagnosis().unwrap();
        assert_eq!(at["stage"], "relation_source");
        assert_eq!(at["relation"], "r3.1");
        assert_eq!(at["records_with_this_digest"], 3);
        assert_eq!(at["source_has_place"], false);
        assert!(at.get("source_now").is_none());
        assert!(!at.to_string().contains("\"line\"") && !at.to_string().contains("\"session\""));

        // A history is read because it may be wrong: an id or a kind that is
        // not in the form Cord writes is left out, and the refusal stands.
        let f = Fixture::new();
        let set = f.prompt("s", "Keep checks");
        let mut lifted = f.prompt("s", "<system-reminder>x</system-reminder> lift it");
        lifted["kind"] = json!("words of the record");
        let cap = json!({"structure":{"relations":[
            {"id":"r1.1 and words of the record","source":set,"accepted":"revoked",
             "revoked":{"op":"revoke","source":lifted}}]}});
        // Such a kind is not the user's, so only completeness is asked of it.
        f.read(&[cap.clone()]).unwrap();
        let mut cut = cap.clone();
        let line = cut["structure"]["relations"][0]["revoked"]["source"]["line"]
            .as_u64()
            .unwrap();
        let journal = f.dir.path().join("sessions/s/events.jsonl");
        let lines: Vec<String> = fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .enumerate()
            .map(|(n, l)| {
                let mut event: Value = serde_json::from_str(l).unwrap();
                if n as u64 + 1 == line {
                    event["truncated"] = json!(true);
                }
                event.to_string()
            })
            .collect();
        fs::write(&journal, lines.join("\n") + "\n").unwrap();
        cut["structure"]["relations"][0]["id"] = json!("r1.1 and words of the record");
        assert_eq!(
            f.read(&[cut]).unwrap_err(),
            "task_registration_source_unverifiable"
        );
        let at = refusal_diagnosis().unwrap();
        assert_eq!(at["stage"], "relation_source");
        assert_eq!(at["role"], "revoked");
        assert_eq!(at["source_now"]["complete"], false);
        assert!(
            at.get("relation").is_none() && at.get("recorded_as").is_none(),
            "{at}"
        );
        assert!(!at.to_string().contains("words of the record"));
        for (id, ok) in [
            ("r1.1", true),
            ("r123456789.42", true),
            ("r1", false),
            ("r1.", false),
            ("r.1", false),
            ("1.1", false),
            ("r1.1 ", false),
            ("r1.1.1", false),
            ("r1234567890.1", false),
            ("r１.1", false),
        ] {
            assert_eq!(written_relation_id(id), ok, "{id}");
        }

        // A read that runs out of its allowance is not a registration
        // reason by name, and still says where the reading stood.
        let f = Fixture::new();
        let source = f.prompt("s", "Keep checks");
        let cap = json!({"structure":{"relations":[{"id":"r1.1","source":source}]}});
        let digest = digest_of(&cap);
        let short = Sources::read(
            f.dir.path(),
            "/workspace",
            Some(f.task.work_id.as_str()),
            &f.task,
            &[(digest, cap)],
            1,
        )
        .unwrap_err();
        assert!(!short.starts_with("task_registration_"), "{short}");
        assert_eq!(refusal_diagnosis().unwrap()["stage"], "session_records");

        // A refusal after the relations of a checkpoint names the stage only.
        let f = Fixture::new();
        let cap = f.settlement("approval", None, false);
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_observation_missing"
        );
        let at = refusal_diagnosis().unwrap();
        assert!(
            matches!(
                at["stage"].as_str(),
                Some("settlement_consent" | "settlement_display")
            ),
            "{at}"
        );
    }
    #[test]
    fn unscoped_duplicates_refuse_but_exact_physical_location_survives() {
        let f = Fixture::new();
        let source = f.prompt("s", "Keep checks");
        f.prompt("s", "Keep checks");
        let mut cap = json!({"structure":{"relations":[{"source":source}]}});
        f.read(&[cap.clone()]).unwrap();
        cap["structure"]["relations"][0]["source"]
            .as_object_mut()
            .unwrap()
            .remove("session");
        cap["structure"]["relations"][0]["source"]
            .as_object_mut()
            .unwrap()
            .remove("line");
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_source_ambiguous"
        );
    }
    fn digest_of(capsule: &Value) -> String {
        crate::checkpoint_format::digest(&serde_json::to_vec(capsule).unwrap())
    }
    /// Capsules oldest first, each one the child of the one before it.
    fn lineage(capsules: Vec<Value>) -> Vec<Value> {
        let mut chain: Vec<Value> = Vec::new();
        for mut capsule in capsules {
            if let Some(parent) = chain.last() {
                capsule["lineage"]["parent_capsule_sha256"] = json!(digest_of(parent));
            }
            chain.push(capsule);
        }
        chain
    }
    fn holding(relations: Value) -> Value {
        json!({"structure":{"relations":relations}})
    }

    /// The same short words several times in one session, a relation set by
    /// them without a place, and the receipt of the save that first held it.
    struct RepeatedWords {
        f: Fixture,
        chain: Vec<Value>,
    }
    impl RepeatedWords {
        fn new(earlier: usize, wording: &str) -> Self {
            let f = Fixture::new();
            let mut source = Value::Null;
            for _ in 0..earlier {
                source = f.prompt("s", wording);
            }
            let source =
                json!({"kind":"user","quote":wording,"prompt_sha256":source["prompt_sha256"]});
            let relation = json!({"id":"r25.1","kind":"requirement","text":"Agreed plan","source":source,"accepted":"accepted"});
            let chain = lineage(vec![
                holding(json!([])),
                holding(json!([relation.clone()])),
                json!({"structure":{"relations":[relation]},"later":true}),
            ]);
            Self { f, chain }
        }
        fn receipt(&self, session: &str, capsule: usize, accepted: bool, task: &str) {
            self.f.event(
                session,
                json!({"kind":"tool","save_accepted":accepted,"task_id":task,
                    "capsule_sha256":digest_of(&self.chain[capsule])}),
            );
        }
        fn read(&self) -> Result<Sources, String> {
            self.f.read(&self.chain)
        }
    }

    /// `RepeatedWords` said `times` times, then revoked by a later
    /// instruction of the user's, as an ordinary save records it. Nothing
    /// replaces the relation.
    struct EndedUnplaced {
        w: RepeatedWords,
    }
    impl EndedUnplaced {
        fn new(times: usize, wording: &str) -> Self {
            Self::revoked_by(times, wording, |w| w.f.prompt("s", "Add one more day"))
        }
        fn revoked_by(
            times: usize,
            wording: &str,
            revoke: impl Fn(&RepeatedWords) -> Value,
        ) -> Self {
            let mut w = RepeatedWords::new(times, wording);
            let revoke = revoke(&w);
            let mut revoked = w.chain[2]["structure"]["relations"][0].clone();
            revoked["accepted"] = json!("revoked");
            revoked["revoked"] = json!({"revision":2,"op":"revoke","source":revoke});
            w.chain
                .push(json!({"structure":{"revision":2,"relations":[revoked]}}));
            w.chain = lineage(std::mem::take(&mut w.chain));
            Self { w }
        }
        fn kept(&self) -> Value {
            let sources = self.w.read().unwrap();
            assert_eq!(sources.ended_unproven, BTreeSet::from(["r25.1".to_owned()]));
            let kept = sources.unplaced_history.unwrap();
            assert_eq!(kept["members"], json!(["r25.1"]));
            assert!(crate::checkpoint_format::valid_digest(&kept["identity"]));
            kept["identity"].clone()
        }
        /// The chain with `edit` applied to the save that revoked the relation.
        fn ended(mut self, edit: impl Fn(&mut Value)) -> Self {
            edit(&mut self.w.chain[3]);
            self
        }
        fn task(&self) -> String {
            self.w.f.task.work_id.clone()
        }
    }

    #[test]
    fn an_ended_relation_whose_words_have_no_place_is_kept_as_history_without_a_successor() {
        let e = EndedUnplaced::new(3, "批准");
        e.kept();
        let sources = e.w.read().unwrap();
        // Only the revoke's words qualify; the kept setting is not a source.
        assert_eq!(sources.prompts, 1);
        assert!(refusal_diagnosis().is_none());

        // Revoked by words of the user's that carry other material.
        let mut e = EndedUnplaced::new(3, "批准");
        let mut carried =
            e.w.f
                .prompt("s", "Add one more day <pasted_content>x</pasted_content>");
        carried["quote"] = json!("Add one more day");
        e.w.chain[3]["structure"]["relations"][0]["revoked"]["source"] = carried;
        assert_eq!(e.w.read().unwrap_err(), AMBIGUOUS);

        // In force, or ended by something other than a recorded revoke.
        let mut in_force = EndedUnplaced::new(3, "批准");
        in_force.w.chain.pop();
        assert_eq!(in_force.w.read().unwrap_err(), AMBIGUOUS);
        for (field, value) in [("op", json!("retract")), ("revision", json!(3))] {
            let e = EndedUnplaced::new(3, "批准")
                .ended(|save| save["structure"]["relations"][0]["revoked"][field] = value.clone());
            assert_eq!(e.w.read().unwrap_err(), AMBIGUOUS, "{field}");
        }
        // Revoked by the user's own words, which hold the recorded quote.
        for (field, value) in [
            ("kind", json!("material")),
            ("quote", json!("Add two more days")),
        ] {
            let e = EndedUnplaced::new(3, "批准").ended(|save| {
                save["structure"]["relations"][0]["revoked"]["source"][field] = value.clone()
            });
            assert_eq!(e.w.read().unwrap_err(), AMBIGUOUS, "{field}");
            let at = refusal_diagnosis().unwrap();
            assert_eq!(
                (&at["role"], &at["records_with_this_digest"]),
                (&json!("set"), &json!(3))
            );
        }
        let confirmed = EndedUnplaced::new(3, "批准")
            .ended(|save| save["structure"]["relations"][0]["confirmed"] = json!({}));
        assert_eq!(confirmed.w.read().unwrap_err(), AMBIGUOUS);
        let crossed =
            EndedUnplaced::new(3, "批准").ended(|save| save["lineage"]["kind"] = json!("join"));
        assert_eq!(crossed.w.read().unwrap_err(), AMBIGUOUS);

        // Every record of the words is the user's own and holds the quote.
        let unknown = EndedUnplaced::new(3, "Do this <pasted_content>批准</pasted_content>");
        assert_eq!(unknown.w.read().unwrap_err(), AMBIGUOUS);
        let requote = |quote: &str| {
            let mut e = EndedUnplaced::new(3, "批准");
            for save in &mut e.w.chain[1..] {
                save["structure"]["relations"][0]["source"]["quote"] = json!(quote);
            }
            e.w.chain = lineage(std::mem::take(&mut e.w.chain));
            e.w.read().map(|s| s.unplaced_history.is_some())
        };
        assert_eq!(requote("批"), Ok(true));
        assert_eq!(requote("同意"), Err(AMBIGUOUS.into()));
        assert_eq!(requote("  "), Err(AMBIGUOUS.into()));

        // A revoke whose words this task does not hold keeps nothing.
        let e = EndedUnplaced::new(3, "批准").ended(|save| {
            save["structure"]["relations"][0]["revoked"]["source"]["prompt_sha256"] =
                json!(crate::checkpoint_format::digest(b"never said"))
        });
        assert_eq!(e.w.read().unwrap_err(), AMBIGUOUS);
    }

    #[test]
    fn a_record_among_the_setting_words_that_is_not_the_users_keeps_nothing() {
        let sha = crate::checkpoint_format::digest("批准".as_bytes());
        for (kind, text, truncated) in [
            ("host_notification", "批准", false),
            ("prompt", "批准", true),
            ("prompt", "批准 ", false),
        ] {
            let e = EndedUnplaced::new(3, "批准");
            e.w.f.event(
                "s",
                json!({"kind":kind,"text":text,"sha256":sha,"truncated":truncated,
                    "task_id":e.task()}),
            );
            assert_eq!(e.w.read().unwrap_err(), AMBIGUOUS, "{kind} {truncated}");
            assert!(refusal_diagnosis().unwrap().get("members").is_none());
        }
        // One record is an ordinary located source, not kept history.
        let one = EndedUnplaced::new(1, "批准");
        let sources = one.w.read().unwrap();
        assert_eq!(sources.unplaced_history, None);
        assert!(sources.ended_unproven.is_empty());
        assert_eq!(sources.prompts, 2);
    }

    #[test]
    fn the_revoke_must_be_located_where_it_says_or_be_unique_without_a_place() {
        let unplaced = |w: &RepeatedWords| {
            let mut revoke = w.f.prompt("s", "Add one more day");
            let o = revoke.as_object_mut().unwrap();
            o.remove("session");
            o.remove("line");
            revoke
        };
        EndedUnplaced::revoked_by(3, "批准", unplaced).kept();
        type Edit = fn(&RepeatedWords) -> Value;
        let refused: [(&str, Edit); 5] = [
            ("session only", |w| {
                let mut r = w.f.prompt("s", "Add one more day");
                r.as_object_mut().unwrap().remove("line");
                r
            }),
            ("line only", |w| {
                let mut r = w.f.prompt("s", "Add one more day");
                r.as_object_mut().unwrap().remove("session");
                r
            }),
            ("another line", |w| {
                let mut r = w.f.prompt("s", "Add one more day");
                r["line"] = json!(1);
                r
            }),
            ("another session", |w| {
                let mut r = w.f.prompt("s", "Add one more day");
                r["session"] = json!("t");
                r
            }),
            ("two records and no place", |w| {
                w.f.prompt("s", "Add one more day");
                let mut r = w.f.prompt("s", "Add one more day");
                let o = r.as_object_mut().unwrap();
                o.remove("session");
                o.remove("line");
                r
            }),
        ];
        for (case, revoke) in refused {
            let e = EndedUnplaced::revoked_by(3, "批准", revoke);
            assert!(e.w.read().is_err(), "{case}");
        }
    }

    #[test]
    fn a_message_that_ends_one_relation_and_sets_another_judges_each_alone() {
        let mut e = EndedUnplaced::new(3, "批准");
        let revoke = e.w.chain[3]["structure"]["relations"][0]["revoked"]["source"].clone();
        let new = |source: Value| {
            json!({"id":"r27.1","kind":"requirement","text":"One more day","source":source,
                "accepted":"accepted"})
        };
        e.w.chain[3]["structure"]["relations"]
            .as_array_mut()
            .unwrap()
            .push(new(revoke.clone()));
        e.w.chain = lineage(std::mem::take(&mut e.w.chain));
        e.kept();

        // The new relation fails on its own: the whole reading refuses with
        // that relation's reason and lists nothing it would have kept.
        let mut e = EndedUnplaced::new(3, "批准");
        let mut missing = revoke;
        missing["prompt_sha256"] = json!(crate::checkpoint_format::digest(b"never said"));
        e.w.chain[3]["structure"]["relations"]
            .as_array_mut()
            .unwrap()
            .push(new(missing));
        e.w.chain = lineage(std::mem::take(&mut e.w.chain));
        assert_eq!(e.w.read().unwrap_err(), "task_registration_source_missing");
        let at = refusal_diagnosis().unwrap();
        assert_eq!(at["relation"], "r27.1");
        assert!(!at.to_string().contains("r25.1"), "{at}");

        // The same words setting a relation still in force stay ambiguous:
        // the kept one lends them nothing.
        let mut e = EndedUnplaced::new(3, "批准");
        let mut alive = e.w.chain[1]["structure"]["relations"][0].clone();
        alive["id"] = json!("r98.2");
        e.w.chain[3]["structure"]["relations"]
            .as_array_mut()
            .unwrap()
            .push(alive);
        e.w.chain = lineage(std::mem::take(&mut e.w.chain));
        assert_eq!(e.w.read().unwrap_err(), AMBIGUOUS);
        assert_eq!(refusal_diagnosis().unwrap()["relation"], "r98.2");
    }

    #[test]
    fn what_is_kept_names_the_head_the_members_and_their_records_and_no_command_moves_it() {
        let e = EndedUnplaced::new(3, "批准");
        let identity = e.kept();
        // Records of the retired consent, other words and the retired
        // command change nothing.
        for kind in [
            "registration_decision_provided",
            "registration_decision_withheld",
            "registration_display_plain",
            "registration_display_other",
        ] {
            e.w.f.event(
                "s",
                json!({"kind":kind,"identity":identity,"message_id":"m"}),
            );
        }
        e.w.f.event(
            "s",
            json!({"kind":"tool","registration_decision":{"identity":identity,"members":[]}}),
        );
        e.w.f.prompt("s", "some other words");
        let task = e.task();
        let id = identity.as_str().unwrap();
        e.w.f.prompt("s", &format!("保留登记历史 {task} {id}"));
        e.w.f
            .prompt("s", &format!("keep registration history {task} {id}"));
        assert_eq!(e.kept(), identity);
        // Another record of the words, or another head, is another identity.
        e.w.f.prompt("s", "批准");
        assert_ne!(e.kept(), identity);
        let mut moved = EndedUnplaced::new(3, "批准");
        let before = moved.kept();
        moved
            .w
            .chain
            .push(json!({"structure":{"revision":3,"relations":[]}}));
        moved.w.chain = lineage(std::mem::take(&mut moved.w.chain));
        assert_ne!(moved.kept(), before);
    }

    #[test]
    fn more_members_than_one_registration_keeps_or_no_single_head_keeps_nothing() {
        let w = RepeatedWords::new(2, "批准");
        let revoke = w.f.prompt("s", "Add one more day");
        let member = |n: usize, revoked: bool| {
            let mut relation = w.chain[1]["structure"]["relations"][0].clone();
            relation["id"] = json!(format!("r25.{n}"));
            if revoked {
                relation["accepted"] = json!("revoked");
                relation["revoked"] = json!({"revision":2,"op":"revoke","source":revoke});
            }
            relation
        };
        let chain = |count: usize| {
            let set: Vec<Value> = (1..=count).map(|n| member(n, false)).collect();
            let ended: Vec<Value> = (1..=count).map(|n| member(n, true)).collect();
            lineage(vec![
                holding(json!([])),
                holding(json!(set)),
                json!({"structure":{"revision":2,"relations":ended}}),
            ])
        };
        let kept = w.f.read(&chain(UNPLACED_MEMBERS_MAX)).unwrap();
        assert_eq!(
            kept.unplaced_history.unwrap()["members"]
                .as_array()
                .unwrap()
                .len(),
            UNPLACED_MEMBERS_MAX
        );
        assert_eq!(kept.ended_unproven.len(), UNPLACED_MEMBERS_MAX);
        assert_eq!(
            w.f.read(&chain(UNPLACED_MEMBERS_MAX + 1)).unwrap_err(),
            UNPLACED_UNAVAILABLE
        );
        let at = refusal_diagnosis().unwrap();
        assert_eq!(
            (&at["stage"], &at["members"], &at["unique_head"]),
            (&json!("unplaced_history"), &json!(9), &json!(true))
        );
        assert!(refusal_next(UNPLACED_UNAVAILABLE).is_some());
        let mut two_heads = chain(1);
        two_heads.push(json!({"structure":{"relations":[]},"apart":true}));
        assert_eq!(w.f.read(&two_heads).unwrap_err(), UNPLACED_UNAVAILABLE);
        assert_eq!(refusal_diagnosis().unwrap()["unique_head"], false);
    }

    #[test]
    fn a_save_receipt_does_not_place_an_unpositioned_source() {
        let own = |w: &RepeatedWords| w.f.task.work_id.clone();
        let w = RepeatedWords::new(1, "批准");
        w.receipt("s", 1, true, &own(&w));
        for _ in 0..3 {
            w.f.prompt("s", "批准");
        }
        assert_eq!(w.read().unwrap_err(), AMBIGUOUS);

        type Arrange = fn(&RepeatedWords, &str);
        let refused: [(usize, Arrange); 6] = [
            (2, |w, task| w.receipt("s", 1, true, task)),
            (1, |w, task| w.receipt("s", 2, true, task)),
            (1, |w, task| w.receipt("s", 1, false, task)),
            (1, |w, _| w.receipt("s", 1, true, "another-task")),
            (1, |_, _| {}),
            (1, |w, task| {
                w.receipt("s", 1, true, task);
                // Later in its own log than the receipt is in the other one:
                // lines of two sessions are not an order.
                open(w.f.dir.path(), "t", "/workspace", "test", None, "now").unwrap();
                for filler in 0..8 {
                    w.f.prompt("t", &format!("filler {filler}"));
                }
                w.f.prompt("t", "批准");
            }),
        ];
        for (case, (earlier, arrange)) in refused.into_iter().enumerate() {
            let w = RepeatedWords::new(earlier, "批准");
            arrange(&w, &own(&w));
            w.f.prompt("s", "批准");
            assert_eq!(w.read().unwrap_err(), AMBIGUOUS, "case {case}");
        }

        let mut w = RepeatedWords::new(1, "批准");
        w.chain[1]["lineage"]["kind"] = json!("fork");
        w.chain = lineage(std::mem::take(&mut w.chain));
        w.receipt("s", 1, true, &own(&w));
        w.f.prompt("s", "批准");
        assert_eq!(w.read().unwrap_err(), AMBIGUOUS);

        let wrapped = "<system-reminder>批准</system-reminder>";
        let w = RepeatedWords::new(1, wrapped);
        w.receipt("s", 1, true, &own(&w));
        w.f.prompt("s", wrapped);
        assert_eq!(w.read().unwrap_err(), AMBIGUOUS);
    }

    /// A relation set by words that now read as of unknown origin, then
    /// revoked by `lift`. A time given to either message is recorded with it.
    struct LiftedHistory {
        f: Fixture,
        relation: Value,
        revoked: Value,
    }
    #[derive(Clone, Copy)]
    struct Said<'a> {
        text: &'a str,
        session: &'a str,
        at: Option<&'a str>,
    }
    impl LiftedHistory {
        const WORDS: &'static str = "Do this <pasted_content>Keep checks</pasted_content>";
        const SET: Said<'static> = Said {
            text: Self::WORDS,
            session: "s",
            at: None,
        };
        const LIFT: Said<'static> = Said {
            text: "解除 r9.1",
            session: "s",
            at: None,
        };
        fn say(f: &Fixture, said: Said<'_>) -> Value {
            if said.session != "s" && !f.dir.path().join("sessions").join(said.session).exists() {
                open(
                    f.dir.path(),
                    said.session,
                    "/workspace",
                    "test",
                    None,
                    "now",
                )
                .unwrap();
            }
            let sha = crate::checkpoint_format::digest(said.text.as_bytes());
            let mut event =
                json!({"kind":"prompt","text":said.text,"sha256":sha,"task_id":f.task.work_id});
            if let Some(at) = said.at {
                event["ts"] = json!(at);
            }
            let line = f.event(said.session, event);
            json!({"kind":"user","quote":said.text,"prompt_sha256":sha,"session":said.session,"line":line})
        }
        fn new(set: Said<'_>, lift: Said<'_>, lift_first: bool) -> Self {
            let f = Fixture::new();
            let lifted = lift_first.then(|| Self::say(&f, lift));
            let set = Self::say(&f, set);
            let lifted = lifted.unwrap_or_else(|| Self::say(&f, lift));
            let relation = json!({"id":"r9.1","kind":"requirement","text":"Keep checks","source":set,"accepted":"accepted"});
            let mut revoked = relation.clone();
            revoked["accepted"] = json!("revoked");
            revoked["revoked"] = json!({"revision":2,"op":"revoke","source":lifted});
            Self {
                f,
                relation,
                revoked,
            }
        }
        fn lifted() -> Self {
            Self::new(Self::SET, Self::LIFT, false)
        }
        fn chain(&self) -> Vec<Value> {
            vec![
                holding(json!([])),
                holding(json!([self.relation])),
                json!({"structure":{"revision":2,"relations":[self.revoked]}}),
            ]
        }
        fn read(&self, chain: Vec<Value>) -> Result<Sources, String> {
            self.f.read(&lineage(chain))
        }
        /// The chain with `edit` applied to the relation in every save that holds it.
        fn with(&self, edit: impl Fn(&mut Value)) -> Vec<Value> {
            let mut chain = self.chain();
            for capsule in &mut chain[1..] {
                edit(&mut capsule["structure"]["relations"][0]);
            }
            chain
        }
    }

    const UNVERIFIABLE: &str = "task_registration_source_unverifiable";

    #[test]
    fn words_of_unknown_origin_are_kept_only_for_a_relation_the_user_then_lifted() {
        let h = LiftedHistory::lifted();
        let sources = h.read(h.chain()).unwrap();
        assert_eq!(sources.ended_unproven, BTreeSet::from(["r9.1".to_owned()]));
        // Only the lift is a qualified source; the kept words are not counted.
        assert_eq!(sources.prompts, 1);

        let mut still_in_force = h.chain();
        still_in_force.pop();
        assert_eq!(h.read(still_in_force).unwrap_err(), UNVERIFIABLE);

        let lift = |text| Said {
            text,
            ..LiftedHistory::LIFT
        };
        for (lift, first) in [
            (lift("please drop r9.1 and the rest"), false),
            (lift("解除 r9.2"), false),
            (lift("<system-reminder>解除 r9.1</system-reminder>"), false),
            (LiftedHistory::LIFT, true),
        ] {
            let h = LiftedHistory::new(LiftedHistory::SET, lift, first);
            assert_eq!(
                h.read(h.chain()).unwrap_err(),
                UNVERIFIABLE,
                "{}",
                lift.text
            );
        }

        let mut confirmed = h.chain();
        confirmed[1]["structure"]["relations"][0]["confirmed"] = json!({});
        assert_eq!(h.read(confirmed).unwrap_err(), UNVERIFIABLE);

        let mut crossed = h.chain();
        crossed[2]["lineage"]["kind"] = json!("join");
        assert_eq!(h.read(crossed).unwrap_err(), UNVERIFIABLE);

        let mut revived = h.chain();
        revived.push(holding(json!([h.relation])));
        assert_eq!(h.read(revived).unwrap_err(), UNVERIFIABLE);

        let mut as_material = h.chain();
        for capsule in &mut as_material[1..] {
            capsule["structure"]["relations"][0]["source"]["kind"] = json!("material");
        }
        assert!(h.read(as_material).unwrap().ended_unproven.is_empty());
    }

    #[test]
    fn the_save_that_ended_a_kept_relation_recorded_a_revoke_of_the_same_instance() {
        let h = LiftedHistory::lifted();
        for (field, value) in [("op", json!("retract")), ("revision", json!(3))] {
            let mut ended = h.chain();
            ended[2]["structure"]["relations"][0]["revoked"][field] = value;
            assert_eq!(h.read(ended).unwrap_err(), UNVERIFIABLE, "{field}");
        }
        for field in ["text", "kind"] {
            let mut another = h.chain();
            another[2]["structure"]["relations"][0][field] = json!("boundary");
            assert_eq!(h.read(another).unwrap_err(), UNVERIFIABLE, "{field}");
        }
        let mut requoted = h.chain();
        requoted[2]["structure"]["relations"][0]["source"]["quote"] = json!("Keep checks");
        assert_eq!(h.read(requoted).unwrap_err(), UNVERIFIABLE);
        let unquoted = h.with(|relation| relation["source"]["quote"] = json!("Skip checks"));
        assert_eq!(h.read(unquoted).unwrap_err(), UNVERIFIABLE);

        // The lift may have recorded where the words were: still one instance.
        let mut placed_later = h.chain();
        let source = placed_later[1]["structure"]["relations"][0]["source"]
            .as_object_mut()
            .unwrap();
        source.remove("session");
        source.remove("line");
        let mut early = placed_later.clone();
        early.insert(2, holding(json!([h.relation])));
        assert_eq!(h.read(early).unwrap_err(), UNVERIFIABLE);

        let mut removed = h.chain();
        removed.push(holding(json!([h.revoked])));
        removed[3]["structure"]["relations"][0]["source"] =
            placed_later[1]["structure"]["relations"][0]["source"].clone();
        assert_eq!(h.read(removed).unwrap_err(), UNVERIFIABLE);

        for field in ["scope", "target", "paths", "since_revision"] {
            let mut changed = h.chain();
            changed[2]["structure"]["relations"][0][field] = json!("changed");
            assert_eq!(h.read(changed).unwrap_err(), UNVERIFIABLE, "{field}");
        }
        assert_eq!(
            h.read(h.with(|r| r["source"]["quote"] = json!("  ")))
                .unwrap_err(),
            UNVERIFIABLE
        );
        let mut misquoted = h.chain();
        misquoted[2]["structure"]["relations"][0]["revoked"]["source"]["quote"] =
            json!("other words");
        assert_eq!(h.read(misquoted).unwrap_err(), UNVERIFIABLE);
        let mut filled_and_requoted = placed_later.clone();
        filled_and_requoted[1]["structure"]["relations"][0]["source"]["quote"] =
            json!("Keep checks");
        assert_eq!(h.read(filled_and_requoted).unwrap_err(), UNVERIFIABLE);
        let mut unrevised = h.chain();
        for holder in ["structure", "revoked"] {
            let at = if holder == "structure" {
                &mut unrevised[2]["structure"]
            } else {
                &mut unrevised[2]["structure"]["relations"][0]["revoked"]
            };
            at.as_object_mut().unwrap().remove("revision");
        }
        assert_eq!(h.read(unrevised).unwrap_err(), UNVERIFIABLE);
        let sources = h.read(placed_later).unwrap();
        assert_eq!(sources.ended_unproven, BTreeSet::from(["r9.1".to_owned()]));
    }

    #[test]
    fn kept_words_serve_one_relation_as_the_words_that_set_it_and_nothing_else() {
        let h = LiftedHistory::lifted();
        // Another relation, in either reading order and whenever it was set.
        let mut sharing = h.relation.clone();
        sharing["id"] = json!("r9.2");
        for (first, second) in [(0, 1), (1, 0)] {
            let mut chain = h.chain();
            for capsule in &mut chain[1..] {
                let mut both = vec![
                    capsule["structure"]["relations"][0].clone(),
                    sharing.clone(),
                ];
                both.swap(first, second);
                capsule["structure"]["relations"] = json!(both);
            }
            assert_eq!(h.read(chain).unwrap_err(), UNVERIFIABLE);
        }
        let mut set_again = h.chain();
        let mut again = sharing.clone();
        again["id"] = json!("r10.1");
        set_again.push(json!({"structure":{"revision":2,"relations":[h.revoked, again]}}));
        assert_eq!(h.read(set_again).unwrap_err(), UNVERIFIABLE);

        // Another role of the same relation resting on the same words.
        let words = h.relation["source"].clone();
        let pending =
            h.with(|relation| relation["revoke_proposed"] = json!({"revision":1,"source":words}));
        assert_eq!(h.read(pending).unwrap_err(), UNVERIFIABLE);
        let reviewed = h.with(|relation| {
            relation["depends_on"] = json!([{"id":"e1","reviewed":{"source":words}}])
        });
        assert_eq!(h.read(reviewed).unwrap_err(), UNVERIFIABLE);

        // A place names one record; the task must hold no other.
        h.f.prompt("s", LiftedHistory::WORDS);
        assert_eq!(h.read(h.chain()).unwrap_err(), UNVERIFIABLE);
    }

    #[test]
    fn a_lift_in_another_session_is_later_only_by_two_canonical_recorded_times() {
        let at = |said: Said<'static>, session, at| Said {
            session,
            at: Some(at),
            ..said
        };
        let read = |set_at, lift_at| {
            let h = LiftedHistory::new(
                at(LiftedHistory::SET, "s", set_at),
                at(LiftedHistory::LIFT, "t", lift_at),
                false,
            );
            h.read(h.chain())
        };
        let kept = read("2026-11-01T10:00:00Z", "2026-11-01T10:00:01Z").unwrap();
        assert_eq!(kept.ended_unproven, BTreeSet::from(["r9.1".to_owned()]));
        for (set_at, lift_at) in [
            ("2026-11-01T10:00:00Z", "2026-11-01T10:00:00Z"),
            ("2026-11-01T10:00:01Z", "2026-11-01T10:00:00Z"),
            ("2026-11-01T10:00:00Z", "2026-11-01T19:00:01+09:00"),
            ("2026-11-01T10:00:00Z", "2026-11-01T10:00:01.5Z"),
            ("", "2026-11-01T10:00:01Z"),
            ("2026-11-01T10:00:00Z", "later"),
        ] {
            assert_eq!(
                read(set_at, lift_at).unwrap_err(),
                UNVERIFIABLE,
                "{set_at} {lift_at}"
            );
        }
    }

    #[test]
    fn duplicate_unpositioned_words_stay_ambiguous_across_roles_and_relations() {
        let own = |w: &RepeatedWords| w.f.task.work_id.clone();
        let arranged = |wording| {
            let w = RepeatedWords::new(1, wording);
            w.receipt("s", 1, true, &own(&w));
            w.f.prompt("s", wording);
            w
        };
        // Another relation set by the same unplaced words, first recorded by
        // a save that has no receipt, in either reading order.
        for (first, second) in [(0, 1), (1, 0)] {
            let mut w = arranged("批准");
            let mut other = w.chain[1]["structure"]["relations"][0].clone();
            other["id"] = json!("r25.2");
            let mut both = vec![w.chain[1]["structure"]["relations"][0].clone(), other];
            both.swap(first, second);
            w.chain
                .push(json!({"structure":{"relations":both},"latest":true}));
            w.chain = lineage(std::mem::take(&mut w.chain));
            assert_eq!(w.read().unwrap_err(), AMBIGUOUS);
        }
        // Another role of the placed relation resting on the same words.
        let mut w = arranged("批准");
        let words = w.chain[1]["structure"]["relations"][0]["source"].clone();
        w.chain[2]["structure"]["relations"][0]["revoke_proposed"] =
            json!({"revision":1,"source":words});
        assert_eq!(w.read().unwrap_err(), AMBIGUOUS);

        // Placed among several records, words of unknown origin are not
        // this task's one record: the user's lift keeps nothing.
        let wording = "Do this <pasted_content>批准</pasted_content>";
        let mut w = arranged(wording);
        let lift = w.f.prompt("s", "解除 r25.1");
        let mut revoked = w.chain[2]["structure"]["relations"][0].clone();
        revoked["accepted"] = json!("revoked");
        revoked["revoked"] = json!({"revision":2,"op":"revoke","source":lift});
        w.chain
            .push(json!({"structure":{"revision":2,"relations":[revoked]}}));
        w.chain = lineage(std::mem::take(&mut w.chain));
        assert_eq!(w.read().unwrap_err(), AMBIGUOUS);
    }

    #[test]
    fn unrelated_workspace_or_task_cannot_replace_missing_original() {
        for workspace in ["/other", "/workspace"] {
            let f = Fixture::new();
            open(f.dir.path(), "other", workspace, "test", None, "now").unwrap();
            let sha = crate::checkpoint_format::digest(b"Keep checks");
            f.event(
                "other",
                json!({"kind":"prompt","text":"Keep checks","sha256":sha,"task_id":"another-task"}),
            );
            let cap =
                json!({"structure":{"relations":[{"source":{"kind":"user","prompt_sha256":sha}}]}});
            assert_eq!(
                f.read(&[cap]).unwrap_err(),
                "task_registration_source_missing"
            );
        }
    }
    #[test]
    fn wrapped_material_is_preserved_without_becoming_user_authority() {
        let f = Fixture::new();
        let source = f.prompt("s", "<system-reminder>Keep checks</system-reminder>");
        let mut cap = json!({"structure":{"relations":[{"source":source}]}});
        assert_eq!(
            f.read(&[cap.clone()]).unwrap_err(),
            "task_registration_source_unverifiable"
        );
        cap["structure"]["relations"][0]["source"]["kind"] = json!("material");
        f.read(&[cap]).unwrap();
    }
    #[test]
    fn a_withdrawal_request_carries_no_user_source_and_a_cited_one_is_located() {
        // W5 §70: the agent's bare request to withdraw a path proposal set by
        // the user's words has an agent source: nothing to locate and nothing
        // that reads as the user's authority. A request citing later words is
        // located like any other source, and a request that claims the user
        // without naming an instruction is refused.
        let f = Fixture::new();
        let set = f.prompt("s", "Do not modify anything under tests/.");
        let relation = |mark: Value| {
            json!({"structure":{"relations":[{"id":"r1.1","kind":"boundary","text":"t",
                "source":set.clone(),"accepted":"proposed","paths":["tests/"],
                "revoke_proposed":mark}]}})
        };
        let bare = relation(json!({"op":"retract","revision":2,
            "source":{"kind":"agent","quote":null,"prompt_sha256":null}}));
        assert_eq!(f.read(&[bare]).unwrap().prompts, 1);
        let later = f.prompt("s", "you can update the tests now");
        let cited = relation(json!({"revision":2,"source":later}));
        assert_eq!(f.read(&[cited]).unwrap().prompts, 2);
        let forged = relation(json!({"op":"retract","revision":2,
            "source":{"kind":"user","quote":"x","prompt_sha256":null}}));
        assert_eq!(
            f.read(&[forged]).unwrap_err(),
            "task_registration_source_invalid"
        );
    }
    #[test]
    fn tampered_original_and_malformed_locator_refuse() {
        let f = Fixture::new();
        let source = f.prompt("s", "Keep checks");
        let mut cap = json!({"structure":{"relations":[{"source":source}]}});
        cap["structure"]["relations"][0]["source"]["line"] = json!(0);
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_source_invalid"
        );
        let path = f.dir.path().join("sessions/s/events.jsonl");
        let text = fs::read_to_string(&path)
            .unwrap()
            .replace("Keep checks", "Skip checks");
        fs::write(&path, text).unwrap();
        let cap = json!({"structure":{"relations":[{"source":source}]}});
        assert_eq!(
            f.read(&[cap]).unwrap_err(),
            "task_registration_source_unverifiable"
        );
    }
    #[test]
    fn exact_confirmation_requires_accepted_observation_of_same_proposal() {
        for anchor in ["start", "save", "display", "session"] {
            let f = Fixture::new();
            let cap = f.confirmation("exact", anchor, false);
            let result = f.read(&[cap.clone(), f.proposal(), cap]);
            if anchor == "session" {
                assert_eq!(result.unwrap_err(), "task_registration_observation_missing");
            } else {
                assert_eq!(result.unwrap().confirmations, 1);
            }
        }
    }
    #[test]
    fn approval_requires_next_message_and_same_effect_and_identity() {
        for interrupt in [false, true] {
            let f = Fixture::new();
            let mut cap = f.confirmation("approval", "display", interrupt);
            let result = f.read(&[cap.clone()]);
            if interrupt {
                assert_eq!(result.unwrap_err(), "task_registration_observation_missing");
            } else {
                result.unwrap();
            }
            cap["structure"]["relations"][0]["confirmed"]["effect"] = Value::Null;
            assert_eq!(
                f.read(&[cap]).unwrap_err(),
                "task_registration_confirmation_invalid"
            );
        }
    }
    #[test]
    fn duplicate_consumption_cannot_authorize_a_different_proposal() {
        let f = Fixture::new();
        let cap = f.confirmation("approval", "display", false);
        let mut other = cap.clone();
        other["structure"]["relations"][0]["text"] = json!("Different requirement");
        let identity =
            crate::task_structure::proposal_identity(&other["structure"], &f.task, "r1.1").unwrap();
        other["structure"]["relations"][0]["confirmed"]["identity"] = json!(identity);
        assert_eq!(
            f.read(&[cap, other]).unwrap_err(),
            "task_registration_confirmation_reused"
        );
    }
    #[test]
    fn explicit_confirmation_requires_null_generation_and_complete_user_locator() {
        let mut f = Fixture::new();
        f.task.generation = None;
        let cap = f.confirmation("exact", "display", false);
        f.read(&[cap.clone()]).unwrap();
        for generation in [json!(0), json!(false), json!({}), json!("wrong")] {
            let mut bad = cap.clone();
            bad["structure"]["relations"][0]["confirmed"]["source"]["generation"] = generation;
            assert_eq!(
                f.read(&[bad]).unwrap_err(),
                "task_registration_confirmation_invalid"
            );
        }
        let mut bad = cap.clone();
        bad["structure"]["relations"][0]["confirmed"]["source"]
            .as_object_mut()
            .unwrap()
            .remove("generation");
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_confirmation_invalid"
        );
        let mut bad = cap;
        bad["structure"]["relations"][0]["confirmed"]["source"]["kind"] = json!("agent");
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_confirmation_invalid"
        );
    }
    #[test]
    fn incomplete_relation_or_confirmation_is_not_an_empty_source_set() {
        let f = Fixture::new();
        let cap = f.proposal();
        for source in [
            Value::Null,
            json!({"kind":"unknown"}),
            json!({"kind":"user"}),
        ] {
            let mut bad = cap.clone();
            bad["structure"]["relations"][0]["source"] = source;
            assert_eq!(
                f.read(&[bad]).unwrap_err(),
                "task_registration_source_invalid"
            );
        }
        let mut bad = cap;
        bad["structure"]["relations"][0]["interpretation"] = json!("user_confirmed");
        assert_eq!(
            f.read(&[bad]).unwrap_err(),
            "task_registration_confirmation_invalid"
        );
    }
    #[test]
    fn budget_and_changed_sources_fail_without_partial_qualification() {
        let f = Fixture::new();
        assert_eq!(
            Sources::read(f.dir.path(), "/workspace", None, &f.task, &[], 1).unwrap_err(),
            "structure_source_incomplete:byte_limit"
        );
        let result = f.read(&[]).unwrap();
        f.prompt("s", "New message");
        assert_eq!(result.recheck().unwrap_err(), CHANGED);
        let result = f.read(&[]).unwrap();
        open(f.dir.path(), "new", "/workspace", "test", None, "now").unwrap();
        // Seen by name, whatever the clock gave the directory's stamp.
        assert_eq!(result.recheck().unwrap_err(), CHANGED);
    }
    #[test]
    fn a_session_added_or_renamed_is_seen_when_every_stamp_is_unchanged() {
        // Model a coarse clock: after the change, the recorded stamps are
        // replaced by the current ones, so no stamp comparison can differ.
        let restamp = |sources: &mut Sources| {
            for (path, directory, old) in &mut sources.coverage {
                *old = stamp(path, *directory).unwrap();
            }
        };
        let f = Fixture::new();
        // Control: nothing changed, equal stamps and equal names pass.
        let mut same = f.read(&[]).unwrap();
        restamp(&mut same);
        same.recheck().unwrap();

        let mut added = f.read(&[]).unwrap();
        open(f.dir.path(), "added", "/workspace", "test", None, "now").unwrap();
        restamp(&mut added);
        assert_eq!(added.recheck().unwrap_err(), CHANGED);

        let mut renamed = f.read(&[]).unwrap();
        fs::rename(
            sessions_root(f.dir.path()).join("added"),
            sessions_root(f.dir.path()).join("moved"),
        )
        .unwrap();
        restamp(&mut renamed);
        assert_eq!(renamed.recheck().unwrap_err(), CHANGED);

        let mut removed = f.read(&[]).unwrap();
        fs::remove_dir_all(sessions_root(f.dir.path()).join("moved")).unwrap();
        restamp(&mut removed);
        assert_eq!(removed.recheck().unwrap_err(), CHANGED);
        // And a fresh read of the settled state passes again.
        f.read(&[]).unwrap().recheck().unwrap();
    }
    #[test]
    fn a_source_that_goes_missing_between_its_stamp_and_its_read_is_refused() {
        // Reads once. `away` runs on the named session between its stamps
        // and its read. If the read gets as far as the recheck, `back` puts
        // the session as it was and every recorded stamp is replaced by the
        // current one: a coarse clock, under which a recheck by stamp alone
        // would pass.
        let read_while = |f: &Fixture, name: &'static str, away: fn(&Path), back: fn(&Path)| {
            let root = sessions_root(f.dir.path());
            AFTER_CAPTURE.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |directory: &Path| {
                    if directory.file_name().is_some_and(|n| n == name) {
                        away(directory);
                    }
                }))
            });
            BEFORE_RECHECK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |sources: &mut Sources| {
                    back(&root.join(name));
                    for (path, directory, old) in &mut sources.coverage {
                        *old = stamp(path, *directory).unwrap();
                    }
                }))
            });
            let result = f.read(&[]);
            AFTER_CAPTURE.with(|slot| *slot.borrow_mut() = None);
            BEFORE_RECHECK.with(|slot| *slot.borrow_mut() = None);
            result
        };
        let f = Fixture::new();
        let root = sessions_root(f.dir.path());
        // Controls. A directory that never had metadata or a journal, and one
        // whose journal is empty, are not sessions: both are skipped.
        fs::create_dir(root.join("bare")).unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        fs::write(root.join("empty/events.jsonl"), b"").unwrap();
        f.read(&[]).unwrap();
        // A session without its own metadata recovers it from its journal and
        // is read.
        // (The older format: no origin marker. With the marker a missing
        // journal is refused by the journal itself.)
        open(f.dir.path(), "journal", "/workspace", "test", None, "now").unwrap();
        fs::remove_file(root.join("journal/meta.json")).unwrap();
        fs::remove_file(root.join("journal/.source-origin-v1")).unwrap();
        f.read(&[]).unwrap();

        // The same session, its journal away only while it is read and back
        // before the recheck: its metadata could not be recovered and it
        // would have been skipped unread, with nothing left for a stamp to show.
        let away_journal: fn(&Path) = |directory| {
            fs::rename(
                directory.join("events.jsonl"),
                directory.join("events.away"),
            )
            .unwrap()
        };
        let back_journal: fn(&Path) = |directory| {
            if directory.join("events.away").exists() {
                fs::rename(
                    directory.join("events.away"),
                    directory.join("events.jsonl"),
                )
                .unwrap()
            }
        };
        let lost = read_while(&f, "journal", away_journal, back_journal);
        assert_eq!(lost.unwrap_err(), CHANGED);
        back_journal(&root.join("journal"));
        f.read(&[]).unwrap();

        // An older-format session with its own metadata, both its metadata
        // and its journal away while it is read.
        open(f.dir.path(), "old", "/workspace", "test", None, "now").unwrap();
        fs::remove_file(root.join("old/.source-origin-v1")).unwrap();
        f.read(&[]).unwrap();
        let away_both: fn(&Path) = |directory| {
            for file in ["meta.json", "events.jsonl"] {
                fs::rename(directory.join(file), directory.join(format!("{file}.away"))).unwrap();
            }
        };
        let back_both: fn(&Path) = |directory| {
            for file in ["meta.json", "events.jsonl"] {
                if directory.join(format!("{file}.away")).exists() {
                    fs::rename(directory.join(format!("{file}.away")), directory.join(file))
                        .unwrap();
                }
            }
        };
        let lost = read_while(&f, "old", away_both, back_both);
        assert_eq!(lost.unwrap_err(), CHANGED);
        back_both(&root.join("old"));
        f.read(&[]).unwrap();
        // An older record whose metadata carries no cursor and whose journal
        // is empty: only the metadata seen at its stamp says it is a session.
        open(f.dir.path(), "meta-only", "/workspace", "test", None, "now").unwrap();
        fs::remove_file(root.join("meta-only/.source-origin-v1")).unwrap();
        let path = root.join("meta-only/meta.json");
        let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for key in ["_cord_cursor", "_cord_generation"] {
            meta.as_object_mut().unwrap().remove(key);
        }
        fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
        fs::write(root.join("meta-only/events.jsonl"), b"").unwrap();
        f.read(&[]).unwrap();
        let away_meta: fn(&Path) = |directory| {
            fs::rename(directory.join("meta.json"), directory.join("meta.away")).unwrap()
        };
        let back_meta: fn(&Path) = |directory| {
            if directory.join("meta.away").exists() {
                fs::rename(directory.join("meta.away"), directory.join("meta.json")).unwrap()
            }
        };
        let lost = read_while(&f, "meta-only", away_meta, back_meta);
        assert_eq!(lost.unwrap_err(), CHANGED);
        back_meta(&root.join("meta-only"));
        f.read(&[]).unwrap();

        // A session that was listed and is gone when it is looked at, back
        // under its name before the recheck.
        AFTER_LISTING.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|root: &Path| {
                fs::rename(root.join("old"), root.join("../old-away")).unwrap()
            }))
        });
        let back_listed: fn(&Path) = |directory| {
            let away = directory.parent().unwrap().join("../old-away");
            if away.exists() {
                fs::rename(away, directory).unwrap()
            }
        };
        let lost = read_while(&f, "old", |_| (), back_listed);
        AFTER_LISTING.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(lost.unwrap_err(), CHANGED);
        back_listed(&root.join("old"));
        f.read(&[]).unwrap();

        // With the origin marker the journal itself refuses a missing source;
        // either way nothing is skipped unread.
        let marked = read_while(&f, "s", away_journal, back_journal);
        assert!(marked.is_err());
        back_journal(&root.join("s"));
        f.read(&[]).unwrap();
    }
    #[test]
    fn only_what_can_be_a_session_is_a_member_and_the_listing_is_bounded() {
        let f = Fixture::new();
        let root = sessions_root(f.dir.path());
        let read = f.read(&[]).unwrap();
        // The list the recheck compares is the list of sessions that exist.
        let on_disk: Vec<String> = session_directories_within(f.dir.path(), None)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(read.members.1, json!(on_disk));
        // A file in the root and the index are not sessions: neither makes an
        // unrelated registration start over.
        fs::write(root.join(".index-invalidated"), b"x").unwrap();
        fs::create_dir_all(root.join(".active-index")).unwrap();
        assert_eq!(
            members(&root, &within(MEMBER_LIMIT)).unwrap(),
            read.members.1
        );
        // Every entry looked at is charged, a session or not, and one more
        // than the limit refuses instead of listing without bound.
        let entries = fs::read_dir(&root).unwrap().count();
        assert!(members(&root, &within(entries)).is_ok());
        assert_eq!(
            members(&root, &within(entries - 1)).unwrap_err(),
            "structure_source_incomplete:entry_limit"
        );
        // A symlink in the root is refused, as the session listing refuses it.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("s"), root.join("alias")).unwrap();
            assert!(members(&root, &within(MEMBER_LIMIT)).is_err());
            assert!(session_directories_within(f.dir.path(), None).is_err());
        }
    }
}
