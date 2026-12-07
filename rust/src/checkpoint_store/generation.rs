//! Derived lineage roots (default-task identity; fork/join admission roots).
//! Current objects retain ordinary validation; historical prefixes are trusted
//! until an explicit byte audit. The generation index itself never supplies
//! W5 source evidence or report-history facts. Fork/join admission may read a
//! root from it only through `publication_root`, which falls back to the
//! strict chain walk. The W5 history facts (`history`, `task-history/v2`) live
//! beside it under the same lock, durability and audit; they too answer in
//! full or send the request to the strict chain read.
use super::*;

mod history;
mod view;
pub(crate) use history::{
    past as history_past, revision_on_chain, settle as history_settle, Unanswered,
};
#[cfg(test)]
pub(crate) use history::{test_remove_fact, test_settled_chain};
#[cfg(test)]
pub(crate) use view::rewrite_without as view_rewrite_without;
pub(crate) use view::{chain as view_chain, closed_from, settle as view_settle};

const RULE: &str = "task-generation/v1";
pub(super) const DIRECTORY: &str = ".task-generation-v1";
pub(super) const BUILDS: &str = ".task-generation-builds-v1";
pub(super) const LOCK: &str = ".task-generation-v1.lock";
// Kept outside disposable views: deleting a cache must not erase audit failure.
pub(super) const FAILED: &str = ".task-generation-audit-required-v1.json";
const LIMIT: u64 = TASK_HISTORY_BYTES;

#[derive(Clone, Debug, PartialEq)]
struct Facts {
    generation: String,
    nodes: u64,
    bytes: u64,
    head_bytes: u64,
}

struct Lock(File);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn lock(root: &Path, exclusive: bool) -> Result<Option<Lock>, String> {
    lock_path(&root.join(LOCK), exclusive)
}
fn lock_path(path: &Path, exclusive: bool) -> Result<Option<Lock>, String> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|e| format!("task_generation_lock:{e}"))?;
    validate_open_regular(&path, &f, 0o600)?;
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    if unsafe { libc::flock(f.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Ok(None);
        }
        return Err(format!("task_generation_lock:{e}"));
    }
    Ok(Some(Lock(f)))
}
fn root(prefix: &Path) -> Result<PathBuf, String> {
    let root = trusted_prefix(prefix)?.join("workspace-checkpoints");
    strict_dir(&root, Some(0o700))?;
    Ok(root)
}
const AUDIT_RULE: &str = "task-generation-audit/v2";
#[derive(Clone)]
struct AuditScope {
    head: String,
    generation: Option<String>,
}
#[derive(Default)]
struct AuditState {
    failures: Vec<AuditScope>,
    pending: Option<AuditScope>,
}
fn parse_scope(v: &Value) -> Result<AuditScope, String> {
    let head = v["head"]
        .as_str()
        .ok_or("task_generation_audit_marker_invalid")?
        .into();
    let generation = match v.get("generation") {
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err("task_generation_audit_marker_invalid".into()),
    };
    Ok(AuditScope { head, generation })
}
fn scope_value(scope: &AuditScope) -> Value {
    json!({"head":scope.head,"generation":scope.generation})
}
fn audit_state(root: &Path) -> Result<AuditState, String> {
    let marker = root.join(FAILED);
    if !path_exists(&marker)? {
        return Ok(AuditState::default());
    }
    let v = checkpoint_format::parse_exact(&read_private_file(&marker, 1 << 20)?)?;
    let state: AuditState = if v["rule"] == RULE {
        // v1 stored a single interrupted/failed head without a generation.
        // Never infer its scope from a potentially discarded projection.
        AuditState {
            failures: vec![AuditScope {
                head: v["head"]
                    .as_str()
                    .ok_or("task_generation_audit_marker_invalid")?
                    .into(),
                generation: None,
            }],
            pending: None,
        }
    } else if v["rule"] == AUDIT_RULE {
        let body = &v["state"];
        let failures = body["failures"]
            .as_array()
            .ok_or("task_generation_audit_marker_invalid")?
            .iter()
            .map(parse_scope)
            .collect::<Result<Vec<_>, _>>()?;
        let pending = if body["pending"].is_null() && body.get("pending").is_some() {
            None
        } else {
            Some(parse_scope(&body["pending"])?)
        };
        AuditState { failures, pending }
    } else {
        return Err("task_generation_audit_marker_invalid".into());
    };
    for scope in state.failures.iter().chain(state.pending.iter()) {
        require_digest(&scope.head)?;
        if let Some(generation) = &scope.generation {
            require_digest(generation)?;
        }
    }
    Ok(state)
}
fn write_audit_state(root: &Path, state: &AuditState) -> Result<(), String> {
    let marker = root.join(FAILED);
    if state.failures.is_empty() && state.pending.is_none() {
        if path_exists(&marker)? {
            remove_file_checked(&marker)?;
        }
    } else {
        let raw = serde_json::to_vec(&json!({"rule":AUDIT_RULE,"state":{
            "failures":state.failures.iter().map(scope_value).collect::<Vec<_>>(),
            "pending":state.pending.as_ref().map(scope_value)}}))
        .map_err(|e| e.to_string())?;
        if raw.len() > 1 << 20 {
            return Err("task_generation_audit_marker_too_large".into());
        }
        atomic_replace(&marker, &raw, &mut false)?;
        File::open(&marker)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
    }
    File::open(root)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())
}
fn required() -> String {
    "task_generation_audit_required:run memory audit-generation after repairing sources".into()
}
fn check_scope(
    state: &AuditState,
    audit_active: bool,
    head: &str,
    generation: Option<&str>,
    walked: Option<&HashMap<String, Facts>>,
) -> Result<bool, String> {
    let contains = |digest: &str| walked.is_some_and(|facts| facts.contains_key(digest));
    check_scope_membership(
        state,
        audit_active,
        head,
        generation,
        walked.map(|_| &contains as &dyn Fn(&str) -> bool),
    )
}

