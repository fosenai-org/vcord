//! History facts (`task-history/v2`): what a task's complete primary history
//! holds, kept per capsule so an authorizing change reads a bounded number of
//! small files instead of every original (`docs/contracts/task-structure-v0.md`,
//! "History facts").
//!
//! A fact is derived only from its capsule and its parent's verified fact,
//! names that parent fact by digest, and lives beside the generation facts:
//! it is written only where the generation fact exists (the original is
//! already durable and inside `memory audit-generation`), under the same
//! shared lock, and never while an audit runs or a failure is remembered.
//! Every reader falls back to the strict chain read; nothing here answers in
//! part.
use super::*;

// v2: a settled relation's consent is a consumed source. A fact of v1 was
// extracted without it and is not opened as one of this rule: the same head
// under another extraction is another result.
const RULE: &str = "task-history/v2";
pub(super) const SUB: &str = "history-v1";
/// A complete snapshot of the accumulated sets every this many change nodes.
const SNAPSHOT_EVERY: u64 = 64;
const FACT_MAX: u64 = 4096;
const CHANGE_MAX: u64 = 16 << 20;

type Key = (String, u64, String);

#[derive(Clone, Debug, PartialEq)]
struct Fact {
    head: String,
    /// Primary parent: capsule digest and the digest of its fact.
    parent: Option<(String, String)>,
    /// One jump pointer (capsule digest, fact digest, its node count): an
    /// ancestor chosen so that any ancestor is reached in O(log nodes) steps.
    jump: Option<(String, String, u64)>,
    root: String,
    nodes: u64,
    revision: u64,
    /// Every node from the root to here holds one valid selection: `work`.
    uniform: bool,
    work: Option<String>,
    changes: u64,
    /// Nearest change node (self included): capsule digest, change digest.
    last_change: Option<(String, String)>,
}

/// What one capsule contributes; the same extraction as the strict reader.
pub(super) struct Extract {
    parent: Option<String>,
    revision: u64,
    work: Option<Option<String>>,
    consumed: Vec<Key>,
    revoked: Vec<Value>,
    joins: Option<Value>,
}

#[derive(Default)]
struct Sets {
    consumed: Vec<Key>,
    revoked: Vec<Value>,
    joins: Vec<Value>,
}

/// The accumulated history of a task head, as the strict reader returns it.
pub(crate) struct Past {
    pub consumed: Vec<Key>,
    pub revoked: Vec<Value>,
}

/// Why the facts gave no answer about a capsule's place on a chain.
#[derive(Debug, PartialEq)]
pub(crate) enum Unanswered {
    /// The request's budget refused a read: the request fails with this
    /// reason; a strict read would not have a second allowance.
    OverBudget(String),
    /// The facts cannot tell: read the chain strictly.
    Unknown,
}

/// The budget of the request a fact read serves. Every fact and change file
/// is reserved at its length before its bytes are read; a reservation is
/// never returned, and a refusal is remembered so that "over budget" is not
/// taken for "the facts cannot tell".
struct Spend<'a> {
    reserve: &'a dyn Fn(u64) -> Result<(), String>,
    refused: std::cell::RefCell<Option<String>>,
}
impl<'a> Spend<'a> {
    fn new(reserve: &'a dyn Fn(u64) -> Result<(), String>) -> Self {
        Spend {
            reserve,
            refused: Default::default(),
        }
    }
    fn read(&self, path: &Path, limit: u64) -> Option<Vec<u8>> {
        if self.refused.borrow().is_some() {
            return None;
        }
        read_private_file_reserving(path, limit, &mut |length| {
            (self.reserve)(length).inspect_err(|e| *self.refused.borrow_mut() = Some(e.clone()))
        })
        .ok()
    }
    fn refused(&self) -> Option<String> {
        self.refused.borrow().clone()
    }
}

pub(super) fn extract(capsule: &Value) -> Result<Extract, String> {
    let mut consumed = Vec::new();
    let mut revoked = Vec::new();
    for relation in capsule["structure"]["relations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        consumed.extend(
            crate::task_structure::consumed_sources(relation)
                .into_iter()
                .filter_map(crate::task_structure::consumed_key),
        );
        if relation["accepted"] == "revoked" {
            revoked.push(relation.clone());
        }
    }
    let lineage = &capsule["lineage"];
    Ok(Extract {
        parent: parent(capsule)?.map(str::to_owned),
        revision: capsule["structure"]["revision"].as_u64().unwrap_or(0),
        work: Selection::from_value(capsule)
            .ok()
            .map(|s| s.id().map(str::to_owned)),
        consumed,
        revoked,
        joins: lineage["children"].is_array().then(
            || json!({"parent":lineage["parent_capsule_sha256"],"children":lineage["children"]}),
        ),
    })
}

/// Newest first, first seen wins: the order and the deduplication of the
/// strict reader (head to root, relations in capsule order; a revoked
/// relation is keyed by its id, a missing id is the empty string).
fn absorb(into: &mut Sets, consumed: &[Key], revoked: &[Value], joins: &[Value]) {
    for key in consumed {
        if !into.consumed.contains(key) {
            into.consumed.push(key.clone());
        }
    }
    for relation in revoked {
        let id = relation["id"].as_str().unwrap_or("");
        if !into
            .revoked
            .iter()
            .any(|r| r["id"].as_str().unwrap_or("") == id)
        {
            into.revoked.push(relation.clone());
        }
    }
    into.joins.extend(joins.iter().cloned());
}

fn keys_value(keys: &[Key]) -> Value {
    Value::Array(keys.iter().map(|(s, l, t)| json!([s, l, t])).collect())
}

fn keys_from(value: &Value) -> Option<Vec<Key>> {
    value
        .as_array()?
        .iter()
        .map(|k| {
            Some((
                k[0].as_str()?.to_owned(),
                k[1].as_u64()?,
                k[2].as_str()?.to_owned(),
            ))
        })
        .collect()
}

pub(super) fn pair(value: &Option<(String, String)>) -> Value {
    match value {
        Some((digest, sha)) => json!([digest, sha]),
        None => Value::Null,
    }
}

pub(super) fn pair_from(value: &Value) -> Option<Option<(String, String)>> {
    if value.is_null() {
        return Some(None);
    }
    let digest = value[0].as_str()?;
    let sha = value[1].as_str()?;
    require_digest(digest).ok()?;
    require_digest(sha).ok()?;
    Some(Some((digest.to_owned(), sha.to_owned())))
}