fn check_scope_membership(
    state: &AuditState,
    audit_active: bool,
    head: &str,
    generation: Option<&str>,
    contains: Option<&dyn Fn(&str) -> bool>,
) -> Result<bool, String> {
    let mut needs_walk = false;
    for scope in state
        .failures
        .iter()
        .chain(state.pending.iter().filter(|_| !audit_active))
    {
        if scope.head == head
            || scope
                .generation
                .as_deref()
                .zip(generation)
                .is_some_and(|(a, b)| a == b)
            || contains.is_some_and(|has| has(&scope.head))
        {
            return Err(required());
        }
        // Unknown legacy scope, or a cold current head: establish membership
        // from original bytes, never silently ignore a sticky failure.
        if contains.is_none() && (scope.generation.is_none() || generation.is_none()) {
            needs_walk = true;
        }
    }
    Ok(needs_walk)
}

/// Registration already read the complete primary history from originals.
/// Reuse that membership for the existing sticky audit policy, without a
/// second walk or creating/updating any generation projection or lock file.
/// Call again under the selection lock before publication: an audit failure
/// introduced after cold preparation must not be laundered by registration.
#[derive(Debug)]
pub(super) struct RegistrationScope {
    head: String,
    generation: Option<String>,
    members: HashSet<String>,
}

impl RegistrationScope {
    pub(super) fn from_history(chain: &super::query_read::TaskChain) -> Result<Self, String> {
        let (head, current) = chain
            .nodes
            .first()
            .ok_or("task_registration_history_empty")?;
        let root = &chain
            .nodes
            .last()
            .ok_or("task_registration_history_empty")?
            .0;
        Ok(Self {
            head: head.clone(),
            generation: (Selection::from_value(current)? == Selection::Default)
                .then(|| root.clone()),
            members: chain.nodes.iter().map(|(d, _)| d.clone()).collect(),
        })
    }

    pub(super) fn check(&self, prefix: &Path) -> Result<(), String> {
        let contains = |digest: &str| self.members.contains(digest);
        check_scope_membership(
            &audit_state(&root(prefix)?)?,
            false,
            &self.head,
            self.generation.as_deref(),
            Some(&contains),
        )?;
        Ok(())
    }
}
// Bound readers retain their short anchor walk in normal operation. A marker
// or active audit routes through the same scoped check/strict fallback as CLI.
pub(crate) fn check_health(prefix: &Path, snapshot: &Value) -> Result<Option<String>, String> {
    let root = root(prefix)?;
    let lock = lock(&root, false)?;
    if lock.is_none() || path_exists(&root.join(FAILED))? {
        drop(lock);
        return resolve(prefix, snapshot).map(Some);
    }
    Ok(None)
}
fn path(root: &Path, digest: &str) -> Result<PathBuf, String> {
    require_digest(digest)?;
    Ok(root.join(DIRECTORY).join(format!("{}.json", &digest[7..])))
}
fn get(root: &Path, digest: &str) -> Option<Facts> {
    get_read(root, digest, &|p| read_private_file(p, FACTS_MAX).ok())
}

const FACTS_MAX: u64 = 4096;