pub(super) fn seal(body: &Value) -> Result<(String, Vec<u8>), String> {
    let sha = checkpoint_format::digest(&serde_json::to_vec(body).map_err(|e| e.to_string())?);
    let raw = serde_json::to_vec(&json!({"sha256":sha,"body":body})).map_err(|e| e.to_string())?;
    Ok((sha, raw))
}

fn fact_raw(f: &Fact) -> Result<(String, Vec<u8>), String> {
    let (sha, raw) = seal(&json!({"rule":RULE,"head":f.head,"parent":pair(&f.parent),
        "jump":f.jump.as_ref().map(|(d, s, n)| json!([d, s, n])),
        "root":f.root,"nodes":f.nodes,"revision":f.revision,"uniform":f.uniform,
        "work":f.work,"changes":f.changes,"last_change":pair(&f.last_change)}))?;
    if raw.len() as u64 > FACT_MAX {
        return Err("task_history_fact_too_large".into());
    }
    Ok((sha, raw))
}

/// A sealed file whose own digest, rule and head hold; `None` otherwise.
fn open(raw: &[u8], digest: &str) -> Option<(Value, String)> {
    sealed(raw, digest, RULE)
}

/// A sealed file of `rule` whose own digest and head hold; `None` otherwise.
pub(super) fn sealed(raw: &[u8], digest: &str, rule: &str) -> Option<(Value, String)> {
    let v = checkpoint_format::parse_exact(raw).ok()?;
    let sha = v["sha256"].as_str()?.to_owned();
    let body = &v["body"];
    if sha != checkpoint_format::digest(&serde_json::to_vec(body).ok()?)
        || body["rule"] != rule
        || body["head"] != digest
    {
        return None;
    }
    Some((body.clone(), sha))
}

fn fact_from(raw: &[u8], digest: &str) -> Option<(Fact, String)> {
    let (body, sha) = open(raw, digest)?;
    let jump = if body["jump"].is_null() {
        None
    } else {
        let (d, s) = pair_from(&body["jump"])??;
        Some((d, s, body["jump"][2].as_u64()?))
    };
    let root = body["root"].as_str()?.to_owned();
    require_digest(&root).ok()?;
    let work = match &body["work"] {
        Value::Null => None,
        Value::String(id) => Some(id.clone()),
        _ => return None,
    };
    let f = Fact {
        head: digest.to_owned(),
        parent: pair_from(&body["parent"])?,
        jump,
        root,
        nodes: body["nodes"].as_u64()?,
        revision: body["revision"].as_u64()?,
        uniform: body["uniform"].as_bool()?,
        work,
        changes: body["changes"].as_u64()?,
        last_change: pair_from(&body["last_change"])?,
    };
    let rooted = f.nodes == 1;
    if f.nodes == 0
        || rooted != f.parent.is_none()
        || rooted != f.jump.is_none()
        || (rooted && f.root != f.head)
        || f.jump
            .as_ref()
            .is_some_and(|(_, _, n)| *n == 0 || *n >= f.nodes)
        || (f.changes == 0) != f.last_change.is_none()
    {
        return None;
    }
    Some((f, sha))
}

/// Where facts and change bodies come from while one is derived: the store,
/// or (audit) only what this invocation derived from original bytes.
trait Source {
    fn fact(&self, digest: &str) -> Option<(Fact, String)>;
    fn change(&self, digest: &str) -> Option<Vec<u8>>;
}

/// A referenced fact: present, sealed, and the very one the referrer named.
fn referenced(source: &dyn Source, digest: &str, sha: &str) -> Result<Fact, String> {
    match source.fact(digest) {
        Some((fact, found)) if found == sha => Ok(fact),
        _ => Err("task_history_fact_unavailable".into()),
    }
}

/// The sets accumulated up to a change node, read back to the nearest
/// snapshot: at most `SNAPSHOT_EVERY` change bodies, each checked against the
/// digest its referrer recorded.
fn accumulated(
    source: &dyn Source,
    from: &Option<(String, String)>,
    read: &mut u64,
) -> Result<Sets, String> {
    let mut sets = Sets::default();
    let mut at = from.clone();
    for _ in 0..=SNAPSHOT_EVERY {
        let Some((digest, sha)) = at else {
            return Ok(sets);
        };
        let raw = source
            .change(&digest)
            .ok_or("task_history_change_unavailable")?;
        *read += raw.len() as u64;
        let (body, found) = open(&raw, &digest).ok_or("task_history_change_invalid")?;
        if found != sha {
            return Err("task_history_change_invalid".into());
        }
        let invalid = || "task_history_change_invalid".to_string();
        let list = |v: &Value| v.as_array().cloned().ok_or_else(invalid);
        let snapshot = &body["snapshot"];
        let part = if snapshot.is_null() { &body } else { snapshot };
        let joins = if snapshot.is_null() {
            body["joins"]
                .as_object()
                .map(|_| vec![body["joins"].clone()])
                .unwrap_or_default()
        } else {
            list(&snapshot["joins"])?
        };
        absorb(
            &mut sets,
            &keys_from(&part["consumed"]).ok_or_else(invalid)?,
            &list(&part["revoked"])?,
            &joins,
        );
        if !snapshot.is_null() {
            return Ok(sets);
        }
        at = pair_from(&body["prev"]).ok_or_else(invalid)?;
    }
    Err("task_history_change_invalid".into())
}