/// `get`, with the read left to the caller (a request charges it).
fn get_read(root: &Path, digest: &str, read: &dyn Fn(&Path) -> Option<Vec<u8>>) -> Option<Facts> {
    let p = path(root, digest).ok()?;
    strict_dir(p.parent()?, Some(0o700)).ok()?;
    let raw = read(&p)?;
    let v = checkpoint_format::parse_exact(&raw).ok()?;
    let body = &v["body"];
    if v["sha256"].as_str()? != checkpoint_format::digest(&serde_json::to_vec(body).ok()?)
        || body["rule"] != RULE
        || body["head"] != digest
    {
        return None;
    }
    let generation = body["generation"].as_str()?.to_owned();
    require_digest(&generation).ok()?;
    let f = Facts {
        generation,
        nodes: body["nodes"].as_u64()?,
        bytes: body["bytes"].as_u64()?,
        head_bytes: body["head_bytes"].as_u64()?,
    };
    if f.nodes == 0
        || f.nodes > TASK_HISTORY_NODES as u64
        || f.head_bytes == 0
        || f.head_bytes > MAX_CAPSULE_BYTES
        || f.bytes < f.head_bytes
        || f.bytes - f.head_bytes > LIMIT
        || (f.nodes == 1 && (f.generation != digest || f.bytes != f.head_bytes))
    {
        return None;
    }
    Some(f)
}
fn put(root: &Path, digest: &str, facts: &Facts) -> Result<(), String> {
    ensure_private_dir(&root.join(DIRECTORY))?;
    let body = json!({"rule":RULE,"head":digest,"generation":facts.generation,
        "nodes":facts.nodes,"bytes":facts.bytes,"head_bytes":facts.head_bytes});
    let sha = checkpoint_format::digest(&serde_json::to_vec(&body).map_err(|e| e.to_string())?);
    let raw = serde_json::to_vec(&json!({"sha256":sha,"body":body})).map_err(|e| e.to_string())?;
    let mut changed = false;
    atomic_replace(&path(root, digest)?, &raw, &mut changed)
}
fn parent(capsule: &Value) -> Result<Option<&str>, String> {
    if matches!(capsule["lineage"]["kind"].as_str(), Some("resume" | "join")) {
        Ok(Some(
            capsule["lineage"]["parent_capsule_sha256"]
                .as_str()
                .ok_or("task_context_lineage_invalid")?,
        ))
    } else {
        Ok(None)
    }
}
fn extend(child: &str, bytes: u64, parent: Option<&Facts>) -> Result<Facts, String> {
    let facts = match parent {
        None => Facts {
            generation: child.to_owned(),
            nodes: 1,
            bytes,
            head_bytes: bytes,
        },
        Some(p) => Facts {
            generation: p.generation.clone(),
            nodes: p.nodes + 1,
            bytes: p
                .bytes
                .checked_add(bytes)
                .ok_or("task_context_lineage_too_large")?,
            head_bytes: bytes,
        },
    };
    if facts.nodes > TASK_HISTORY_NODES as u64 || facts.bytes - facts.head_bytes > LIMIT {
        return Err("task_context_lineage_too_large".into());
    }
    Ok(facts)
}
// One walk, bounded memory. Audit uses only facts computed from source bytes in
// this invocation; normal reads may stop at a previously verified prefix.
fn walk(
    prefix: &Path,
    head: &str,
    cache: bool,
    sync_sources: bool,
    known: &mut HashMap<String, Facts>,
    observe: &mut dyn FnMut(&str, &Value),
) -> Result<Facts, String> {
    let root = root(prefix)?;
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    let mut at = head.to_owned();
    let mut remaining = LIMIT;
    let mut suffix = loop {
        if pending.len() >= TASK_HISTORY_NODES || !seen.insert(at.clone()) {
            return Err("task_context_lineage_too_large".into());
        }
        if let Some(facts) = known
            .get(&at)
            .cloned()
            .or_else(|| cache.then(|| get(&root, &at)).flatten())
        {
            crate::timing::count("generation.hits", 1);
            break Some(facts);
        }
        crate::timing::count("generation.source_reads", 1);
        let (raw, capsule) = transfer::read_verified_object(prefix, &at)?;
        let bytes = raw.len() as u64;
        crate::timing::count("generation.source_bytes", bytes);
        if !pending.is_empty() {
            remaining = remaining
                .checked_sub(bytes)
                .ok_or("task_context_lineage_too_large")?;
        }
        // Read-only fallback never publishes facts, so need not sync sources.
        if sync_sources {
            let source = capsule_read_path(prefix, &at)?;
            let f = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(source)
                .map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        observe(&at, &capsule);
        let next = parent(&capsule)?.map(str::to_owned);
        pending.push((at, bytes));
        match next {
            Some(p) => at = p,
            None => break None,
        }
    };
    for (digest, bytes) in pending.into_iter().rev() {
        let f = extend(&digest, bytes, suffix.as_ref())?;
        known.insert(digest, f.clone());
        suffix = Some(f);
    }
    suffix.ok_or_else(|| "task_context_lineage_invalid".into())
}

/// Diagnostic identity without creating locks, syncing or publishing views.
/// Sticky audit failures still apply; every fact here comes from originals.
pub(crate) fn resolve_readonly(prefix: &Path, snapshot: &Value) -> Result<String, String> {
    let head = snapshot["digest"]
        .as_str()
        .ok_or("task_context_snapshot_invalid")?;
    let root = root(prefix)?;
    let mut known = HashMap::new();
    let state = audit_state(&root)?;
    let result = walk(prefix, head, false, false, &mut known, &mut |_, _| {})?;
    for state in [state, audit_state(&root)?] {
        check_scope(&state, false, head, Some(&result.generation), Some(&known))?;
    }
    Ok(result.generation)
}

/// Import admission may use the same verified derived facts as the hot path,
/// but must not create locks or publish views for a refused envelope. A missing
/// view takes the existing strict walk; explicit audit remains byte-complete.
/// The caller has already verified the anchor capsule and its scope.
pub(crate) fn resolve_import(prefix: &Path, snapshot: &Value) -> Result<String, String> {
    let head = snapshot["digest"]
        .as_str()
        .ok_or("task_context_snapshot_invalid")?;
    require_digest(head)?;
    let root = root(prefix)?;
    let path = root.join(LOCK);
    let (guard, auditing) = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(f) => {
            validate_open_regular(&path, &f, 0o600)?;
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
                (Some(Lock(f)), false)
            } else {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EWOULDBLOCK) {
                    return Err(format!("task_generation_lock:{e}"));
                }
                (None, true)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, false),
        Err(e) => return Err(format!("task_generation_lock:{e}")),
    };
    let state = audit_state(&root)?;
    let cached = get(&root, head);
    let strict = check_scope(
        &state,
        auditing,
        head,
        cached.as_ref().map(|f| f.generation.as_str()),
        None,
    )?;
    if guard.is_some() && !strict {
        if let Some(f) = cached {
            crate::timing::count("generation.hits", 1);
            return Ok(f.generation);
        }
    }
    let mut known = HashMap::new();
    let result = walk(prefix, head, false, false, &mut known, &mut |_, _| {})?;
    for state in [state, audit_state(&root)?] {
        check_scope(
            &state,
            auditing,
            head,
            Some(&result.generation),
            Some(&known),
        )?;
    }
    Ok(result.generation)
}

/// Caller already verified its selected head and immediate parent edges. The
/// persistent lookup replaces the historical root walk, not that admission.
pub(crate) fn resolve(prefix: &Path, snapshot: &Value) -> Result<String, String> {
    let _span = crate::timing::span("work.default_generation");
    resolve_untimed(prefix, snapshot)
}

fn resolve_untimed(prefix: &Path, snapshot: &Value) -> Result<String, String> {
    for key in [
        "generation.hits",
        "generation.rebuilds",
        "generation.source_reads",
        "generation.source_bytes",
    ] {
        crate::timing::count(key, 0);
    }
    let head = snapshot["digest"]
        .as_str()
        .ok_or("task_context_snapshot_invalid")?;
    require_digest(head)?;
    let root = root(prefix)?;
    let guard = lock(&root, false)?;
    let auditing = guard.is_none();
    let state = audit_state(&root)?;
    let cached = get(&root, head);
    let strict = check_scope(
        &state,
        auditing,
        head,
        cached.as_ref().map(|f| f.generation.as_str()),
        None,
    )?;
    if auditing || strict {
        crate::timing::count("generation.audit_fallbacks", 1);
        let mut known = HashMap::new();
        let result = walk(prefix, head, false, false, &mut known, &mut |_, _| {}).map_err(|e| {
            if strict {
                format!("{}:{e}", required())
            } else {
                e
            }
        })?;
        check_scope(
            &state,
            auditing,
            head,
            Some(&result.generation),
            Some(&known),
        )?;
        // Audit may have discovered damage while the independent read ran.
        let after_guard = lock(&root, false)?;
        check_scope(
            &audit_state(&root)?,
            after_guard.is_none(),
            head,
            Some(&result.generation),
            Some(&known),
        )?;
        if !auditing {
            // A cold independent generation can become warm even while an
            // unrelated failure awaits repair. Each original is synced first.
            crate::timing::count("generation.rebuilds", 1);
            settle(prefix, &root, known);
        }
        return Ok(result.generation);
    }
    if let Some(f) = cached {
        crate::timing::count("generation.hits", 1);
        return Ok(f.generation);
    }
    // Non-blocking single builder per head; hot hits never take this lock.
    let building = root.join(BUILDS);
    ensure_private_dir(&building)?;
    let _builder = lock_path(&building.join(&head[7..]), true)?
        .ok_or("task_generation_rebuilding:retry start")?;
    if let Some(f) = get(&root, head) {
        crate::timing::count("generation.hits", 1);
        return Ok(f.generation);
    }
    crate::timing::count("generation.rebuilds", 1);
    let mut known = HashMap::new();
    let result = walk(prefix, head, true, false, &mut known, &mut |_, _| {})?;
    settle(prefix, &root, known);
    Ok(result.generation)
}