/// The fact of `digest`, and its change body when the capsule is a change
/// node. `parent` must already be verified by the caller.
fn derive(
    source: &dyn Source,
    digest: &str,
    e: &Extract,
    parent: Option<&(Fact, String)>,
) -> Result<(Fact, Option<Vec<u8>>), String> {
    if e.parent.as_deref() != parent.map(|(p, _)| p.head.as_str()) {
        return Err("task_history_parent_mismatch".into());
    }
    let jump = match parent {
        None => None,
        Some((p, p_sha)) => {
            let to_parent = (p.head.clone(), p_sha.clone(), p.nodes);
            Some(match &p.jump {
                None => to_parent,
                Some((j_digest, j_sha, j_nodes)) => {
                    let j = referenced(source, j_digest, j_sha)?;
                    match j.jump {
                        Some((jj, jj_sha, jj_nodes)) if p.nodes - j_nodes == j_nodes - jj_nodes => {
                            (jj, jj_sha, jj_nodes)
                        }
                        _ => to_parent,
                    }
                }
            })
        }
    };
    let (uniform, work) = match (parent, &e.work) {
        (None, Some(work)) => (true, work.clone()),
        (Some((p, _)), Some(work)) if p.uniform && *work == p.work => (true, work.clone()),
        _ => (false, None),
    };
    let previous = parent.and_then(|(p, _)| p.last_change.clone());
    let before = parent.map_or(0, |(p, _)| p.changes);
    let is_change = !e.consumed.is_empty() || !e.revoked.is_empty() || e.joins.is_some();
    let (changes, last_change, change) = if is_change {
        let index = before + 1;
        let snapshot = if index % SNAPSHOT_EVERY == 0 {
            let mut sets = Sets::default();
            absorb(&mut sets, &e.consumed, &e.revoked, e.joins.as_slice());
            let older = accumulated(source, &previous, &mut 0)?;
            absorb(&mut sets, &older.consumed, &older.revoked, &older.joins);
            json!({"consumed":keys_value(&sets.consumed),"revoked":sets.revoked,"joins":sets.joins})
        } else {
            Value::Null
        };
        let (sha, raw) = seal(&json!({"rule":RULE,"head":digest,"index":index,
            "prev":pair(&previous),"consumed":keys_value(&e.consumed),"revoked":e.revoked,
            "joins":e.joins,"snapshot":snapshot}))?;
        if raw.len() as u64 > CHANGE_MAX {
            return Err("task_history_change_too_large".into());
        }
        (index, Some((digest.to_owned(), sha)), Some(raw))
    } else {
        (before, previous, None)
    };
    Ok((
        Fact {
            head: digest.to_owned(),
            parent: parent.map(|(p, sha)| (p.head.clone(), sha.clone())),
            jump,
            root: parent.map_or_else(|| digest.to_owned(), |(p, _)| p.root.clone()),
            nodes: parent.map_or(1, |(p, _)| p.nodes + 1),
            revision: e.revision,
            uniform,
            work,
            changes,
            last_change,
        },
        change,
    ))
}

struct Stored<'a>(&'a Path);

fn file(dir: &Path, digest: &str, suffix: &str) -> Option<PathBuf> {
    require_digest(digest).ok()?;
    Some(dir.join(format!("{}.{suffix}", &digest[7..])))
}

impl Source for Stored<'_> {
    fn fact(&self, digest: &str) -> Option<(Fact, String)> {
        let raw = read_private_file(&file(self.0, digest, "json")?, FACT_MAX).ok()?;
        fact_from(&raw, digest)
    }
    fn change(&self, digest: &str) -> Option<Vec<u8>> {
        read_private_file(&file(self.0, digest, "change.json")?, CHANGE_MAX).ok()
    }
}

/// The stored facts, read for a request: every read is charged to it.
struct Charged<'a>(&'a Path, &'a Spend<'a>);
impl Source for Charged<'_> {
    fn fact(&self, digest: &str) -> Option<(Fact, String)> {
        let raw = self.1.read(&file(self.0, digest, "json")?, FACT_MAX)?;
        fact_from(&raw, digest)
    }
    fn change(&self, digest: &str) -> Option<Vec<u8>> {
        self.1
            .read(&file(self.0, digest, "change.json")?, CHANGE_MAX)
    }
}

fn directory(root: &Path) -> PathBuf {
    root.join(DIRECTORY).join(SUB)
}

/// Facts are read and written only while no audit runs and no audit failure
/// is remembered; the returned guard keeps an audit out meanwhile.
pub(super) fn healthy(root: &Path) -> Option<Lock> {
    let guard = lock(root, false).ok()??;
    (!path_exists(&root.join(FAILED)).ok()?).then_some(guard)
}

fn store(dir: &Path, digest: &str, fact: &Fact, change: Option<&[u8]>) -> Result<String, String> {
    ensure_private_dir(dir)?;
    // The change body first: a fact never names a body that is not there.
    if let Some(raw) = change {
        let path = file(dir, digest, "change.json").ok_or("capsule_digest_invalid")?;
        atomic_replace(&path, raw, &mut false)?;
    }
    let (sha, raw) = fact_raw(fact)?;
    let path = file(dir, digest, "json").ok_or("capsule_digest_invalid")?;
    atomic_replace(&path, &raw, &mut false)?;
    Ok(sha)
}

/// Derive and store the fact of one capsule whose generation fact exists.
fn build(root: &Path, digest: &str, capsule: &Value) -> Result<(), String> {
    // The generation fact vouches that the original is durable and audited.
    get(root, digest).ok_or("task_history_generation_cold")?;
    let dir = directory(root);
    let source = Stored(&dir);
    let parent = match parent(capsule)? {
        Some(p) => Some(source.fact(p).ok_or("task_history_parent_cold")?),
        None => None,
    };
    let (fact, change) = derive(&source, digest, &extract(capsule)?, parent.as_ref())?;
    if source.fact(digest).is_some_and(|(old, _)| old == fact)
        && change
            .as_ref()
            .is_none_or(|raw| source.change(digest).as_ref() == Some(raw))
    {
        return Ok(());
    }
    store(&dir, digest, &fact, change.as_deref())?;
    crate::timing::count("history.fact_writes", 1);
    Ok(())
}

/// After a publication, once the generation fact has been written.
pub(in crate::checkpoint_store) fn published(prefix: &Path, digest: &str, capsule: &Value) {
    let result = (|| -> Result<(), String> {
        let root = root(prefix)?;
        let _guard = healthy(&root).ok_or("task_history_audit_busy")?;
        build(&root, digest, capsule)
    })();
    if result.is_err() {
        crate::timing::count("history.publication_skips", 1);
    }
}

/// After a strict read of a whole primary chain (head first): store the facts
/// it implies, root first, stopping at the first node that cannot be stored.
/// A stored fact always has every ancestor's fact stored before it.
pub(crate) fn settle(prefix: &Path, chain: &[(String, Value)]) {
    let Ok(root) = root(prefix) else { return };
    let Some(_guard) = healthy(&root) else { return };
    for (digest, capsule) in chain.iter().rev() {
        if build(&root, digest, capsule).is_err() {
            crate::timing::count("history.settle_stops", 1);
            return;
        }
    }
}

fn head_fact(root: &Path, head: &str, spend: &Spend<'_>) -> Option<(Lock, PathBuf, Fact)> {
    let guard = healthy(root)?;
    get_read(root, head, &|path| spend.read(path, FACTS_MAX))?;
    let dir = directory(root);
    let (fact, _) = Charged(&dir, spend).fact(head)?;
    Some((guard, dir, fact))
}

/// The history of the task whose selected capsule is `head`, when its facts
/// answer in full; `None` sends the caller to the strict chain read (which
/// also reports a selection mismatch in its own words).
///
/// `reserve` is the request's budget: each file is reserved at its length
/// before it is read. `Err` is that budget's refusal and fails the request;
/// what was reserved before a `None` stays spent when the strict read follows.
pub(crate) fn past(
    prefix: &Path,
    head: &str,
    work: Selection<'_>,
    reserve: &dyn Fn(u64) -> Result<(), String>,
) -> Result<Option<Past>, String> {
    let spend = Spend::new(reserve);
    let found = past_charged(prefix, head, work, &spend);
    match spend.refused() {
        Some(refusal) => Err(refusal),
        None => Ok(found),
    }
}

fn past_charged(prefix: &Path, head: &str, work: Selection<'_>, spend: &Spend<'_>) -> Option<Past> {
    let root = root(prefix).ok()?;
    let (_guard, dir, fact) = head_fact(&root, head, spend)?;
    if !fact.uniform || fact.work.as_deref() != work.id() {
        return None;
    }
    let mut read_bytes = FACT_MAX;
    let sets = accumulated(&Charged(&dir, spend), &fact.last_change, &mut read_bytes).ok()?;
    crate::timing::count("history.fact_hits", 1);
    crate::timing::count("history.change_reads", read_bytes);
    Some(Past {
        consumed: sets.consumed,
        revoked: sets.revoked,
    })
}

/// Whether `observed` is on the primary chain of `head` and, if so, the
/// structure revision it holds. The revision comes from the fact reached
/// from `head` through referenced digests, never from a fact read by key
/// alone. `Unanswered::Unknown` means the facts cannot tell: read the chain
/// strictly. Every fact read is reserved from `reserve` (the request's
/// budget) before it is read; its refusal is `Unanswered::OverBudget`.
pub(crate) fn revision_on_chain(
    prefix: &Path,
    head: &str,
    observed: &str,
    reserve: &dyn Fn(u64) -> Result<(), String>,
) -> Result<Option<u64>, Unanswered> {
    let spend = Spend::new(reserve);
    let answer = revision_charged(prefix, head, observed, &spend);
    match spend.refused() {
        Some(refusal) => Err(Unanswered::OverBudget(refusal)),
        None => answer.map_err(|_| Unanswered::Unknown),
    }
}

fn revision_charged(
    prefix: &Path,
    head: &str,
    observed: &str,
    spend: &Spend<'_>,
) -> Result<Option<u64>, String> {
    let unknown = || "task_history_fact_unavailable".to_string();
    let root = root(prefix)?;
    let (_guard, dir, mut at) = head_fact(&root, head, spend).ok_or_else(unknown)?;
    let source = Charged(&dir, spend);
    let (target, _) = source.fact(observed).ok_or_else(unknown)?;
    if target.root != at.root || target.nodes > at.nodes {
        return Ok(None);
    }
    while at.nodes > target.nodes {
        let next = match (&at.jump, &at.parent) {
            (Some((digest, sha, nodes)), _) if *nodes >= target.nodes => (digest, sha, *nodes),
            (_, Some((digest, sha))) => (digest, sha, at.nodes - 1),
            _ => return Err(unknown()),
        };
        let above = referenced(&source, next.0, next.1)?;
        // The fact reached holds the node count its referrer recorded.
        if above.nodes != next.2 || above.root != at.root {
            return Err(unknown());
        }
        at = above;
    }
    if at.nodes != target.nodes {
        return Err(unknown());
    }
    Ok((at.head == observed).then_some(at.revision))
}

/// Audit: every stored fact and change body of the audited nodes must equal
/// what the original bytes read in this invocation derive. `nodes` is every
/// audited capsule with its node count. The first failure is returned with
/// the capsule it was found at (`Err((capsule, reason))`), so the caller can
/// remember it whatever the reason.
pub(super) fn audit(
    root: &Path,
    nodes: &HashMap<String, (u64, Extract)>,
) -> Result<u64, (String, String)> {
    let dir = directory(root);
    if !path_exists(&dir).map_err(|e| (String::new(), e))? {
        return Ok(0);
    }
    let derived = Derived(Default::default());
    let mut ordered: Vec<_> = nodes.iter().collect();
    ordered.sort_by_key(|(_, (count, _))| *count);
    let mut checked = 0;
    for (digest, (_, e)) in ordered {
        checked += audit_node(&dir, &derived, digest, e).map_err(|e| (digest.clone(), e))?;
    }
    Ok(checked)
}

struct Derived(std::cell::RefCell<HashMap<String, (Fact, String, Option<Vec<u8>>)>>);
impl Source for Derived {
    fn fact(&self, digest: &str) -> Option<(Fact, String)> {
        let map = self.0.borrow();
        map.get(digest).map(|(f, sha, _)| (f.clone(), sha.clone()))
    }
    fn change(&self, digest: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(digest).and_then(|(_, _, c)| c.clone())
    }
}

fn audit_node(dir: &Path, derived: &Derived, digest: &str, e: &Extract) -> Result<u64, String> {
    strict_dir(dir, Some(0o700))?;
    let stored = Stored(dir);
    let parent = match &e.parent {
        Some(p) => Some(derived.fact(p).ok_or("history_parent_unread")?),
        None => None,
    };
    let (fact, change) = derive(derived, digest, e, parent.as_ref())?;
    let (sha, raw) = fact_raw(&fact)?;
    let fact_path = file(dir, digest, "json").ok_or("capsule_digest_invalid")?;
    let change_path = file(dir, digest, "change.json").ok_or("capsule_digest_invalid")?;
    let mut checked = 0;
    if path_exists(&fact_path)? {
        checked = 1;
        if read_private_file(&fact_path, FACT_MAX).ok().as_ref() != Some(&raw) {
            return Err("history_fact_mismatch".into());
        }
    }
    if path_exists(&change_path)? && stored.change(digest) != change {
        return Err("history_change_mismatch".into());
    }
    derived
        .0
        .borrow_mut()
        .insert(digest.to_owned(), (fact, sha, change));
    Ok(checked)
}

/// For the tests of a request's budget in `session.rs`: a stored chain (head
/// first, node `i` from the root at revision `i`) with its facts settled.
#[cfg(test)]
pub(crate) fn test_settled_chain(n: usize) -> (PathBuf, Vec<(String, Value)>) {
    let (prefix, chain) = tests::fixture(n, |_, _| {});
    settle(&prefix, &chain);
    (prefix, chain)
}