/// Publish rebuilt facts root first, each original durable before its fact.
/// An interrupted rebuild (a host timeout killing the process, a failed write)
/// leaves a contiguous prefix from the root, and the next walk stops there
/// instead of starting over. A fact never outlives its original's bytes.
///
/// Originals are made durable in batches: every file is handed to the device
/// (`fsync`), then one barrier at the end of the batch makes the device keep
/// them all, and only then are that batch's facts written. On macOS the
/// barrier is `F_FULLFSYNC`, which flushes the drive's whole write cache, so
/// one per batch and device gives the same durability as one per file at a
/// fraction of the cost. Elsewhere `fsync` is already the barrier.
const SETTLE_BATCH: usize = 64;
fn settle(prefix: &Path, root: &Path, known: HashMap<String, Facts>) {
    let mut ordered: Vec<_> = known.into_iter().collect();
    ordered.sort_by_key(|(_, facts)| facts.nodes);
    for batch in ordered.chunks(SETTLE_BATCH) {
        let durable = (|| -> Result<(), String> {
            // One barrier per device: an archived original may live on
            // another volume, whose cache this batch's barrier must reach too.
            let mut last: HashMap<u64, File> = HashMap::new();
            for (digest, _) in batch {
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(capsule_read_path(prefix, digest)?)
                    .map_err(|e| e.to_string())?;
                hand_to_device(&file)?;
                let device = file.metadata().map_err(|e| e.to_string())?.dev();
                last.insert(device, file);
            }
            for file in last.values() {
                crate::timing::count("generation.settle_barriers", 1);
                // sync_all is the full barrier on every platform.
                file.sync_all().map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        if durable.is_err()
            || batch
                .iter()
                .any(|(digest, facts)| put(root, digest, facts).is_err())
        {
            crate::timing::count("generation.publication_failures", 1);
            break;
        }
    }
}

// Plain fsync: on macOS it reaches the drive but not through its write cache
// (the batch barrier does that); on other platforms it is the full sync.
fn hand_to_device(file: &File) -> Result<(), String> {
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

/// Fork/join publication admission may take the lineage root from the
/// parent's cached fact instead of walking the chain under the selection lock.
/// None means cold, audit active, a sticky or legacy scope, or a failed
/// cross-check: the caller keeps its strict chain walk. These facts carry no
/// parent-fact digest. Correctness rests on the deterministic rule, keys that
/// are capsule digests, the scoped audit, the verified root read below and the
/// work_id cross-check, which refuses a root that belongs to another task.
pub(crate) fn publication_root(prefix: &Path, capsule: &Value) -> Option<(String, Value)> {
    let head = parent(capsule).ok()??;
    let dir = root(prefix).ok()?;
    let generation = {
        let _guard = lock(&dir, false).ok()??;
        let state = audit_state(&dir).ok()?;
        let facts = get(&dir, head)?;
        if check_scope(&state, false, head, Some(&facts.generation), None).ok()? {
            return None;
        }
        facts.generation
    };
    let origin = read_verified_digest(prefix, &generation).ok()?;
    if parent(&origin).ok()?.is_some() {
        return None;
    }
    let same_task = origin["work_id"] == capsule["work_id"]
        || (capsule.get("task_address").is_some()
            && repo_task::resolver::node_claim(&prefix.join("workspace-checkpoints"), capsule)
                .ok()
                .is_some_and(|claim| match origin["work_id"].as_str() {
                    Some(id) => claim.facts()["source_work_id"].as_str() == Some(id),
                    None => claim.facts()["generation"] == generation.as_str(),
                }));
    same_task.then_some((generation, origin))
}

/// Best effort and outside the selection lock: settle a cold parent so the
/// next admission reads its root without a walk. Explicit tasks have no other
/// rebuilding reader. Never fails a save; skipped while an audit runs or any
/// audit marker exists, where strict reads own the state.
pub(crate) fn warm(prefix: &Path, capsule: &Value) {
    let _span = crate::timing::span("generation.warm");
    let Ok(Some(head)) = parent(capsule) else {
        return;
    };
    let Ok(dir) = root(prefix) else {
        return;
    };
    {
        let Ok(Some(_guard)) = lock(&dir, false) else {
            return;
        };
        if get(&dir, head).is_some()
            || !matches!(path_exists(&dir.join(FAILED)), Ok(false))
            || oversize(&dir, head)
        {
            return;
        }
    }
    // Too large is monotone: a head above a known oversize parent is oversize.
    // One read instead of re-walking hundreds of MiB on every save.
    if let Ok(capsule) = read_verified_digest(prefix, head) {
        if parent(&capsule)
            .ok()
            .flatten()
            .is_some_and(|up| oversize(&dir, up))
        {
            crate::timing::count("generation.warm_oversize", 1);
            mark_oversize(&dir, head);
            return;
        }
    }
    match resolve_untimed(prefix, &json!({ "digest": head })) {
        Ok(_) => {}
        Err(e) if e.contains("task_context_lineage_too_large") => {
            crate::timing::count("generation.warm_oversize", 1);
            mark_oversize(&dir, head);
        }
        Err(_) => crate::timing::count("generation.warm_failures", 1),
    }
}

// Disposable negative fact beside the facts; names this rule's limits (see
// `extend`), so a binary with other limits ignores it. Never read by audit.
fn oversize_mark() -> String {
    format!("{RULE} oversize nodes>{TASK_HISTORY_NODES} bytes>{LIMIT}\n")
}
fn oversize_path(root: &Path, digest: &str) -> Option<PathBuf> {
    require_digest(digest).ok()?;
    Some(
        root.join(DIRECTORY)
            .join(format!("{}.oversize", &digest[7..])),
    )
}
fn oversize(root: &Path, digest: &str) -> bool {
    oversize_path(root, digest)
        .and_then(|p| read_private_file(&p, 256).ok())
        .is_some_and(|raw| raw == oversize_mark().as_bytes())
}
fn mark_oversize(root: &Path, digest: &str) {
    let Some(path) = oversize_path(root, digest) else {
        return;
    };
    let mut changed = false;
    let _ = ensure_private_dir(&root.join(DIRECTORY))
        .and_then(|_| atomic_replace(&path, oversize_mark().as_bytes(), &mut changed));
}

/// No historical scan under the selection lock. A cold parent is settled by
/// the next ordinary read; losing a derived write cannot undo a source save.
pub(super) fn published(prefix: &Path, digest: &str, capsule: &Value, bytes: u64) {
    let result = (|| -> Result<(), String> {
        let root = root(prefix)?;
        let _lock = lock(&root, false)?.ok_or("generation_audit_busy")?;
        let p = match parent(capsule)? {
            Some(parent) => Some(get(&root, parent).ok_or("generation_parent_cold")?),
            None => None,
        };
        let f = extend(digest, bytes, p.as_ref())?;
        if check_scope(
            &audit_state(&root)?,
            false,
            digest,
            Some(&f.generation),
            None,
        )? {
            return Err(required());
        }
        let source = capsule_read_path(prefix, digest)?;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(source)
            .and_then(|file| file.sync_all())
            .map_err(|e| e.to_string())?;
        put(&root, digest, &f)
    })();
    if result.is_err() {
        crate::timing::count("generation.publication_skips", 1);
    } else {
        history::published(prefix, digest, capsule);
        view::published(prefix, digest, capsule);
    }
}

/// Diagnostic caller: recheck every cached coverage head from original bytes.
/// First failure remains outside the disposable cache until a successful audit
/// also rechecks that head, even when the user has removed all cached views.
pub fn audit(prefix: &Path) -> Result<Value, String> {
    let root = root(prefix)?;
    let _lock = lock(&root, true)?.ok_or("task_generation_busy:retry audit")?;
    let mut state = audit_state(&root)?;
    // A persisted pending entry with no live auditor represents interruption.
    if let Some(pending) = state.pending.take() {
        if !state.failures.iter().any(|s| s.head == pending.head) {
            state.failures.push(pending);
        }
    }
    let mut heads = std::collections::BTreeSet::new();
    let failed_heads: Vec<_> = state.failures.iter().map(|s| s.head.clone()).collect();
    heads.extend(failed_heads.iter().cloned());
    let dir = root.join(DIRECTORY);
    if path_exists(&dir)? {
        strict_dir(&dir, Some(0o700))?;
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
                continue;
            };
            let head = format!("sha256:{id}");
            require_digest(&head)?;
            heads.insert(head);
        }
    }
    let count = heads.len();
    // Retry remembered failures first; never overwrite one with an unrelated
    // in-progress head if this audit itself crashes.
    for head in &failed_heads {
        heads.remove(head);
    }
    let ordered = failed_heads.into_iter().chain(heads);
    let mut known = HashMap::new();
    let mut extracts = HashMap::new();
    for head in ordered {
        let generation = state
            .failures
            .iter()
            .find(|s| s.head == head)
            .and_then(|s| s.generation.clone())
            .or_else(|| get(&root, &head).map(|f| f.generation));
        state.pending = Some(AuditScope {
            head: head.clone(),
            generation,
        });
        write_audit_state(&root, &state)?;
        let result = walk(
            prefix,
            &head,
            false,
            true,
            &mut known,
            &mut |digest, capsule| {
                extracts.insert(
                    digest.to_owned(),
                    history::extract(capsule).and_then(|h| Ok((h, view::extract(capsule)?))),
                );
            },
        )
        .and_then(|actual| {
            if get(&root, &head).is_some_and(|old| old != actual) {
                // A mismatching view cannot choose the generation we suspend.
                state.pending.as_mut().unwrap().generation = Some(actual.generation);
                Err("derived_facts_mismatch".into())
            } else {
                Ok(actual)
            }
        });
        if let Err(e) = result {
            let pending = state.pending.take().unwrap();
            if !state.failures.iter().any(|s| s.head == head) {
                state.failures.push(pending);
            }
            write_audit_state(&root, &state)?;
            return Err(format!("task_generation_audit_failed:{e}"));
        }
        state.failures.retain(|s| s.head != head);
        state.pending = None;
        write_audit_state(&root, &state)?;
    }
    // The history facts of the same nodes, against the same original bytes.
    // Any failure is remembered at the capsule it was found at; the repair is
    // removing the disposable history view (it is rebuilt from the originals)
    // and a passing audit.
    let mut audited = HashMap::new();
    let mut viewed = HashMap::new();
    let mut failure = None;
    for (digest, extract) in extracts {
        match (known.get(&digest), extract) {
            (Some(facts), Ok((history, view))) => {
                viewed.insert(digest.clone(), (facts.nodes, view));
                audited.insert(digest, (facts.nodes, history));
            }
            (Some(_), Err(e)) => failure = Some((digest, e)),
            (None, _) => {}
        }
    }
    let failure = failure
        .map(|f| (f, history::SUB))
        .or_else(|| {
            history::audit(&root, &audited)
                .err()
                .map(|f| (f, history::SUB))
        })
        .or_else(|| view::audit(&root, &viewed).err().map(|f| (f, view::SUB)));
    if let Some(((head, e), view_name)) = failure {
        if !head.is_empty() && !state.failures.iter().any(|s| s.head == head) {
            let generation = known.get(&head).map(|f| f.generation.clone());
            state.failures.push(AuditScope {
                head: head.clone(),
                generation,
            });
            write_audit_state(&root, &state)?;
        }
        return Err(format!(
            "task_generation_audit_failed:{e}:{head}:remove {DIRECTORY}/{view_name} and run memory audit-generation"
        ));
    }
    for (head, facts) in &known {
        put(&root, head, facts)?;
    }
    Ok(
        json!({"result":"pass","scope":"cached generation heads and remembered audit heads",
        "heads":count,"nodes":known.len(),"rule":RULE,"source":"original bytes"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint_store::tests::{capsule, raw, test_prefix};
    fn fixture(n: usize) -> (PathBuf, Vec<String>, Value) {
        let p = test_prefix("generation");
        ensure_private_dir(&p.join("workspace-checkpoints")).unwrap();
        let mut c = capsule("/repo/work", "root");
        let mut ids = vec![];
        for i in 0..n {
            c["summary"] = json!(format!("node {i}"));
            if let Some(parent) = ids.last() {
                c["lineage"] = json!({"kind":"resume","parent_capsule_sha256":parent,
                    "parent_head":"b".repeat(40)});
            }
            let bytes = raw(&c);
            let id = checkpoint_format::digest(&bytes);
            let file = capsule_path_for_digest(&p.join("workspace-checkpoints"), &id).unwrap();
            ensure_private_dir(file.parent().unwrap()).unwrap();
            write_exclusive(&file, &bytes).unwrap();
            ids.push(id);
        }
        let snapshot = json!({"digest":ids.last().unwrap(), "capsule":c});
        (p, ids, snapshot)
    }
    #[test]
    fn import_reuses_warm_facts_but_cannot_wash_audit_failure() {
        let (p, ids, snapshot) = fixture(12);
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        let r = root(&p).unwrap();
        let old = capsule_path_for_digest(&r, &ids[0]).unwrap();
        fs::write(&old, b"damaged historical bytes").unwrap();
        // Import uses the settled root, not another O(history) hot walk.
        assert_eq!(resolve_import(&p, &snapshot).unwrap(), ids[0]);
        assert!(audit(&p).is_err());
        assert!(resolve_import(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        fs::remove_dir_all(r.join(DIRECTORY)).unwrap();
        assert!(resolve_import(&p, &snapshot).is_err());
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn import_cold_read_is_readonly_and_active_audit_uses_originals() {
        let (p, ids, snapshot) = fixture(4);
        let r = root(&p).unwrap();
        assert_eq!(resolve_import(&p, &snapshot).unwrap(), ids[0]);
        assert!(!r.join(LOCK).exists());
        assert!(!r.join(DIRECTORY).exists());
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        let _guard = lock(&r, true).unwrap().unwrap();
        write_audit_state(
            &r,
            &AuditState {
                failures: vec![],
                pending: Some(AuditScope {
                    head: ids[3].clone(),
                    generation: Some(ids[0].clone()),
                }),
            },
        )
        .unwrap();
        assert_eq!(resolve_import(&p, &snapshot).unwrap(), ids[0]);
        let old = capsule_path_for_digest(&r, &ids[0]).unwrap();
        fs::write(old, b"damaged during audit").unwrap();
        assert!(resolve_import(&p, &snapshot).is_err());
        fs::remove_dir_all(p).unwrap();
    }

    #[test]
    fn warm_root_and_new_tail_use_persistent_prefix() {
        let (p, ids, snapshot) = fixture(12);
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        let r = root(&p).unwrap();
        assert_eq!(get(&r, &ids[11]).unwrap().nodes, 12);
        // Historical bytes are trusted in hot mode, not silently re-audited.
        let old = capsule_path_for_digest(&r, &ids[0]).unwrap();
        let original = fs::read(&old).unwrap();
        fs::write(&old, b"damaged historical bytes").unwrap();
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        let mut c = snapshot["capsule"].clone();
        c["lineage"]["parent_capsule_sha256"] = json!(ids[11]);
        c["summary"] = json!("new tail");
        let bytes = raw(&c);
        let d = checkpoint_format::digest(&bytes);
        let file = capsule_path_for_digest(&r, &d).unwrap();
        ensure_private_dir(file.parent().unwrap()).unwrap();
        write_exclusive(&file, &bytes).unwrap();
        published(&p, &d, &c, bytes.len() as u64);
        assert_eq!(get(&r, &d).unwrap().nodes, 13);
        // Audit sees the corrupt source; dropping only views cannot wash it.
        assert!(audit(&p).unwrap_err().contains("audit_failed"));
        fs::remove_dir_all(r.join(DIRECTORY)).unwrap();
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        assert!(audit(&p).is_err());
        fs::write(old, original).unwrap();
        assert_eq!(audit(&p).unwrap()["result"], "pass");
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn cold_missing_source_is_not_cached_as_a_root() {
        let (p, ids, snapshot) = fixture(4);
        let r = root(&p).unwrap();
        fs::remove_file(capsule_path_for_digest(&r, &ids[1]).unwrap()).unwrap();
        assert!(resolve(&p, &snapshot).is_err());
        assert!(get(&r, &ids[3]).is_none());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn damaged_projection_rebuilds_and_other_generation_is_separate() {
        let (p, ids, snapshot) = fixture(4);
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        let r = root(&p).unwrap();
        fs::write(path(&r, &ids[3]).unwrap(), b"not json").unwrap();
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        assert_eq!(get(&r, &ids[3]).unwrap().nodes, 4);
        let c = capsule("/repo/work", "new independent task");
        let bytes = raw(&c);
        let id = checkpoint_format::digest(&bytes);
        let file = capsule_path_for_digest(&r, &id).unwrap();
        ensure_private_dir(file.parent().unwrap()).unwrap();
        write_exclusive(&file, &bytes).unwrap();
        published(&p, &id, &c, bytes.len() as u64);
        assert_eq!(resolve(&p, &json!({"digest":id,"capsule":c})).unwrap(), id);
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn failed_derived_write_does_not_fail_published_source() {
        let (p, ids, snapshot) = fixture(1);
        let r = root(&p).unwrap();
        write_exclusive(&r.join(DIRECTORY), b"blocked view directory").unwrap();
        published(
            &p,
            &ids[0],
            &snapshot["capsule"],
            raw(&snapshot["capsule"]).len() as u64,
        );
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        assert_eq!(
            read_verified_digest(&p, &ids[0]).unwrap(),
            snapshot["capsule"]
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn depth_and_byte_budgets_apply_to_cached_prefixes() {
        let root_id = format!("sha256:{}", "a".repeat(64));
        let id = format!("sha256:{}", "b".repeat(64));
        let mut f = Facts {
            generation: root_id,
            nodes: TASK_HISTORY_NODES as u64,
            bytes: 10000,
            head_bytes: 10,
        };
        assert!(extend(&id, 10, Some(&f)).is_err());
        f.nodes = TASK_HISTORY_NODES as u64 - 1;
        assert!(
            extend(&id, 10, Some(&f)).is_ok(),
            "the last node within the limit"
        );
        f.nodes = 2;
        f.bytes = LIMIT;
        assert!(extend(&id, 10, Some(&f)).is_ok());
        f.bytes += 1;
        assert!(extend(&id, 10, Some(&f)).is_err());
    }
    #[test]
    fn a_cold_head_has_one_nonblocking_builder_but_warm_reads_continue() {
        let (p, ids, snapshot) = fixture(3);
        let r = root(&p).unwrap();
        let dir = r.join(".task-generation-builds-v1");
        ensure_private_dir(&dir).unwrap();
        let builder = lock_path(&dir.join(&ids[2][7..]), true).unwrap().unwrap();
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .starts_with("task_generation_rebuilding"));
        drop(builder);
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        let _builder = lock_path(&dir.join(&ids[2][7..]), true).unwrap().unwrap();
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn publication_does_not_wait_for_an_audit() {
        let (p, ids, snapshot) = fixture(1);
        let r = root(&p).unwrap();
        let _audit = lock(&r, true).unwrap().unwrap();
        published(
            &p,
            &ids[0],
            &snapshot["capsule"],
            raw(&snapshot["capsule"]).len() as u64,
        );
        assert!(get(&r, &ids[0]).is_none());
        assert_eq!(
            read_verified_digest(&p, &ids[0]).unwrap(),
            snapshot["capsule"]
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn audit_lock_never_waits_for_active_reader() {
        let (p, _, _) = fixture(1);
        let r = root(&p).unwrap();
        let _reader = lock(&r, false).unwrap().unwrap();
        assert!(audit(&p).unwrap_err().starts_with("task_generation_busy"));
        assert!(!r.join(FAILED).exists());
        fs::remove_dir_all(p).unwrap();
    }
    fn independent(p: &Path) -> (String, Value) {
        let c = capsule("/repo/work", "other generation");
        let bytes = raw(&c);
        let d = checkpoint_format::digest(&bytes);
        let file = capsule_path_for_digest(&root(p).unwrap(), &d).unwrap();
        ensure_private_dir(file.parent().unwrap()).unwrap();
        write_exclusive(&file, &bytes).unwrap();
        (d.clone(), json!({"digest":d,"capsule":c}))
    }
    #[test]
    fn failed_generation_does_not_poison_independent_tasks_or_anchors() {
        let (p, ids, snapshot) = fixture(4);
        resolve(&p, &snapshot).unwrap();
        let (other, independent) = independent(&p);
        resolve(&p, &independent).unwrap();
        let r = root(&p).unwrap();
        let old = capsule_path_for_digest(&r, &ids[0]).unwrap();
        let original = fs::read(&old).unwrap();
        fs::write(&old, b"damaged").unwrap();
        assert!(audit(&p).is_err());
        assert_eq!(resolve(&p, &independent).unwrap(), other);
        assert_eq!(
            crate::work_selection::default_generation_from(
                &p,
                &independent,
                Some((&other, &other))
            )
            .unwrap(),
            other
        );
        assert!(crate::work_selection::default_generation_from(
            &p,
            &snapshot,
            Some((&ids[3], &ids[0]))
        )
        .unwrap_err()
        .contains("audit_required"));
        fs::remove_dir_all(r.join(DIRECTORY)).unwrap();
        assert_eq!(resolve(&p, &independent).unwrap(), other);
        fs::write(&old, original).unwrap();
        // Repair alone and deleting the cache do not reset known failure.
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        assert_eq!(audit(&p).unwrap()["result"], "pass");
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn live_audit_falls_back_to_originals_without_publishing() {
        let (p, ids, snapshot) = fixture(4);
        let r = root(&p).unwrap();
        let guard = lock(&r, true).unwrap().unwrap();
        write_audit_state(
            &r,
            &AuditState {
                failures: vec![],
                pending: Some(AuditScope {
                    head: ids[3].clone(),
                    generation: Some(ids[0].clone()),
                }),
            },
        )
        .unwrap();
        let before = fs::read(r.join(FAILED)).unwrap();
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        assert_eq!(
            crate::work_selection::default_generation_from(&p, &snapshot, Some((&ids[3], &ids[0])))
                .unwrap(),
            ids[0]
        );
        assert!(!r.join(DIRECTORY).exists());
        assert_eq!(fs::read(r.join(FAILED)).unwrap(), before);
        // A completed original-byte read does not mask damage on a later read.
        fs::write(capsule_path_for_digest(&r, &ids[0]).unwrap(), b"damaged").unwrap();
        assert!(resolve(&p, &snapshot).is_err());
        drop(guard);
        // With no live auditor, pending means interrupted and remains sticky.
        assert!(resolve(&p, &snapshot).is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn live_audit_cannot_hide_an_existing_failure() {
        let (p, ids, snapshot) = fixture(3);
        resolve(&p, &snapshot).unwrap();
        let r = root(&p).unwrap();
        let (other, _) = independent(&p);
        let _guard = lock(&r, true).unwrap().unwrap();
        write_audit_state(
            &r,
            &AuditState {
                failures: vec![AuditScope {
                    head: ids[2].clone(),
                    generation: Some(ids[0].clone()),
                }],
                pending: Some(AuditScope {
                    head: other.clone(),
                    generation: Some(other),
                }),
            },
        )
        .unwrap();
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn legacy_unscoped_marker_requires_original_membership_not_global_refusal() {
        let (p, ids, snapshot) = fixture(3);
        resolve(&p, &snapshot).unwrap();
        let r = root(&p).unwrap();
        write_exclusive(
            &r.join(FAILED),
            &serde_json::to_vec(&json!({"rule":RULE,"head":ids[1]})).unwrap(),
        )
        .unwrap();
        let (other, independent) = independent(&p);
        assert_eq!(resolve(&p, &independent).unwrap(), other);
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        fs::remove_dir_all(r.join(DIRECTORY)).unwrap();
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        assert_eq!(audit(&p).unwrap()["result"], "pass");
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn interrupted_retry_preserves_all_previously_known_failures() {
        let (p, ids, snapshot) = fixture(3);
        resolve(&p, &snapshot).unwrap();
        let r = root(&p).unwrap();
        let (other, independent) = independent(&p);
        resolve(&p, &independent).unwrap();
        write_audit_state(
            &r,
            &AuditState {
                failures: vec![AuditScope {
                    head: ids[2].clone(),
                    generation: Some(ids[0].clone()),
                }],
                pending: Some(AuditScope {
                    head: other.clone(),
                    generation: Some(other.clone()),
                }),
            },
        )
        .unwrap();
        fs::write(capsule_path_for_digest(&r, &ids[0]).unwrap(), b"damaged").unwrap();
        assert!(audit(&p).is_err());
        let state = audit_state(&r).unwrap();
        assert!(state.failures.iter().any(|s| s.head == ids[2]));
        assert!(state.failures.iter().any(|s| s.head == other));
        assert!(resolve(&p, &independent)
            .unwrap_err()
            .contains("audit_required"));
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn malformed_marker_never_silently_clears_failure() {
        let (p, _, snapshot) = fixture(1);
        let r = root(&p).unwrap();
        write_exclusive(&r.join(FAILED), b"{}").unwrap();
        assert!(resolve(&p, &snapshot).is_err());
        assert!(audit(&p).is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn mismatching_view_cannot_suspend_the_wrong_generation() {
        let (p, ids, snapshot) = fixture(3);
        resolve(&p, &snapshot).unwrap();
        let r = root(&p).unwrap();
        let (other, independent) = independent(&p);
        resolve(&p, &independent).unwrap();
        let mut wrong = get(&r, &ids[2]).unwrap();
        wrong.generation = other.clone();
        put(&r, &ids[2], &wrong).unwrap();
        assert!(audit(&p).unwrap_err().contains("derived_facts_mismatch"));
        assert_eq!(
            audit_state(&r).unwrap().failures[0].generation.as_deref(),
            Some(ids[0].as_str())
        );
        assert_eq!(resolve(&p, &independent).unwrap(), other);
        fs::remove_file(path(&r, &ids[2]).unwrap()).unwrap();
        assert!(resolve(&p, &snapshot)
            .unwrap_err()
            .contains("audit_required"));
        assert_eq!(audit(&p).unwrap()["result"], "pass");
        assert_eq!(resolve(&p, &snapshot).unwrap(), ids[0]);
        fs::remove_dir_all(p).unwrap();
    }
}