/// For the same tests: remove the stored fact of one capsule.
#[cfg(test)]
pub(crate) fn test_remove_fact(prefix: &Path, digest: &str) {
    let dir = directory(&root(prefix).unwrap());
    fs::remove_file(file(&dir, digest, "json").unwrap()).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint_store::tests::{capsule, raw, test_prefix};
    use std::cell::{Cell, RefCell};

    /// The strict reader's fold (`session.rs` `history()`), kept verbatim as
    /// the oracle the facts are compared with.
    fn strict(chain: &[(String, Value)]) -> (Vec<Key>, Vec<Value>) {
        let mut consumed: Vec<Key> = Vec::new();
        let mut revoked = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (_, capsule) in chain {
            for relation in capsule["structure"]["relations"]
                .as_array()
                .into_iter()
                .flatten()
            {
                // The oracle reads each source itself, by the stated rule:
                // a confirmation always, a settlement's consent only when
                // the relation is settled.
                let mut sources = vec![&relation["confirmed"]["source"]];
                if relation["applicable"] == false
                    && relation["inapplicable_reason"]["code"] == "settled"
                {
                    sources.push(&relation["inapplicable_reason"]["source"]);
                }
                for source in sources {
                    if let (Some(s), Some(l), Some(t)) = (
                        source["session"].as_str(),
                        source["line"].as_u64(),
                        source["text_sha256"].as_str(),
                    ) {
                        let key = (s.to_owned(), l, t.to_owned());
                        if !consumed.contains(&key) {
                            consumed.push(key);
                        }
                    }
                }
                if relation["accepted"] == "revoked" {
                    let id = relation["id"].as_str().unwrap_or("").to_owned();
                    if seen.insert(id) {
                        revoked.push(relation.clone());
                    }
                }
            }
        }
        (consumed, revoked)
    }

    fn relations(i: usize) -> Value {
        let mut list = vec![];
        if i % 3 == 0 {
            list.push(
                json!({"id":format!("c{}", i % 7),"kind":"requirement","accepted":"accepted",
                "text":format!("confirmed at {i}"),
                "confirmed":{"source":{"session":format!("s{}", i / 3 % 2),"line":(i / 3 % 3) as u64,
                    "text_sha256":format!("sha256:t{}", i / 3 % 5)}}}),
            );
            // A source the strict reader skips: the line is not a number.
            list.push(
                json!({"id":format!("x{i}"),"kind":"requirement","accepted":"accepted",
                "confirmed":{"source":{"session":"s","line":"7","text_sha256":"sha256:t"}}}),
            );
        }
        if i % 4 == 0 {
            // A settled relation's consent is consumed; the same shape with
            // another reason code is not.
            list.push(
                json!({"id":format!("d{i}"),"kind":"requirement","accepted":"accepted","applicable":false,
                "inapplicable_reason":{"code":"settled","source":{"session":"g","line":i as u64,
                    "text_sha256":format!("sha256:g{i}")}}}),
            );
            list.push(
                json!({"id":format!("p{i}"),"kind":"requirement","accepted":"accepted","applicable":false,
                "inapplicable_reason":{"code":"condition","source":{"session":"p","line":i as u64,
                    "text_sha256":format!("sha256:p{i}")}}}),
            );
        }
        if i % 5 == 0 {
            list.push(
                json!({"id":format!("r{}", i % 4),"kind":"requirement","accepted":"revoked",
                "text":format!("revoked at {i}"),
                "revoked":{"op":if i % 10 == 0 {"revoke"} else {"replace"},"revision":i}}),
            );
        }
        if i % 5 == 1 {
            // The same id back in force: it must not hide the older revocation.
            list.push(
                json!({"id":format!("r{}", (i - 1) % 4),"kind":"requirement",
                "accepted":"accepted","text":format!("restored at {i}")}),
            );
        }
        Value::Array(list)
    }

    fn write(p: &Path, c: &Value) -> String {
        let bytes = raw(c);
        let id = checkpoint_format::digest(&bytes);
        let file = capsule_path_for_digest(&p.join("workspace-checkpoints"), &id).unwrap();
        ensure_private_dir(file.parent().unwrap()).unwrap();
        write_exclusive(&file, &bytes).unwrap();
        id
    }

    /// A stored chain, head first, with its generation facts settled.
    pub(super) fn fixture(
        n: usize,
        alter: impl Fn(usize, &mut Value),
    ) -> (PathBuf, Vec<(String, Value)>) {
        let p = test_prefix("history-facts");
        ensure_private_dir(&p.join("workspace-checkpoints")).unwrap();
        let mut chain: Vec<(String, Value)> = vec![];
        for i in 0..n {
            let mut c = capsule("/repo/work", &format!("node {i}"));
            if let Some((parent, _)) = chain.first() {
                c["lineage"] = json!({"kind":"resume","parent_capsule_sha256":parent,
                    "parent_head":"b".repeat(40)});
            }
            c["structure"] = json!({"revision":i as u64,"relations":relations(i)});
            // A settled relation is valid only under the settlement format.
            if i % 4 == 0 {
                c["structure"]["format"] = json!(crate::task_structure::SETTLE_FORMAT);
            }
            alter(i, &mut c);
            let id = write(&p, &c);
            chain.insert(0, (id, c));
        }
        let (head, c) = &chain[0];
        resolve(&p, &json!({"digest":head,"capsule":c})).unwrap();
        (p, chain)
    }

    /// Put a removed file back as the store writes it (private).
    fn restore(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// A request with no limit: what the tests of the answers themselves use.
    fn free(_: u64) -> Result<(), String> {
        Ok(())
    }

    fn sets(p: &Path, head: &str) -> Option<(Vec<Key>, Vec<Value>)> {
        past(p, head, Selection::Default, &free)
            .unwrap()
            .map(|h| (h.consumed, h.revoked))
    }

    #[test]
    fn facts_equal_the_strict_history_at_every_head() {
        let (p, chain) = fixture(260, |_, _| {});
        assert!(sets(&p, &chain[0].0).is_none(), "cold facts answer nothing");
        settle(&p, &chain);
        let mut changes = 0;
        for at in 0..chain.len() {
            let expected = strict(&chain[at..]);
            assert_eq!(sets(&p, &chain[at].0), Some(expected), "head {at}");
            changes = changes.max(
                Stored(&directory(&root(&p).unwrap()))
                    .fact(&chain[at].0)
                    .unwrap()
                    .0
                    .changes,
            );
        }
        assert!(
            changes > SNAPSHOT_EVERY + 1,
            "the fixture crosses a snapshot: {changes}"
        );
        // Bounded: never more change bodies than one snapshot interval.
        let dir = directory(&root(&p).unwrap());
        let (head, _) = Stored(&dir).fact(&chain[0].0).unwrap();
        let mut read = 0;
        accumulated(&Stored(&dir), &head.last_change, &mut read).unwrap();
        let mut steps = 0;
        let mut at = head.last_change.clone();
        while let Some((digest, _)) = at {
            steps += 1;
            let (body, _) = open(&Stored(&dir).change(&digest).unwrap(), &digest).unwrap();
            if !body["snapshot"].is_null() {
                break;
            }
            at = pair_from(&body["prev"]).unwrap();
        }
        assert!(steps <= SNAPSHOT_EVERY, "{steps}");
    }

    #[test]
    fn publication_derives_the_same_facts_as_a_settle() {
        let (p, chain) = fixture(140, |_, _| {});
        // One at a time, root first, as publication does.
        for (digest, capsule) in chain.iter().rev() {
            published(&p, digest, capsule);
        }
        let dir = directory(&root(&p).unwrap());
        let one_by_one: Vec<_> = chain
            .iter()
            .map(|(d, _)| fs::read(file(&dir, d, "json").unwrap()).unwrap())
            .collect();
        fs::remove_dir_all(&dir).unwrap();
        settle(&p, &chain);
        let settled: Vec<_> = chain
            .iter()
            .map(|(d, _)| fs::read(file(&dir, d, "json").unwrap()).unwrap())
            .collect();
        assert_eq!(one_by_one, settled);
        // A capsule whose parent has no fact is left cold, never guessed.
        fs::remove_file(file(&dir, &chain[1].0, "json").unwrap()).unwrap();
        fs::remove_file(file(&dir, &chain[0].0, "json").unwrap()).unwrap();
        published(&p, &chain[0].0, &chain[0].1);
        assert!(sets(&p, &chain[0].0).is_none());
    }

    #[test]
    fn membership_and_revision_come_from_the_chain_of_the_head() {
        let (p, chain) = fixture(200, |_, _| {});
        // A sibling: another resume of node 10, off this head's chain.
        let n = chain.len();
        let mut side = capsule("/repo/work", "sibling");
        side["lineage"] = json!({"kind":"resume","parent_capsule_sha256":chain[n - 1 - 10].0,
            "parent_head":"b".repeat(40)});
        side["structure"] = json!({"revision":999,"relations":[]});
        let side_id = write(&p, &side);
        resolve(&p, &json!({"digest":side_id,"capsule":side})).unwrap();
        settle(&p, &chain);
        let mut branch = vec![(side_id.clone(), side)];
        branch.extend(chain[n - 1 - 10..].iter().cloned());
        settle(&p, &branch);
        for head in [0, 1, 7, 63, 64, 65, 130, 199] {
            for target in [0, 1, 2, 31, 64, 100, 150, 198, 199] {
                // Indexes count from the root here.
                let h = &chain[n - 1 - head].0;
                let t = &chain[n - 1 - target].0;
                let expected = (target <= head).then_some(target as u64);
                assert_eq!(
                    revision_on_chain(&p, h, t, &free).unwrap(),
                    expected,
                    "{head} {target}"
                );
            }
        }
        assert_eq!(
            revision_on_chain(&p, &chain[0].0, &side_id, &free).unwrap(),
            None
        );
        assert_eq!(
            revision_on_chain(&p, &side_id, &chain[n - 1 - 10].0, &free).unwrap(),
            Some(10)
        );
        assert_eq!(
            revision_on_chain(&p, &side_id, &chain[n - 1 - 11].0, &free).unwrap(),
            None
        );
        // A missing fact on the way, or of the target, is unknown: never "no".
        let dir = directory(&root(&p).unwrap());
        let unknown = |d: &str| {
            let path = file(&dir, d, "json").unwrap();
            let kept = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            (path, kept)
        };
        let (path, kept) = unknown(&chain[n - 1 - 100].0);
        assert!(revision_on_chain(&p, &chain[0].0, &chain[n - 1 - 100].0, &free).is_err());
        restore(&path, &kept);
        let mut broken = 0;
        for middle in 101..199 {
            let (path, kept) = unknown(&chain[n - 1 - middle].0);
            let answer = revision_on_chain(&p, &chain[0].0, &chain[n - 1 - 100].0, &free);
            assert!(answer.is_err() || answer == Ok(Some(100)), "{middle}");
            broken += answer.is_err() as usize;
            restore(&path, &kept);
        }
        assert!(broken > 0, "some jump passes through a removed fact");
        // A fact resealed with another revision is not the one its child
        // names: the answer is unknown, never the rewritten revision.
        let target = &chain[n - 1 - 100].0;
        let path = file(&dir, target, "json").unwrap();
        let kept = fs::read(&path).unwrap();
        let (genuine, _) = Stored(&dir).fact(target).unwrap();
        restore(
            &path,
            &fact_raw(&Fact {
                revision: 7777,
                ..genuine
            })
            .unwrap()
            .1,
        );
        assert_eq!(Stored(&dir).fact(target).unwrap().0.revision, 7777);
        assert!(revision_on_chain(&p, &chain[0].0, target, &free).is_err());
        restore(&path, &kept);
        assert_eq!(
            revision_on_chain(&p, &chain[0].0, target, &free).unwrap(),
            Some(100)
        );
        // A head fact whose jump claims another node count: the fact reached
        // does not hold that count, so the answer is unknown, never "no".
        let head = &chain[0].0;
        let path = file(&dir, head, "json").unwrap();
        let kept = fs::read(&path).unwrap();
        let (genuine, _) = Stored(&dir).fact(head).unwrap();
        let (jump, jump_sha, jump_nodes) = genuine.jump.clone().unwrap();
        for claimed in [jump_nodes - 1, jump_nodes + 1] {
            let forged = Fact {
                jump: Some((jump.clone(), jump_sha.clone(), claimed)),
                ..genuine.clone()
            };
            restore(&path, &fact_raw(&forged).unwrap().1);
            let mut unknown = 0;
            for below in [0, 1, 50, 100, 150] {
                let answer = revision_on_chain(&p, head, &chain[n - 1 - below].0, &free);
                assert!(
                    answer.is_err() || answer == Ok(Some(below as u64)),
                    "{claimed} {below} {answer:?}"
                );
                unknown += answer.is_err() as usize;
            }
            assert!(unknown > 0, "{claimed}: the jump was taken and refused");
        }
        restore(&path, &kept);
    }

    #[test]
    fn a_changed_body_or_fact_answers_nothing_and_audit_remembers_it() {
        let (p, chain) = fixture(90, |_, _| {});
        settle(&p, &chain);
        let dir = directory(&root(&p).unwrap());
        let head = &chain[0].0;
        let (fact, _) = Stored(&dir).fact(head).unwrap();
        let (change_digest, _) = fact.last_change.clone().unwrap();
        let change_path = file(&dir, &change_digest, "change.json").unwrap();
        let genuine = fs::read(&change_path).unwrap();
        // A sealed body that drops what was consumed: not the one the fact names.
        let (mut body, _) = open(&genuine, &change_digest).unwrap();
        body["consumed"] = json!([]);
        body["revoked"] = json!([]);
        fs::write(&change_path, seal(&body).unwrap().1).unwrap();
        assert!(sets(&p, head).is_none());
        restore(&change_path, &genuine);
        assert!(sets(&p, head).is_some());
        fs::remove_file(&change_path).unwrap();
        assert!(sets(&p, head).is_none());
        restore(&change_path, &genuine);
        assert_eq!(sets(&p, head), Some(strict(&chain)));
        // A head fact rewritten to an older state is self-consistent on read;
        // the audit finds it against the originals and the failure sticks.
        let older = chain
            .iter()
            .skip(30)
            .find_map(|(d, _)| {
                let (f, _) = Stored(&dir).fact(d)?;
                (f.changes < fact.changes).then_some(f)
            })
            .unwrap();
        let forged = Fact {
            changes: older.changes,
            last_change: older.last_change.clone(),
            ..fact.clone()
        };
        let fact_path = file(&dir, head, "json").unwrap();
        restore(&fact_path, &fact_raw(&forged).unwrap().1);
        assert_ne!(sets(&p, head), Some(strict(&chain)));
        let failure = super::super::audit(&p).unwrap_err();
        assert!(failure.contains("history_fact_mismatch"), "{failure}");
        assert!(
            sets(&p, head).is_none(),
            "a remembered failure stops every fact read"
        );
        assert!(revision_on_chain(&p, head, &chain[5].0, &free).is_err());
        // Still failing while the bad view is there; gone with it.
        assert!(super::super::audit(&p).is_err());
        fs::remove_dir_all(&dir).unwrap();
        super::super::audit(&p).unwrap();
        settle(&p, &chain);
        assert_eq!(sets(&p, head), Some(strict(&chain)));
        super::super::audit(&p).unwrap();
    }

    #[test]
    fn another_selection_on_the_chain_is_left_to_the_strict_reader() {
        let work = format!("work-{}", "a".repeat(32));
        // The same work on every node answers that work only.
        let (p, chain) = fixture(8, |_, c| {
            c["work_id"] = json!(format!("work-{}", "a".repeat(32)))
        });
        settle(&p, &chain);
        assert!(sets(&p, &chain[0].0).is_none());
        assert!(past(
            &p,
            &chain[0].0,
            Selection::parse(Some(&work)).unwrap(),
            &free
        )
        .unwrap()
        .is_some());
        // The store refuses a primary edge that changes selection, so derive
        // one directly: from there on no fact is uniform, whatever follows.
        struct Memory(std::cell::RefCell<HashMap<String, (Fact, String)>>);
        impl Source for Memory {
            fn fact(&self, digest: &str) -> Option<(Fact, String)> {
                self.0.borrow().get(digest).cloned()
            }
            fn change(&self, _: &str) -> Option<Vec<u8>> {
                None
            }
        }
        let memory = Memory(Default::default());
        let node = |parent: Option<&str>, work: Option<Option<String>>| Extract {
            parent: parent.map(str::to_owned),
            revision: 0,
            work,
            consumed: vec![],
            revoked: vec![],
            joins: None,
        };
        let id = |c: char| format!("sha256:{}", c.to_string().repeat(64));
        let sealed = |f: Fact| {
            let sha = fact_raw(&f).unwrap().0;
            memory
                .0
                .borrow_mut()
                .insert(f.head.clone(), (f.clone(), sha.clone()));
            (f, sha)
        };
        let root = sealed(
            derive(&memory, &id('1'), &node(None, Some(None)), None)
                .unwrap()
                .0,
        );
        assert!(root.0.uniform && root.0.work.is_none());
        let moved = sealed(
            derive(
                &memory,
                &id('2'),
                &node(Some(&id('1')), Some(Some(work.clone()))),
                Some(&root),
            )
            .unwrap()
            .0,
        );
        assert!(!moved.0.uniform);
        let back = derive(
            &memory,
            &id('3'),
            &node(Some(&id('2')), Some(None)),
            Some(&moved),
        )
        .unwrap()
        .0;
        assert!(!back.uniform, "a mismatch below is never forgotten");
        let invalid = derive(&memory, &id('4'), &node(None, None), None)
            .unwrap()
            .0;
        assert!(
            !invalid.uniform,
            "an unreadable selection is not the default task"
        );
        assert!(derive(
            &memory,
            &id('5'),
            &node(Some(&id('9')), Some(None)),
            Some(&root)
        )
        .is_err());
    }

    #[test]
    fn facts_stop_where_the_generation_fact_is_missing() {
        let (p, chain) = fixture(20, |_, _| {});
        let r = root(&p).unwrap();
        let n = chain.len();
        fs::remove_file(path(&r, &chain[n - 1 - 8].0).unwrap()).unwrap();
        settle(&p, &chain);
        let dir = directory(&r);
        assert!(Stored(&dir).fact(&chain[n - 1 - 7].0).is_some());
        assert!(Stored(&dir).fact(&chain[n - 1 - 8].0).is_none());
        assert!(Stored(&dir).fact(&chain[0].0).is_none());
        assert!(sets(&p, &chain[0].0).is_none());
    }
    /// A request's budget: grants while it lasts, never refunds, and keeps
    /// what it was asked for.
    struct Allowance {
        left: Cell<u64>,
        asked: RefCell<Vec<u64>>,
    }
    impl Allowance {
        fn of(bytes: u64) -> Self {
            Allowance {
                left: Cell::new(bytes),
                asked: Default::default(),
            }
        }
        fn reserve(&self, bytes: u64) -> Result<(), String> {
            self.asked.borrow_mut().push(bytes);
            let left = self.left.get().checked_sub(bytes).ok_or("over")?;
            self.left.set(left);
            Ok(())
        }
        fn asked(&self) -> Vec<u64> {
            self.asked.borrow().clone()
        }
    }

    /// The bytes each read attempt under the generation root took, in order
    /// (0: attempted, nothing read), observed at the real read seam.
    fn reads<T>(p: &Path, run: impl FnOnce() -> T) -> (T, Vec<u64>) {
        let under = root(p).unwrap();
        crate::checkpoint_store::TEST_READ_TRACE.with(|t| *t.borrow_mut() = Some(Vec::new()));
        let answer = run();
        let trace =
            crate::checkpoint_store::TEST_READ_TRACE.with(|t| t.borrow_mut().take().unwrap());
        let bytes = trace
            .iter()
            .filter(|(path, _)| path.starts_with(&under))
            .map(|(_, n)| *n as u64)
            .collect();
        (answer, bytes)
    }

    #[test]
    fn every_fact_read_is_reserved_at_its_length_before_it_is_read() {
        let (p, chain) = fixture(90, |_, _| {});
        settle(&p, &chain);
        let head = &chain[0].0;
        let ask = |budget: &Allowance| {
            reads(&p, || {
                past(&p, head, Selection::Default, &|n| budget.reserve(n))
                    .map(|found| found.map(|h| (h.consumed, h.revoked)))
            })
        };
        // Enough: one reservation per file, each of exactly what was read.
        let enough = Allowance::of(u64::MAX);
        let (answer, read) = ask(&enough);
        assert_eq!(answer, Ok(Some(strict(&chain))));
        let asked = enough.asked();
        assert_eq!(asked, read, "reserved lengths are the bytes read");
        assert!(
            asked.len() >= 3,
            "generation fact, head fact, change bodies"
        );
        let total: u64 = asked.iter().sum();
        // Exactly enough is enough.
        let exact = Allowance::of(total);
        assert_eq!(ask(&exact).0, Ok(Some(strict(&chain))));
        assert_eq!(exact.left.get(), 0);
        // One byte short of the last file: it is refused unread, the request
        // fails with the budget's own word, and nothing is given back.
        let last = *asked.last().unwrap();
        let short = Allowance::of(total - 1);
        let (answer, read) = ask(&short);
        assert_eq!(answer, Err("over".to_string()));
        assert_eq!(read.len(), asked.len());
        assert_eq!(read[..read.len() - 1], asked[..asked.len() - 1]);
        assert_eq!(*read.last().unwrap(), 0, "the refused file was not read");
        assert_eq!(short.left.get(), last - 1);
        // Short of every file from the second on: no later file is tried.
        for cut in 1..asked.len() {
            let budget = Allowance::of(asked[..cut].iter().sum::<u64>() + asked[cut] - 1);
            let (answer, read) = ask(&budget);
            assert_eq!(answer, Err("over".to_string()), "cut {cut}");
            assert_eq!(read.len(), cut + 1, "cut {cut}: nothing after the refusal");
            assert_eq!(read[cut], 0, "cut {cut}");
        }
        // Nothing at all: not one byte is read.
        let none = Allowance::of(0);
        let (answer, read) = ask(&none);
        assert_eq!(answer, Err("over".to_string()));
        assert_eq!(read, vec![0]);
    }

    #[test]
    fn a_fact_read_that_cannot_answer_keeps_what_it_spent() {
        let (p, chain) = fixture(90, |_, _| {});
        settle(&p, &chain);
        let dir = directory(&root(&p).unwrap());
        let head = &chain[0].0;
        let (fact, _) = Stored(&dir).fact(head).unwrap();
        let (change_digest, _) = fact.last_change.clone().unwrap();
        let change_path = file(&dir, &change_digest, "change.json").unwrap();
        let genuine = fs::read(&change_path).unwrap();
        let (mut body, _) = open(&genuine, &change_digest).unwrap();
        body["consumed"] = json!([]);
        let forged = seal(&body).unwrap().1;
        restore(&change_path, &forged);
        // The facts cannot answer (not a refusal): the strict read follows,
        // and it is left only what these reads did not take.
        let budget = Allowance::of(1 << 30);
        let (answer, read) = reads(&p, || {
            past(&p, head, Selection::Default, &|n| budget.reserve(n)).map(|h| h.is_some())
        });
        assert_eq!(answer, Ok(false));
        assert_eq!(budget.asked(), read);
        assert_eq!(*read.last().unwrap(), forged.len() as u64);
        assert_eq!((1 << 30) - budget.left.get(), read.iter().sum::<u64>());
        assert!(read.iter().sum::<u64>() > forged.len() as u64);
        // A missing file costs nothing itself; what came before it stays spent.
        fs::remove_file(&change_path).unwrap();
        let budget = Allowance::of(1 << 30);
        let answer =
            past(&p, head, Selection::Default, &|n| budget.reserve(n)).map(|h| h.is_some());
        assert_eq!(answer, Ok(false));
        assert_eq!(budget.asked(), read[..read.len() - 1]);
    }

    #[test]
    fn every_observed_capsule_is_charged_and_over_budget_is_not_unknown() {
        let n = 300;
        let (p, chain) = fixture(n, |_, _| {});
        settle(&p, &chain);
        let head = &chain[0].0;
        let mut costs = vec![];
        for below in [1usize, 40, 170, 299] {
            let target = &chain[n - 1 - below].0;
            let budget = Allowance::of(u64::MAX);
            let (answer, read) = reads(&p, || {
                revision_on_chain(&p, head, target, &|bytes| budget.reserve(bytes))
            });
            assert_eq!(answer, Ok(Some(below as u64)));
            assert_eq!(budget.asked(), read, "below {below}");
            let total: u64 = read.iter().sum();
            assert!(read.len() >= 3 && total > 0);
            // One byte short: refused, and not taken for "cannot tell".
            let short = Allowance::of(total - 1);
            let (answer, read) = reads(&p, || {
                revision_on_chain(&p, head, target, &|bytes| short.reserve(bytes))
            });
            assert_eq!(
                answer,
                Err(Unanswered::OverBudget("over".into())),
                "below {below}"
            );
            assert_eq!(*read.last().unwrap(), 0);
            assert_eq!(short.left.get(), *budget.asked().last().unwrap() - 1);
            costs.push(total);
        }
        // The facts cannot tell: unknown, and what was read stays spent.
        let target = &chain[n - 1 - 170].0;
        let dir = directory(&root(&p).unwrap());
        fs::remove_file(file(&dir, target, "json").unwrap()).unwrap();
        let budget = Allowance::of(1 << 30);
        assert_eq!(
            revision_on_chain(&p, head, target, &|bytes| budget.reserve(bytes)),
            Err(Unanswered::Unknown)
        );
        assert!(budget.left.get() < 1 << 30);
        assert_eq!(
            (1 << 30) - budget.left.get(),
            budget.asked().iter().sum::<u64>()
        );
        // The same question with nothing left is the budget's refusal.
        let nothing = Allowance::of(0);
        assert_eq!(
            revision_on_chain(&p, head, target, &|bytes| nothing.reserve(bytes)),
            Err(Unanswered::OverBudget("over".into()))
        );
    }
}
