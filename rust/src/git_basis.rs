//! Workspace basis observation: Git, and the dataset basis (a directory whose
//! own `cord-basis.json` claims it; see `dataset_basis`). Each public entry
//! answers for a dataset first; everything else is Git. A manifest anywhere
//! else in a Git worktree (its top, or the directory a Git path starts from)
//! is still refused rather than silently read as Git.
//!
//! Every Git child inherits the caller's environment and resolves `git` through
//! `PATH`. Capture is bounded to 64 MiB stdout / 1 MiB stderr and every child has
//! a 20-second deadline. Unsupported path forms are rejected instead of being
//! omitted from `touched_files`.
use crate::checkpoint_format::{digest, python_json, validate_identity};
use crate::dataset_basis;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

const GIT_DEADLINE: Duration = Duration::from_secs(20);
const MAX_STDOUT: u64 = 64 * 1024 * 1024;
const MAX_STDERR: u64 = 1024 * 1024;
const MAX_TOUCHED: usize = 4096;

struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Bounded probe used before hot-path admission, including host hooks.
pub fn is_workspace(workspace: &Path) -> Result<bool, String> {
    if dataset_basis::detect(workspace) {
        return Ok(true);
    }
    let r = git_run(workspace, os_args(&["rev-parse", "--is-inside-work-tree"]))?;
    if r.status.success() {
        return Ok(r.stdout == b"true\n");
    }
    if String::from_utf8_lossy(&r.stderr).contains("not a git repository") {
        return Ok(false);
    }
    Err("workspace_git_unverifiable".into())
}

struct Facts {
    identity: Value,
    top: PathBuf,
    dirty_paths: BTreeSet<String>,
    untracked_paths: BTreeSet<String>,
}

struct FullHeader {
    scope: WorkspaceScope,
    head: String,
    branch: Option<String>,
}

#[derive(Debug)]
struct ParsedFullHeader {
    top: String,
    common: String,
    git_dir: String,
    head: String,
    branch: Option<String>,
}

/// In-process worktree top: the nearest ancestor holding a `.git` entry (a
/// directory, or a file for linked worktrees). No Git child. `None` when there
/// is none, or when GIT_DIR / GIT_WORK_TREE redirect discovery (callers then
/// take the full, Git-observed path).
pub fn find_top(start: &Path) -> Option<PathBuf> {
    if std::env::var_os("GIT_DIR").is_some() || std::env::var_os("GIT_WORK_TREE").is_some() {
        return None;
    }
    let mut dir = fs::canonicalize(start).ok()?;
    loop {
        match fs::symlink_metadata(dir.join(".git")) {
            Ok(m) if m.is_dir() || m.is_file() => return Some(dir),
            _ => {}
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// In-process layout of a worktree whose top is `top`: (git_dir, common_dir).
/// `.git` directory, or a `gitdir:` file for linked worktrees; `commondir`
/// honoured. `None` for anything unusual — callers then ask Git.
fn layout(top: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot = top.join(".git");
    let meta = fs::symlink_metadata(&dot).ok()?;
    let git_dir = if meta.is_dir() {
        dot
    } else if meta.is_file() {
        let text = fs::read_to_string(&dot).ok()?;
        let target = text
            .strip_prefix("gitdir: ")?
            .trim_end_matches(['\n', '\r']);
        let target = Path::new(target);
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            top.join(target)
        }
    } else {
        return None;
    };
    let git_dir = fs::canonicalize(git_dir).ok()?;
    let common = match fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => {
            let c = Path::new(text.trim_end_matches(['\n', '\r']));
            fs::canonicalize(if c.is_absolute() {
                c.to_path_buf()
            } else {
                git_dir.join(c)
            })
            .ok()?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
        Err(_) => return None,
    };
    // Only the default object format is read in-process; anything else
    // (sha256, reftable, unknown extensions) takes the Git-observed path.
    let config = fs::read_to_string(common.join("config")).ok()?;
    let lower = config.to_ascii_lowercase();
    if lower.contains("objectformat") || lower.contains("refstorage") {
        return None;
    }
    Some((git_dir, common))
}

/// HEAD as (commit oid, symbolic ref) read from files: loose ref, then
/// packed-refs. `None` when it cannot be decided without Git.
pub fn head_fast(top: &Path) -> Option<(String, Option<String>)> {
    let (git_dir, common) = layout(top)?;
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim_end_matches(['\n', '\r']);
    if let Some(name) = head.strip_prefix("ref: ") {
        if !name.starts_with("refs/") || name.contains("..") {
            return None;
        }
        for base in [&git_dir, &common] {
            if let Ok(text) = fs::read_to_string(base.join(name)) {
                let oid = text.trim();
                return (require_oid(oid).is_ok()).then(|| (oid.to_owned(), Some(name.to_owned())));
            }
        }
        let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
        for line in packed.lines() {
            if let Some((oid, refname)) = line.split_once(' ') {
                if refname == name && require_oid(oid).is_ok() {
                    return Some((oid.to_owned(), Some(name.to_owned())));
                }
            }
        }
        None
    } else {
        require_oid(head).ok()?;
        Some((head.to_owned(), None))
    }
}

/// Scope (repository, worktree, fingerprint) with no Git child when the
/// layout is ordinary and the root commits are already memoized in this
/// process; otherwise one `rev-list` for the roots. Falls back to the
/// Git-observed probe for anything unusual. The full observation that
/// follows still validates everything through Git.
pub fn scope_fast(workspace: &Path) -> Result<Option<WorkspaceScope>, String> {
    let _timing = crate::timing::span("git.scope_fast");
    if dataset_basis::detect(workspace) {
        return dataset_scope(workspace).map(Some);
    }
    let Some(top) = find_top(workspace) else {
        return probe_scope(workspace);
    };
    let Some((git_dir, common)) = layout(&top) else {
        return probe_scope(workspace);
    };
    let (Some(t), Some(c), Some(g)) = (top.to_str(), common.to_str(), git_dir.to_str()) else {
        return probe_scope(workspace);
    };
    canonical_input_dir(workspace)?;
    reject_non_git_basis(&top)?;
    scope_from_paths(t, c, g).map(Some)
}

/// Observed repository/worktree ownership only. This is deliberately not a
/// checkpoint identity: it cannot attest HEAD, dirty bytes, or basis validity.
pub struct WorkspaceScope {
    stable: Value,
    top: PathBuf,
}

impl WorkspaceScope {
    pub fn stable(&self) -> &Value {
        &self.stable
    }
    pub fn workspace(&self) -> &Path {
        &self.top
    }
}

pub fn observe_scope(workspace: &Path) -> Result<WorkspaceScope, String> {
    let _timing = crate::timing::span("git.observe_scope");
    if dataset_basis::detect(workspace) {
        return dataset_scope(workspace);
    }
    let workspace = canonical_input_dir(workspace)?;
    reject_non_git_basis(&workspace)?;
    let paths = git_success(
        &workspace,
        os_args(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--git-dir",
            "--show-object-format",
        ]),
    )?;
    let text = utf8(&paths.stdout, "git_path_non_utf8")?;
    let lines: Vec<_> = text.lines().collect();
    if lines.len() != 4 || lines.iter().any(|line| line.is_empty()) {
        return Err("git_unavailable".into());
    }
    require_object_format(lines[3])?;
    scope_from_paths(lines[0], lines[1], lines[2])
}

/// Classify and observe scope in one Git invocation. Classification still
/// precedes input-path validation: non-worktree hooks retain their no-op path,
/// while a terminal symlink into a repository remains rejected. This does not
/// observe HEAD or replace the independent pre-effect scope recheck.
pub fn probe_scope(workspace: &Path) -> Result<Option<WorkspaceScope>, String> {
    if dataset_basis::detect(workspace) {
        return dataset_scope(workspace).map(Some);
    }
    let output = git_run(
        workspace,
        os_args(&[
            "rev-parse",
            "--is-inside-work-tree",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--git-dir",
            "--show-object-format",
        ]),
    )?;
    // A bare repository emits false before --show-toplevel fails. The old
    // standalone classification already returned false in that situation.
    if output.stdout.starts_with(b"false\n") {
        return Ok(None);
    }
    if !output.stdout.starts_with(b"true\n") {
        if !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("not a git repository")
        {
            return Ok(None);
        }
        return Err("workspace_git_unverifiable".into());
    }
    let workspace = canonical_input_dir(workspace)?;
    reject_non_git_basis(&workspace)?;
    if !output.status.success() {
        return Err("git_command_failed".into());
    }
    let text = utf8(&output.stdout, "git_path_non_utf8")?;
    let lines: Vec<_> = text.lines().collect();
    if lines.len() != 5 || lines.iter().any(|line| line.is_empty()) {
        return Err("git_unavailable".into());
    }
    require_object_format(lines[4])?;
    scope_from_paths(lines[1], lines[2], lines[3]).map(Some)
}

/// This repository's roots (algorithm v2), walked at most once per state of
/// its refs: memoized in this process and cached under the prefix.
fn repository_roots(top: &Path, common: &Path) -> Result<Vec<String>, String> {
    let state = refs_state(common);
    let memo = roots_memo().lock().ok().and_then(|m| {
        m.get(common)
            .filter(|(key, _)| Some(key) == state.as_ref())
            .map(|(_, roots)| roots.clone())
    });
    let roots = match memo.or_else(|| roots_cached(common)) {
        Some(roots) => roots,
        None => {
            // Read the refs state before asking Git, so a ref moving during
            // the query can only make the cache miss next time, never lie.
            let roots = read_roots(top, roots_args(), MANAGEMENT_READ.get())?;
            if let Some(state) = &state {
                roots_store(common, state, &roots);
            }
            roots
        }
    };
    if let (Some(state), Ok(mut m)) = (state, roots_memo().lock()) {
        m.insert(common.to_path_buf(), (state, roots.clone()));
    }
    Ok(roots)
}

fn scope_from_paths(
    top_text: &str,
    common_text: &str,
    git_dir_text: &str,
) -> Result<WorkspaceScope, String> {
    let top = canonical_git_dir(Path::new(top_text))?;
    let common = canonical_git_dir(Path::new(common_text))?;
    let git_dir = canonical_git_dir(Path::new(git_dir_text))?;
    reject_non_git_basis(&top)?;
    let roots = repository_roots(&top, &common)?;
    let common_text = path_text_utf8(&common)?;
    let stable_for = |roots: &[String]| -> Result<Value, String> {
        let mut seed = common_text.as_bytes().to_vec();
        seed.push(0);
        seed.extend_from_slice(roots.join("\0").as_bytes());
        let stable = json!({"repository_common_dir":common_text,
            "repository_fingerprint":digest(&seed),"workspace":path_text_utf8(&top)?,
            "worktree_git_dir":path_text_utf8(&git_dir)?});
        crate::checkpoint_format::stable_scope_digest(&stable)?;
        Ok(stable)
    };
    let stable = stable_for(&roots)?;
    // A workspace recorded under v1 (the stash counted) keeps that identity
    // until it is migrated; the store decides, from its own records.
    if let (Some(legacy), Some(resolver)) = (legacy_roots(&top, &common, &roots)?, RESOLVER.get()) {
        let legacy = stable_for(&legacy)?;
        if resolver(&stable, &legacy) {
            return Ok(WorkspaceScope {
                stable: legacy,
                top,
            });
        }
    }
    Ok(WorkspaceScope { stable, top })
}

/// The v1 roots (v2 plus the stash entry's), only when they differ from v2.
fn legacy_roots(
    top: &Path,
    common: &Path,
    roots: &[String],
) -> Result<Option<Vec<String>>, String> {
    let Some(stash) = stash_ref_state(common) else {
        return Ok(None);
    };
    static MEMO: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, (Vec<u8>, Vec<String>)>>> =
        std::sync::OnceLock::new();
    let memo = MEMO.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()));
    let cached = memo.lock().ok().and_then(|m| {
        m.get(common)
            .filter(|(key, _)| *key == stash)
            .map(|(_, r)| r.clone())
    });
    let extra = match cached {
        Some(extra) => extra,
        None => {
            let extra = read_roots(top, stash_roots_args(), MANAGEMENT_READ.get())?;
            if let Ok(mut m) = memo.lock() {
                m.insert(common.to_path_buf(), (stash, extra.clone()));
            }
            extra
        }
    };
    let mut all: Vec<String> = roots.iter().chain(&extra).cloned().collect();
    all.sort();
    all.dedup();
    Ok((all.as_slice() != roots).then_some(all))
}

/// The stash ref's own bytes (loose file, or its packed line), if it exists.
fn stash_ref_state(common: &Path) -> Option<Vec<u8>> {
    if let Ok(bytes) = fs::read(common.join("refs").join("stash")) {
        return Some(bytes);
    }
    let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
    packed
        .lines()
        .find(|line| line.ends_with(" refs/stash"))
        .map(|line| line.as_bytes().to_vec())
}

/// Both fingerprints of the workspace, without the store's choice: (v2, v1
/// when it differs). For the identity migration's preview only.
pub fn fingerprint_candidates(workspace: &Path) -> Result<(Value, Option<Value>), String> {
    let top = git_workspace(workspace)?;
    let (git_dir, common) = layout(&top).ok_or_else(|| "git_unavailable".to_string())?;
    let roots = read_roots(&top, roots_args(), MANAGEMENT_READ.get())?;
    let common_text = path_text_utf8(&canonical_git_dir(&common)?)?;
    let stable_for = |roots: &[String]| -> Result<Value, String> {
        let mut seed = common_text.as_bytes().to_vec();
        seed.push(0);
        seed.extend_from_slice(roots.join("\0").as_bytes());
        Ok(json!({"repository_common_dir":common_text,
            "repository_fingerprint":digest(&seed),"workspace":path_text_utf8(&top)?,
            "worktree_git_dir":path_text_utf8(&canonical_git_dir(&git_dir)?)?}))
    };
    let legacy = legacy_roots(&top, &canonical_git_dir(&common)?, &roots)?;
    Ok((
        stable_for(&roots)?,
        legacy.as_deref().map(stable_for).transpose()?,
    ))
}

/// Same-repository proof for an identity rotation: the HEAD a checkpoint
/// recorded is still a commit here and every root it descends from is one of
/// this repository's roots (stash included). A different repository at the
/// same path does not have that commit; a shallow or partial clone may not
/// have it locally, and is refused rather than fetched or guessed.
pub fn proves_same_repository(workspace: &Path, recorded_head: &str) -> Result<bool, String> {
    require_oid(recorded_head)?;
    let heads = BTreeSet::from([recorded_head.to_owned()]);
    Ok(!heads_of_this_repository(workspace, &heads)?.is_empty())
}

/// The recorded HEADs whose history is provably this repository's, judged
/// only from objects already here: nothing is fetched, and a HEAD that is
/// absent is omitted. An incomplete walk fails the proof for the batch.
pub fn heads_of_this_repository(
    workspace: &Path,
    heads: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    let top = git_workspace(workspace)?;
    let asked: Vec<&String> = heads.iter().filter(|h| require_oid(h).is_ok()).collect();
    if asked.is_empty() {
        return Ok(BTreeSet::new());
    }
    let input = asked
        .iter()
        .map(|head| format!("{head}\n"))
        .collect::<String>();
    // `--missing` is what keeps Git from fetching an absent object here; a
    // batch `cat-file` would ask the promisor remote for each one.
    let output = git_spawn(
        &top,
        os_args(&[
            "rev-list",
            "--no-walk=unsorted",
            "--ignore-missing",
            "--missing=allow-any",
            "--stdin",
        ]),
        Some(input.into_bytes()),
        true,
    )?;
    if !output.status.success() {
        return Err("repository_history_unverifiable".into());
    }
    let commits: BTreeSet<&str> = utf8(&output.stdout, "git_output_non_utf8")?
        .lines()
        .collect();
    let present: Vec<&String> = asked
        .into_iter()
        .filter(|head| commits.contains(head.as_str()))
        .collect();
    if present.is_empty() {
        return Ok(BTreeSet::new());
    }
    let common = canonical_git_dir(&layout(&top).ok_or("git_unavailable")?.1)?;
    let mut all = repository_roots(&top, &common)?;
    if stash_ref_state(&common).is_some() {
        all.extend(read_roots(&top, stash_roots_args(), true)?);
    }
    let within = |heads: &[&String]| -> Result<bool, String> {
        let mut args = os_args(&["rev-list", "--max-parents=0"]);
        args.extend(heads.iter().map(|head| OsString::from(head.as_str())));
        let own = read_roots(&top, args, true)?;
        Ok(!own.is_empty() && own.iter().all(|root| all.contains(root)))
    };
    if within(&present)? {
        return Ok(present.into_iter().cloned().collect());
    }
    let mut proven = BTreeSet::new();
    for head in present {
        if within(&[head])? {
            proven.insert(head.clone());
        }
    }
    Ok(proven)
}

fn dataset_scope(workspace: &Path) -> Result<WorkspaceScope, String> {
    let (stable, top) = dataset_basis::stable(workspace)?;
    crate::checkpoint_format::stable_scope_digest(&stable)?;
    Ok(WorkspaceScope { stable, top })
}

pub(crate) fn repository_may_omit_commits(workspace: &Path) -> Result<bool, String> {
    let shallow = git_success(
        workspace,
        os_args(&["rev-parse", "--is-shallow-repository"]),
    )?;
    if shallow.stdout != b"false\n" {
        return Ok(true);
    }
    let config = git_run(
        workspace,
        os_args(&[
            "config",
            "--get-regexp",
            r"^(extensions\.partialclone|remote\..*\.(partialclonefilter|promisor))$",
        ]),
    )?;
    match config.status.code() {
        Some(1) => Ok(false),
        Some(0) => Ok(String::from_utf8_lossy(&config.stdout).lines().any(|line| {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            !key.ends_with(".promisor") || !matches!(value, "false" | "no" | "off" | "0")
        })),
        _ => Err("repository_history_unverifiable".into()),
    }
}

pub(crate) fn relocation_head(workspace: &Path) -> Result<String, String> {
    let unknown = "repository_history_unverifiable";
    if git_success(
        workspace,
        os_args(&["rev-parse", "--is-shallow-repository"]),
    )?
    .stdout
        != b"false\n"
    {
        return Err(unknown.into());
    }
    let raw = git_success(workspace, os_args(&["rev-parse", "--verify", "HEAD"]))?;
    let head = utf8(&raw.stdout, unknown)?.trim();
    require_oid(head)?;
    Ok(head.to_owned())
}

/// The old checkout can be gone even though the path still contains a directory.
pub(crate) fn relocation_source_is_live(
    source: &Path,
    destination: &Path,
    heads: &BTreeSet<String>,
) -> Result<bool, String> {
    let unknown = "repository_history_unverifiable";
    let _local = LocalHistoryRead::enter();
    if !source.is_absolute() || heads.is_empty() {
        return Err(unknown.into());
    }
    let mut path = PathBuf::new();
    for component in source.components() {
        if !matches!(
            component,
            std::path::Component::RootDir | std::path::Component::Normal(_)
        ) {
            return Err(unknown.into());
        }
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_symlink() => return Err(unknown.into()),
            Ok(meta) if !meta.is_dir() => return Ok(false),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(unknown.into()),
        }
    }
    match fs::symlink_metadata(source.join(".git")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Ok(meta) if meta.is_dir() || meta.is_file() => (),
        _ => return Err(unknown.into()),
    }
    if git_workspace(source).map_err(|_| unknown)? != source {
        return Err(unknown.into());
    }
    for repo in [source, destination] {
        if git_success(repo, os_args(&["rev-parse", "--is-shallow-repository"]))?.stdout
            != b"false\n"
        {
            return Err(unknown.into());
        }
    }
    let mut args = os_args(&["rev-list", "--max-parents=0"]);
    for head in heads {
        require_oid(head)?;
        args.push(OsString::from(head));
    }
    let recorded = read_roots(destination, args, true)?;
    let mut here = roots_args();
    here.push(OsString::from("HEAD"));
    let seen = read_roots(source, here, true)?;
    if recorded.is_empty() || seen.is_empty() {
        return Err(unknown.into());
    }
    Ok(recorded.iter().any(|root| seen.binary_search(root).is_ok()))
}

/// Full basis observation without touched-file hashing (read-side recheck).
pub fn identity(workspace: &Path) -> Result<Value, String> {
    if dataset_basis::detect(workspace) {
        return dataset_basis::identity(workspace);
    }
    Ok(facts(workspace)?.identity)
}

/// Inspect the current identity and the files on which a checkpoint rests (a
/// dataset lists its files in its manifest: none).
pub fn inspect(workspace: &Path, parent_head: Option<&str>) -> Result<Value, String> {
    if let Some(parent) = parent_head {
        require_oid(parent)?;
    }
    if dataset_basis::detect(workspace) {
        return Ok(json!({"identity": dataset_basis::identity(workspace)?, "touched_files": null}));
    }
    let facts = facts(workspace)?;
    let touched_files = touched(&facts, parent_head)?;
    Ok(json!({"identity": facts.identity, "touched_files": touched_files}))
}

/// Read-side projection facts. Failed path queries are not empty-success.
pub fn projection_observation(workspace: &Path, saved_head: Option<&str>) -> Result<Value, String> {
    if dataset_basis::detect(workspace) {
        let identity = dataset_basis::identity(workspace)?;
        let facts = dataset_basis::fresh(workspace)?;
        return Ok(json!({"identity":identity, "changed_paths":[], "facts":facts}));
    }
    // Let Git resolve upstream configuration (including global/worktree includes).
    // One traversal yields both directions; a failed query is classified below.
    let mut jobs = vec![
        os_args(&["status", "--porcelain"]),
        os_args(&["rev-parse", "--short", "HEAD"]),
        os_args(&["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]),
    ];
    // Slice A (找准工作树): where this worktree stands against the remote
    // default branch, from local refs only (never a fetch).
    jobs.push(os_args(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]));
    let (facts, mut extras) = facts_with(workspace, jobs)?;
    let default_ref_raw = extras.pop().ok_or("git_command_failed")??;
    let upstream_raw = extras.pop().ok_or("git_command_failed")??;
    let counts = if upstream_raw.status.success() {
        utf8(&upstream_raw.stdout, "git_output_non_utf8")?
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let (upstream, upstream_behind) =
        if counts.len() == 2 && counts.iter().all(|n| n.parse::<u64>().is_ok()) {
            (Some(counts[0].clone()), Some(counts[1].clone()))
        } else {
            (None, None)
        };
    let default_full_ref = if default_ref_raw.status.success() {
        let name = utf8(&default_ref_raw.stdout, "git_output_non_utf8")?
            .trim()
            .to_owned();
        name.starts_with("refs/remotes/").then_some(name)
    } else {
        None
    };
    // Never resolve the abbreviated display name: a local branch/tag can shadow it.
    let default_behind = default_full_ref.as_ref().and_then(|name| {
        git_success(
            &facts.top,
            os_args(&["rev-list", "--count", &format!("HEAD..{name}")]),
        )
        .ok()
        .and_then(|out| {
            utf8(&out.stdout, "git_output_non_utf8")
                .ok()
                .map(|s| s.trim().to_owned())
        })
    });
    let default_status = if default_behind.is_some() {
        "available"
    } else if default_ref_raw.status.code() == Some(1) {
        // No remote at all is not applicable; a configured remote with a missing
        // local default reference is unknown. Honor Git's include/config rules.
        match git_run(&facts.top, os_args(&["remote"])) {
            Ok(out) if out.status.success() && out.stdout.is_empty() => "not_applicable",
            Ok(out) if out.status.success() => "missing",
            _ => "unavailable",
        }
    } else {
        "unavailable"
    };
    let default_ref = default_full_ref
        .as_deref()
        .and_then(|name| name.strip_prefix("refs/remotes/"));
    let short_raw = extras.pop().ok_or("git_command_failed")??;
    let status_raw = extras.pop().ok_or("git_command_failed")??;
    let mut paths = facts.dirty_paths.clone();
    paths.extend(facts.untracked_paths.iter().cloned());
    if let Some(saved) = saved_head {
        require_oid(saved)?;
        if facts.identity["head"] != saved {
            paths.extend(nul_paths(
                &git_success(
                    &facts.top,
                    os_args(&["diff", "--name-only", "--no-renames", "-z", saved, "HEAD"]),
                )?
                .stdout,
            )?);
        }
    }
    if !status_raw.status.success() || !short_raw.status.success() {
        return Err("git_command_failed".into());
    }
    let status = status_raw;
    let dirty = utf8(&status.stdout, "git_output_non_utf8")?
        .lines()
        .filter(|s| !s.trim().is_empty())
        .count();
    let short = short_raw;
    // A failed rev-list does not prove that no upstream was configured. Ask Git
    // for the merge configuration only on that exceptional path (includes honored).
    let upstream_status = if upstream_behind.is_some() {
        "available"
    } else if let Some(branch) = facts.identity["branch_ref"]
        .as_str()
        .and_then(|name| name.strip_prefix("refs/heads/"))
    {
        match git_run(
            &facts.top,
            os_args(&["config", "--get", &format!("branch.{branch}.merge")]),
        ) {
            Ok(out) if out.status.code() == Some(1) => "not_configured",
            _ => "unavailable",
        }
    } else {
        "not_configured"
    };
    let branch = facts.identity["branch_ref"]
        .as_str()
        .map(|s| s.strip_prefix("refs/heads/").unwrap_or(s))
        .unwrap_or("HEAD");
    Ok(json!({"identity":facts.identity, "changed_paths":paths,
        "facts":{"basis":"git", "branch":branch, "head":facts.identity["head"],
            "head_short":utf8(&short.stdout,"git_output_non_utf8")?.trim(), "dirty":dirty, "upstream":upstream,
            "upstream_behind":upstream_behind, "upstream_status":upstream_status,
            "default_ref":default_ref, "default_behind":default_behind, "default_status":default_status}}))
}

/// Add only committed-path movement to an already observed projection. The
/// caller must still reobserve the full identity before returning the result.
pub fn projection_with_saved_head(observed: &Value, saved_head: &str) -> Result<Value, String> {
    require_oid(saved_head)?;
    let identity = &observed["identity"];
    validate_identity(identity)?;
    let mut result = observed.clone();
    // A dataset has no per-path history between versions.
    if identity["head"] == saved_head || dataset_basis::owns(identity) {
        return Ok(result);
    }
    let workspace = Path::new(
        identity["workspace"]
            .as_str()
            .ok_or("git_observation_invalid")?,
    );
    let mut paths: BTreeSet<String> = observed["changed_paths"]
        .as_array()
        .ok_or("git_observation_invalid")?
        .iter()
        .map(|p| {
            p.as_str()
                .map(str::to_owned)
                .ok_or("git_observation_invalid")
        })
        .collect::<Result<_, _>>()?;
    paths.extend(nul_paths(
        &git_success(
            workspace,
            os_args(&[
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                saved_head,
                "HEAD",
            ]),
        )?
        .stdout,
    )?);
    result["changed_paths"] = json!(paths);
    Ok(result)
}

/// Whether `descendant` moves forward from `ancestor`, including equivalent
/// content carried through squash, rebase, or a reworded amend.
pub fn is_ancestor(workspace: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let workspace = git_workspace(workspace)?;
    is_ancestor_at(&workspace, ancestor, descendant)
}

/// `is_ancestor` for a top already established by a Git observation.
fn is_ancestor_at(workspace: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    require_oid(ancestor)?;
    require_oid(descendant)?;
    let workspace = workspace.to_path_buf();

    match git_status(
        &workspace,
        os_args(&["merge-base", "--is-ancestor", ancestor, descendant]),
    )? {
        0 => return Ok(true),
        1 => {}
        _ => return Err("git_command_failed".into()),
    }

    // A rewind is never forward, even if both commits happen to have the same
    // tree or the older line once held all of the newer line's blobs.
    match git_status(
        &workspace,
        os_args(&["merge-base", "--is-ancestor", descendant, ancestor]),
    )? {
        0 => return Ok(false),
        1 => {}
        _ => return Err("git_command_failed".into()),
    }

    contains(&workspace, ancestor, descendant)
}

/// How the current basis relates to a saved one (combined plan G, §9.2).
/// `same`, `forward`, `rewind` and `diverged` keep the same stable identity;
/// `unrelated` has both commits readable but no common history; `unverifiable`
/// means the saved commit or the question cannot be answered here. A dataset
/// is `dataset`: versions carry no order, and D1 already keeps such a task.
pub fn basis_relation(expected: &Value, actual: &Value) -> Result<&'static str, String> {
    validate_identity(expected)?;
    validate_identity(actual)?;
    if stable_identity(expected)? != stable_identity(actual)? {
        return Ok("identity_drift");
    }
    if dataset_basis::owns(actual) {
        return Ok("dataset");
    }
    git_head_relation(expected, actual)
}

/// Called only after the store verifies repository task registration. This
/// still checks repository identity and commit reachability at the requested
/// attachment; it does not relax managed execution's physical-world checks.
pub(crate) fn registered_relation(
    expected: &Value,
    actual: &Value,
) -> Result<&'static str, String> {
    validate_identity(expected)?;
    validate_identity(actual)?;
    if dataset_basis::owns(expected)
        || dataset_basis::owns(actual)
        || expected["repository_common_dir"] != actual["repository_common_dir"]
        || expected["repository_fingerprint"] != actual["repository_fingerprint"]
    {
        return Ok("identity_drift");
    }
    git_head_relation(expected, actual)
}

fn git_head_relation(expected: &Value, actual: &Value) -> Result<&'static str, String> {
    let saved = expected["head"]
        .as_str()
        .ok_or_else(|| "capsule_identity_invalid".to_string())?;
    let current = actual["head"]
        .as_str()
        .ok_or_else(|| "capsule_identity_invalid".to_string())?;
    if saved == current {
        return Ok("same");
    }
    let top = Path::new(
        actual["workspace"]
            .as_str()
            .ok_or_else(|| "capsule_identity_invalid".to_string())?,
    );
    require_oid(saved)?;
    require_oid(current)?;
    // A saved commit that is gone (collected, or absent from a shallow
    // clone) cannot be placed: never read as "no change".
    let commit = format!("{saved}^{{commit}}");
    if git_status(top, os_args(&["cat-file", "-e", &commit]))? != 0 {
        return Ok("unverifiable");
    }
    match is_ancestor_at(top, saved, current) {
        Ok(true) => return Ok("forward"),
        Ok(false) => {}
        Err(_) => return Ok("unverifiable"),
    }
    match git_status(
        top,
        os_args(&["merge-base", "--is-ancestor", current, saved]),
    )? {
        0 => return Ok("rewind"),
        1 => {}
        _ => return Ok("unverifiable"),
    }
    Ok(
        match git_status(top, os_args(&["merge-base", saved, current]))? {
            0 => "diverged",
            1 => "unrelated",
            _ => "unverifiable",
        },
    )
}

/// The continuation view of `basis_lost` (save, inherit, start): a branch
/// switch, rebase or reset in the same workspace keeps the task, and the
/// conclusions tied to the old basis keep their own basis (marked by the
/// projection). Managed execution, verification conditions and fork/join keep
/// the strict `basis_lost`.
pub fn continuation_lost(expected: &Value, actual: &Value) -> Result<Option<String>, String> {
    Ok(match basis_relation(expected, actual)? {
        "identity_drift" => Some("workspace_identity_drift".into()),
        "unrelated" => Some("workspace_head_unrelated".into()),
        "unverifiable" => Some("workspace_head_unverifiable".into()),
        _ => None,
    })
}

/// Return the invariant violation that makes a saved basis unusable.
pub fn basis_lost(
    workspace: &Path,
    expected: &Value,
    actual: &Value,
) -> Result<Option<String>, String> {
    validate_identity(expected)?;
    validate_identity(actual)?;
    if stable_identity(expected)? != stable_identity(actual)? {
        return Ok(Some("workspace_identity_drift".into()));
    }

    let saved = expected["head"]
        .as_str()
        .ok_or_else(|| "capsule_identity_invalid".to_string())?;
    let current = actual["head"]
        .as_str()
        .ok_or_else(|| "capsule_identity_invalid".to_string())?;
    // Equal heads need no ancestry question. `actual` was just observed and
    // validated by Git (top, object format), so a moved head asks Git from
    // that observed top without re-establishing it.
    let _ = workspace;
    // D1 (system plan step 7): a new version of the same dataset is a moved
    // basis, not a lost one. The task stays readable, its obligations and
    // structure stay in force, and what was concluded against the old version
    // (stage, evidence, experience) is marked for recheck by the projection.
    // Another dataset at the same path is identity drift (above); a version
    // seen earlier in this task is said by the projection (rollback), since
    // dataset versions carry no order.
    if dataset_basis::owns(actual) {
        return Ok(None);
    }
    let top = Path::new(
        actual["workspace"]
            .as_str()
            .ok_or_else(|| "capsule_identity_invalid".to_string())?,
    );
    if saved != current && !is_ancestor_at(top, saved, current)? {
        return Ok(Some("workspace_head_drift".into()));
    }
    Ok(None)
}

/// Describe basis movement after the caller has established that no saved
/// content was lost. This function is intentionally descriptive only.
/// `relation` (from `basis_relation`) says how the head moved; `forward` is
/// true for a forward move or an unchanged commit, never for a rewind or a
/// divergence.
pub fn basis_moved(expected: &Value, actual: &Value, relation: Option<&str>) -> Option<Value> {
    let same_head = expected.get("head") == actual.get("head");
    let same_dirty = expected.get("dirty_fingerprint") == actual.get("dirty_fingerprint");
    let same_line = expected.get("branch_ref") == actual.get("branch_ref");
    if same_head && same_dirty && same_line {
        return None;
    }

    let reason = if !same_head {
        "workspace_head_drift"
    } else if !same_dirty {
        "workspace_dirty_drift"
    } else {
        "workspace_branch_drift"
    };
    let mut moved = Map::new();
    moved.insert("reason".into(), Value::String(reason.into()));
    moved.insert(
        "saved_head".into(),
        Value::String(short_head(expected.get("head"))),
    );
    moved.insert(
        "current_head".into(),
        Value::String(short_head(actual.get("head"))),
    );
    // Same commit with the working tree or the ref moved on is still not a
    // step back; a rewind or another line never reads as forward.
    moved.insert(
        "forward".into(),
        Value::Bool(matches!(relation, Some("forward" | "same"))),
    );
    if let Some(relation) = relation {
        moved.insert("relation".into(), Value::String(relation.into()));
    }
    if !same_line {
        moved.insert(
            "saved_line".into(),
            expected.get("branch_ref").cloned().unwrap_or(Value::Null),
        );
        moved.insert(
            "current_line".into(),
            actual.get("branch_ref").cloned().unwrap_or(Value::Null),
        );
    }
    Some(Value::Object(moved))
}

fn facts(workspace: &Path) -> Result<Facts, String> {
    Ok(facts_with(workspace, vec![])?.0)
}

/// Full facts plus `extras` (independent read-only Git queries that only need
/// the worktree top), all in one concurrent batch when the caller is already
/// at the top — the common case. Otherwise the header comes first and the rest
/// run concurrently from the discovered top. Same children, same bytes hashed.
fn facts_with(
    workspace: &Path,
    extras: Vec<Vec<OsString>>,
) -> Result<(Facts, Vec<Result<GitOutput, String>>), String> {
    let body_jobs = || {
        vec![
            // These bytes are hashed exactly as Python's `git diff HEAD --binary`.
            os_args(&["diff", "HEAD", "--binary"]),
            // NUL framing preserves ordinary spaces and Unicode; path forms
            // that cannot be represented safely are explicit candidate errors.
            os_args(&["diff", "--name-only", "--no-renames", "-z", "HEAD"]),
            os_args(&["ls-files", "-o", "--exclude-standard", "-z"]),
        ]
    };
    let at_top = canonical_input_dir(workspace)
        .map(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())
        .unwrap_or(false);
    let (header, mut body) = if at_top {
        let mut jobs = vec![full_header_args()];
        jobs.extend(body_jobs());
        jobs.extend(extras);
        let mut out = git_batch(&canonical_input_dir(workspace)?, jobs);
        let header = header_from(workspace, out.remove(0))?;
        if header.scope.top != canonical_input_dir(workspace)? {
            return Err("git_unavailable".into());
        }
        (header, out)
    } else {
        let header = full_header(workspace)?;
        let mut jobs = body_jobs();
        jobs.extend(extras);
        let out = git_batch(&header.scope.top, jobs);
        (header, out)
    };
    let FullHeader {
        scope,
        head,
        branch,
    } = header;
    let top = scope.top;
    let extras_out = body.split_off(3);
    let mut body = body.into_iter();
    let ok = |r: Option<Result<GitOutput, String>>| -> Result<GitOutput, String> {
        let r = r.ok_or("git_command_failed")??;
        if r.status.success() {
            Ok(r)
        } else {
            Err("git_command_failed".into())
        }
    };
    let tracked = ok(body.next())?.stdout;
    let dirty_paths = nul_paths(&ok(body.next())?.stdout)?;
    let untracked_paths = nul_paths(&ok(body.next())?.stdout)?;
    let mut untracked = Vec::with_capacity(untracked_paths.len());
    for relative in &untracked_paths {
        let path = top.join(relative);
        let (metadata, sha256) = strict_file_digest(&path)?;
        untracked.push(json!({
            "path": relative,
            "mode": mode_string(&metadata)?,
            "size": metadata.len(),
            "sha256": sha256,
        }));
    }

    let diff_hex = digest(&tracked)
        .strip_prefix("sha256:")
        .ok_or_else(|| "digest_invalid".to_string())?
        .to_owned();
    let dirty_body = json!({
        "head": head.clone(),
        "diff_sha256": diff_hex,
        "untracked": untracked,
    });
    let dirty_bytes = python_json(&dirty_body, true, false)?;
    let mut identity = scope.stable;
    identity["branch_ref"] = json!(branch);
    identity["head"] = json!(head);
    identity["dirty_fingerprint"] = json!(digest(&dirty_bytes));
    validate_identity(&identity)?;

    Ok((
        Facts {
            identity,
            top,
            dirty_paths,
            untracked_paths,
        },
        extras_out,
    ))
}

/// Full-basis header only. Scope-only callers deliberately keep using
/// `observe_scope`: ordinary hook admission must not begin observing HEAD.
/// The combined rev-parse removes one child from each full facts observation
/// without dropping repository-format validation or any dirty/path scan.
fn full_header_args() -> Vec<OsString> {
    os_args(&[
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--git-dir",
        "--show-object-format",
        "HEAD^{commit}",
        "--symbolic-full-name",
        "HEAD",
    ])
}

fn full_header(workspace: &Path) -> Result<FullHeader, String> {
    let dir = canonical_input_dir(workspace)?;
    reject_non_git_basis(&dir)?;
    let output = git_run(&dir, full_header_args());
    header_from(workspace, output)
}

fn header_from(workspace: &Path, output: Result<GitOutput, String>) -> Result<FullHeader, String> {
    reject_non_git_basis(&canonical_input_dir(workspace)?)?;
    let output = output?;
    let parsed = parse_full_header(&output.stdout, output.status.success())?;
    Ok(FullHeader {
        scope: scope_from_paths(&parsed.top, &parsed.common, &parsed.git_dir)?,
        head: parsed.head,
        branch: parsed.branch,
    })
}

fn parse_full_header(raw: &[u8], command_succeeded: bool) -> Result<ParsedFullHeader, String> {
    let text = utf8(raw, "git_path_non_utf8")?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 4 || lines[..4].iter().any(|line| line.is_empty()) {
        return Err("git_unavailable".into());
    }
    // Preserve validation order from the old two-command sequence: an
    // unsupported object format wins even when resolving HEAD also failed.
    require_object_format(lines[3])?;
    if !command_succeeded {
        return Err("git_command_failed".into());
    }
    if !(5..=6).contains(&lines.len()) || lines[4].is_empty() {
        return Err("git_unavailable".into());
    }
    let head = lines[4].trim();
    require_oid(head)?;
    let branch = lines
        .get(5)
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && *line != "HEAD")
        .map(str::to_owned);
    Ok(ParsedFullHeader {
        top: lines[0].to_owned(),
        common: lines[1].to_owned(),
        git_dir: lines[2].to_owned(),
        head: head.to_owned(),
        branch,
    })
}

fn require_object_format(format: &str) -> Result<(), String> {
    match format {
        "sha1" => Ok(()),
        "sha256" => Err("git_sha256_repository_unsupported".into()),
        _ => Err("git_object_format_unsupported".into()),
    }
}

fn touched(facts: &Facts, parent_head: Option<&str>) -> Result<Vec<Value>, String> {
    let mut paths = BTreeSet::new();
    if let Some(parent) = parent_head {
        require_oid(parent)?;
        let changed = git_success(
            &facts.top,
            os_args(&["diff", "--name-only", "--no-renames", "-z", parent, "HEAD"]),
        )?;
        paths.extend(nul_paths(&changed.stdout)?);
    } else {
        let parent = git_run(
            &facts.top,
            os_args(&["rev-parse", "--verify", "-q", "HEAD~1"]),
        )?;
        match parent.status.code() {
            Some(0) => {
                let candidate = utf8(&parent.stdout, "git_output_non_utf8")?.trim();
                require_oid(candidate)?;
                let changed = git_success(
                    &facts.top,
                    os_args(&[
                        "diff",
                        "--name-only",
                        "--no-renames",
                        "-z",
                        "HEAD~1",
                        "HEAD",
                    ]),
                )?;
                paths.extend(nul_paths(&changed.stdout)?);
            }
            // `--verify -q HEAD~1` returning one means the first commit has no
            // parent. No other Git failure is converted into an empty result.
            Some(1) => {}
            _ => return Err("git_command_failed".into()),
        }
    }
    paths.extend(facts.dirty_paths.iter().cloned());
    paths.extend(facts.untracked_paths.iter().cloned());
    if paths.len() > MAX_TOUCHED {
        return Err("touched_files_limit".into());
    }

    paths
        .into_iter()
        .map(|relative| {
            let path = facts.top.join(&relative);
            let sha = match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err("git_path_symlink_unsupported".into())
                }
                Ok(metadata) if metadata.is_file() => {
                    let (_, digest) = strict_file_digest(&path)?;
                    Value::String(format!("sha256:{digest}"))
                }
                Ok(_) => {
                    require_canonical_path(&path)?;
                    Value::Null
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
                Err(_) => return Err("git_path_unavailable".into()),
            };
            Ok(json!({"path": relative, "sha256": sha}))
        })
        .collect()
}

fn contains(workspace: &Path, saved: &str, current: &str) -> Result<bool, String> {
    let merge_base = git_run(workspace, os_args(&["merge-base", saved, current]))?;
    let base = match merge_base.status.code() {
        Some(0) => {
            let base = utf8(&merge_base.stdout, "git_output_non_utf8")?.trim();
            require_oid(base)?;
            base.to_owned()
        }
        Some(1) => return Ok(false), // unrelated histories contain no saved line
        _ => return Err("git_command_failed".into()),
    };

    let wanted_raw = git_success(
        workspace,
        os_args(&[
            "diff",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            &base,
            saved,
        ]),
    )?;
    let wanted_entries = raw_diff(&wanted_raw.stdout)?;
    if wanted_entries.is_empty() {
        return Ok(true);
    }
    let mut wanted = BTreeMap::new();
    for (path, blob) in wanted_entries {
        wanted.insert(path, blob);
    }

    let range = format!("{base}..{current}");
    let mut args = os_args(&[
        "log",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--ignore-submodules=none",
        "--format=",
        "-z",
        &range,
        "--",
    ]);
    args.extend(wanted.keys().map(OsString::from));
    let seen_raw = git_success(workspace, args)?;
    let mut seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, blob) in raw_diff(&seen_raw.stdout)? {
        seen.entry(path).or_default().insert(blob);
    }
    Ok(wanted
        .into_iter()
        .all(|(path, blob)| seen.get(&path).is_some_and(|blobs| blobs.contains(&blob))))
}

/// Parse `git diff/log --raw --no-renames -z`: metadata NUL pathname NUL.
fn raw_diff(raw: &[u8]) -> Result<Vec<(String, String)>, String> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let fields: Vec<&[u8]> = raw.split(|byte| *byte == 0).collect();
    if fields.last() != Some(&&b""[..]) || !(fields.len() - 1).is_multiple_of(2) {
        return Err("git_raw_diff_unsupported".into());
    }
    let mut result = Vec::new();
    for pair in fields[..fields.len() - 1].chunks_exact(2) {
        let metadata = utf8(pair[0], "git_output_non_utf8")?;
        if !metadata.starts_with(':') {
            return Err("git_raw_diff_unsupported".into());
        }
        let parts: Vec<&str> = metadata.split_ascii_whitespace().collect();
        if parts.len() != 5 || !parts[4].starts_with(['A', 'C', 'D', 'M', 'T', 'U', 'X', 'B']) {
            return Err("git_raw_diff_unsupported".into());
        }
        let blob = parts[3];
        require_oid_or_zero(blob)?;
        result.push((safe_relative_path(pair[1])?, blob.to_owned()));
    }
    Ok(result)
}

fn stable_identity(value: &Value) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "capsule_identity_invalid".to_string())?;
    Ok(json!({
        "repository_common_dir": object.get("repository_common_dir"),
        "repository_fingerprint": object.get("repository_fingerprint"),
        "workspace": object.get("workspace"),
        "worktree_git_dir": object.get("worktree_git_dir"),
    }))
}

fn git_workspace(workspace: &Path) -> Result<PathBuf, String> {
    let workspace = canonical_input_dir(workspace)?;
    reject_non_git_basis(&workspace)?;
    let top_output = git_success(
        &workspace,
        os_args(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--show-object-format",
        ]),
    )?;
    let text = utf8(&top_output.stdout, "git_path_non_utf8")?;
    let mut lines = text.lines();
    let top = lines.next().ok_or_else(|| "git_unavailable".to_string())?;
    let format = lines.next().ok_or_else(|| "git_unavailable".to_string())?;
    if top.is_empty() || format.is_empty() || lines.next().is_some() {
        return Err("git_unavailable".into());
    }
    let top = canonical_git_dir(Path::new(top))?;
    reject_non_git_basis(&top)?;
    require_object_format(format.trim())?;
    Ok(top)
}

pub(crate) fn reject_non_git_basis(workspace: &Path) -> Result<(), String> {
    let manifest = workspace.join("cord-basis.json");
    match fs::symlink_metadata(&manifest) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err("basis_manifest_symlink_unsupported".into())
        }
        Ok(metadata) if metadata.is_file() => Err("candidate_basis_provider_unsupported".into()),
        Ok(_) => Ok(()),
        Err(_) => Err("basis_manifest_unavailable".into()),
    }
}

fn canonical_input_dir(path: &Path) -> Result<PathBuf, String> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "directory_unavailable".to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("directory_untrusted".into());
    }
    canonical_git_dir(path)
}

fn canonical_git_dir(path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(path).map_err(|_| "directory_unavailable".to_string())?;
    let metadata = fs::metadata(&canonical).map_err(|_| "directory_unavailable".to_string())?;
    if !metadata.is_dir() {
        return Err("directory_untrusted".into());
    }
    path_text_utf8(&canonical)?;
    Ok(canonical)
}

fn require_canonical_path(path: &Path) -> Result<(), String> {
    let canonical = fs::canonicalize(path).map_err(|_| "file_unavailable".to_string())?;
    if canonical != path {
        return Err("file_not_canonical".into());
    }
    Ok(())
}

fn strict_file_digest(path: &Path) -> Result<(fs::Metadata, String), String> {
    let before = fs::symlink_metadata(path).map_err(|_| "file_unavailable".to_string())?;
    if before.file_type().is_symlink() || !before.is_file() {
        return Err("file_untrusted".into());
    }
    require_canonical_path(path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "file_unavailable".to_string())?;
    let metadata = file
        .metadata()
        .map_err(|_| "file_unavailable".to_string())?;
    if !metadata.is_file() || metadata.dev() != before.dev() || metadata.ino() != before.ino() {
        return Err("file_changed_during_inspection".into());
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| "file_unavailable".to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok((metadata, format!("{:x}", hasher.finalize())))
}

#[cfg(unix)]
fn mode_string(metadata: &fs::Metadata) -> Result<String, String> {
    Ok(format!("{:o}", metadata.permissions().mode() & 0o7777))
}

#[cfg(not(unix))]
fn mode_string(_: &fs::Metadata) -> Result<String, String> {
    Err("git_file_mode_unsupported".into())
}

fn nul_paths(raw: &[u8]) -> Result<BTreeSet<String>, String> {
    if raw.is_empty() {
        return Ok(BTreeSet::new());
    }
    if raw.last() != Some(&0) {
        return Err("git_path_output_unsupported".into());
    }
    raw[..raw.len() - 1]
        .split(|byte| *byte == 0)
        .map(safe_relative_path)
        .collect()
}

fn safe_relative_path(raw: &[u8]) -> Result<String, String> {
    let path = std::str::from_utf8(raw).map_err(|_| "git_path_non_utf8".to_string())?;
    if path.is_empty()
        || path.starts_with('/')
        || path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
        || path
            .split('/')
            .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err("git_path_unsupported".into());
    }
    Ok(path.to_owned())
}

fn require_oid(value: &str) -> Result<(), String> {
    if value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err("git_oid_invalid".into())
    }
}

fn require_oid_or_zero(value: &str) -> Result<(), String> {
    require_oid(value)
}

fn short_head(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(12)
        .collect()
}

fn path_text_utf8(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "git_path_non_utf8".to_string())
}

fn utf8<'a>(bytes: &'a [u8], error: &str) -> Result<&'a str, String> {
    std::str::from_utf8(bytes).map_err(|_| error.to_string())
}

fn os_args(parts: &[&str]) -> Vec<OsString> {
    parts.iter().map(OsString::from).collect()
}

fn git_success(workspace: &Path, args: Vec<OsString>) -> Result<GitOutput, String> {
    let output = git_run(workspace, args)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err("git_command_failed".into())
    }
}

fn git_status(workspace: &Path, args: Vec<OsString>) -> Result<i32, String> {
    git_run(workspace, args)?
        .status
        .code()
        .ok_or_else(|| "git_command_failed".into())
}

fn git_run(workspace: &Path, args: Vec<OsString>) -> Result<GitOutput, String> {
    git_run_input(workspace, args, None)
}

/// Bounded local Git plumbing for the explicit transport adapter; no network.
pub(crate) fn transport_git(
    workspace: &Path,
    args: &[&str],
    input: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let mut argv = os_args(&[
        "--no-replace-objects",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgSign=false",
    ]);
    argv.extend(os_args(args));
    let result = git_run_input(workspace, argv, input)?;
    if !result.status.success() {
        return Err("transport_git_failed".into());
    }
    Ok(result.stdout)
}

static LOCAL_TRANSPORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The transfer command's basis probes must not invoke lazy fetch or fsmonitor.
pub(crate) fn local_transport_only() {
    LOCAL_TRANSPORT.store(true, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    static MANAGEMENT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct LocalHistoryRead(bool);

impl LocalHistoryRead {
    pub(crate) fn enter() -> Self {
        Self(MANAGEMENT_READ.replace(true))
    }
}

impl Drop for LocalHistoryRead {
    fn drop(&mut self) {
        MANAGEMENT_READ.set(self.0);
    }
}

fn git_run_input(
    workspace: &Path,
    args: Vec<OsString>,
    input: Option<Vec<u8>>,
) -> Result<GitOutput, String> {
    let local = MANAGEMENT_READ.get() || LOCAL_TRANSPORT.load(std::sync::atomic::Ordering::Relaxed);
    git_spawn(workspace, args, input, local)
}

/// `local_only` refuses every transport, so a partial clone answers from the
/// objects it has instead of fetching the ones it lacks.
fn git_spawn(
    workspace: &Path,
    args: Vec<OsString>,
    input: Option<Vec<u8>>,
    local_only: bool,
) -> Result<GitOutput, String> {
    let deadline = Instant::now() + GIT_DEADLINE;
    let mut command = Command::new("git");
    command.arg("-C").arg(workspace);
    if local_only {
        command
            .args([
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.file.allow=never",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgSign=false",
            ])
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "");
    }
    let mut child = command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "git_unavailable".to_string())?;
    if let Some(bytes) = input {
        let mut stdin = child.stdin.take().ok_or("git_input_unavailable")?;
        thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git_capture_unavailable".to_string())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git_capture_unavailable".to_string())?;
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let (stderr_tx, stderr_rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = stdout_tx.send(read_limited(stdout, MAX_STDOUT));
    });
    thread::spawn(move || {
        let _ = stderr_tx.send(read_limited(stderr, MAX_STDERR));
    });

    let status = loop {
        match child
            .try_wait()
            .map_err(|_| "git_command_failed".to_string())?
        {
            Some(status) => break status,
            // Do not add a fixed 10 ms floor to every short Git subprocess.
            // Keep the same deadline, bounded capture and process reaping.
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(1)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("git_command_timeout".into());
            }
        }
    };
    let stdout = receive_capture(stdout_rx, deadline)?;
    let stderr = receive_capture(stderr_rx, deadline)?;
    Ok(GitOutput {
        status,
        stdout,
        stderr,
    })
}

/// Run independent Git children concurrently from one directory. Wall time
/// is the slowest child, not the sum; each child keeps git_run's deadline,
/// bounded capture and reaping. Results are returned in job order.
fn git_batch(workspace: &Path, jobs: Vec<Vec<OsString>>) -> Vec<Result<GitOutput, String>> {
    thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .into_iter()
            .map(|args| scope.spawn(move || git_run(workspace, args)))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("git_command_failed".into()))
            })
            .collect()
    })
}

/// Reuse roots only for the same code-reference state, including in long-lived callers.
fn roots_memo() -> &'static std::sync::Mutex<BTreeMap<PathBuf, (Vec<u8>, Vec<String>)>> {
    static MEMO: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, (Vec<u8>, Vec<String>)>>> =
        std::sync::OnceLock::new();
    MEMO.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

static CACHE_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Cached roots name the algorithm that produced them: a v1 entry (stash
/// included) is never returned as v2.
const ROOTS_ALGORITHM: &str = "roots-v2";

/// Chooses, for a repository whose v1 and v2 fingerprints differ, whether the
/// workspace keeps the v1 identity its existing checkpoints were recorded
/// under. Installed by the checkpoint store at startup (this module never
/// reads the store); without it every workspace uses v2.
type FingerprintResolver = dyn Fn(&Value, &Value) -> bool + Send + Sync;
static RESOLVER: std::sync::OnceLock<Box<FingerprintResolver>> = std::sync::OnceLock::new();

pub fn set_fingerprint_resolver(resolver: Box<FingerprintResolver>) {
    let _ = RESOLVER.set(resolver);
}

/// Where cross-process observations may be cached (the installer-owned
/// prefix). Without it nothing is cached across processes.
pub fn set_cache_dir(dir: &Path) {
    let _ = CACHE_DIR.set(dir.join("cache").join("git-roots"));
}

/// Every ref `rev-list --all` starts from, as bytes: HEAD of every worktree,
/// loose refs, packed-refs. Root commits can only change when one of these
/// changes. `None` when the layout cannot be read completely in-process.
fn refs_state(common: &Path) -> Option<Vec<u8>> {
    fn walk(dir: &Path, out: &mut Vec<(String, Vec<u8>)>, base: &Path) -> Option<()> {
        let mut entries: Vec<_> = fs::read_dir(dir).ok()?.collect::<Result<_, _>>().ok()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let relative = path.strip_prefix(base).ok()?;
            if relative.starts_with("refs/cord") || relative.to_str().is_some_and(ignored_ref) {
                continue;
            }
            let meta = fs::symlink_metadata(&path).ok()?;
            if meta.is_dir() {
                walk(&path, out, base)?;
            } else if meta.is_file() {
                let name = path.strip_prefix(base).ok()?.to_str()?.to_owned();
                out.push((name, fs::read(&path).ok()?));
            } else {
                return None;
            }
        }
        Some(())
    }
    let mut items = Vec::new();
    for name in ["HEAD", "packed-refs"] {
        match fs::read(common.join(name)) {
            Ok(bytes) if name == "packed-refs" => {
                let mut kept = Vec::new();
                let mut excluded = false;
                for line in std::str::from_utf8(&bytes).ok()?.lines() {
                    if line.starts_with('#') {
                        continue;
                    }
                    if !line.starts_with('^') {
                        let (_, reference) = line.split_once(' ')?;
                        excluded = reference == "refs/cord"
                            || reference.starts_with("refs/cord/")
                            || ignored_ref(reference);
                    }
                    if !excluded {
                        kept.extend_from_slice(line.as_bytes());
                        kept.push(b'\n');
                    }
                }
                if !kept.is_empty() {
                    items.push((name.to_owned(), kept));
                }
            }
            Ok(bytes) => items.push((name.to_owned(), bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    if let Ok(head) = fs::read_to_string(common.join("HEAD")) {
        if head.trim() == "ref: refs/cord" || head.trim().starts_with("ref: refs/cord/") {
            return None;
        }
    }
    walk(&common.join("refs"), &mut items, common)?;
    if let Ok(dir) = fs::read_dir(common.join("worktrees")) {
        let mut names: Vec<_> = dir.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        names.sort();
        for wt in names {
            let head = fs::read(wt.join("HEAD")).ok()?;
            let symbolic = std::str::from_utf8(&head).ok()?.trim();
            if symbolic == "ref: refs/cord" || symbolic.starts_with("ref: refs/cord/") {
                return None;
            }
            items.push((wt.to_str()?.to_owned(), head));
        }
    }
    let mut hasher = Sha256::new();
    for (name, bytes) in items {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Some(format!("{:x}", hasher.finalize()).into_bytes())
}

fn roots_cache_path(common: &Path) -> Option<PathBuf> {
    let dir = CACHE_DIR.get()?;
    let key = format!("{:x}", Sha256::digest(common.to_str()?.as_bytes()));
    Some(dir.join(format!("{key}.json")))
}

fn roots_cached(common: &Path) -> Option<Vec<String>> {
    let state = refs_state(common)?;
    let raw = fs::read(roots_cache_path(common)?).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    if v["common"].as_str()? != common.to_str()?
        || v["algorithm"].as_str()? != ROOTS_ALGORITHM
        || v["refs_state"].as_str()?.as_bytes() != state.as_slice()
    {
        return None;
    }
    let roots: Vec<String> = v["roots"]
        .as_array()?
        .iter()
        .map(|r| r.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    roots
        .iter()
        .all(|r| require_oid(r).is_ok())
        .then_some(roots)
}

fn roots_store(common: &Path, state: &[u8], roots: &[String]) {
    let Some(path) = roots_cache_path(common) else {
        return;
    };
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let body = json!({"common": common.to_str(), "algorithm": ROOTS_ALGORITHM,
        "refs_state": String::from_utf8_lossy(state), "roots": roots});
    let temp = dir.join(format!(
        ".{}.{}.tmp",
        std::process::id(),
        path.file_name().and_then(|n| n.to_str()).unwrap_or("r")
    ));
    if fs::write(&temp, body.to_string()).is_ok() && fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
    }
}

fn read_roots(top: &Path, mut args: Vec<OsString>, local: bool) -> Result<Vec<String>, String> {
    if !local {
        return parse_roots(&git_run(top, args)?);
    }
    // Older Git can start a lazy fetch before a prohibited transport rejects it.
    args.insert(1, OsString::from("--missing=print"));
    let output = git_spawn(top, args, None, true)?;
    parse_roots(&output).map_err(|_| "repository_history_unverifiable".into())
}

fn parse_roots(output: &GitOutput) -> Result<Vec<String>, String> {
    if !output.status.success() {
        // Name the ref Git cannot read instead of failing every save quietly.
        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Some(name) = stderr
            .lines()
            .find_map(|line| line.strip_prefix("fatal: bad object "))
        {
            return Err(format!("git_ref_invalid:{}", name.trim()));
        }
        return Err("git_command_failed".into());
    }
    let mut roots = Vec::new();
    for root in utf8(&output.stdout, "git_output_non_utf8")?
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_oid(root)?;
        roots.push(root.to_owned());
    }
    roots.sort();
    Ok(roots)
}

/// Repository roots, algorithm v2: every ref but Cord's own, the stash and a
/// ref whose name Git itself refuses (a copy named "name 2" next to a real
/// ref). `git stash -u` records untracked files in a parentless commit, so the
/// stash adding or dropping one must not change which repository this is.
fn roots_args() -> Vec<OsString> {
    os_args(&[
        "rev-list",
        "--max-parents=0",
        "--exclude=refs/cord",
        "--exclude=refs/cord/*",
        "--exclude=refs/stash",
        "--exclude=* *",
        "--all",
    ])
}

/// Roots the v1 algorithm also counted: those of the stash entry on top.
fn stash_roots_args() -> Vec<OsString> {
    os_args(&["rev-list", "--max-parents=0", "refs/stash"])
}

/// A ref name the roots algorithm ignores (see `roots_args`).
fn ignored_ref(name: &str) -> bool {
    name == "refs/stash" || name.contains(' ')
}

fn receive_capture(
    receiver: mpsc::Receiver<Result<Vec<u8>, String>>,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|error| match error {
            mpsc::RecvTimeoutError::Timeout => "git_command_timeout".to_string(),
            mpsc::RecvTimeoutError::Disconnected => "git_capture_failed".to_string(),
        })?
}

fn read_limited<R: Read>(reader: R, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "git_capture_failed".to_string())?;
    if bytes.len() as u64 > limit {
        return Err("git_output_limit".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_parent_does_not_prove_a_shorter_candidate_list() {
        let dir = std::env::temp_dir().join(crate::work_selection::new_id().unwrap());
        fs::create_dir(&dir).unwrap();
        let git = |args: &[&str]| {
            String::from_utf8(transport_git(&dir, args, None).unwrap())
                .unwrap()
                .trim()
                .to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        git(&["commit", "--allow-empty", "-qm", "root"]);
        let root = git(&["rev-parse", "HEAD"]);
        let tree = git(&["rev-parse", "HEAD^{tree}"]);
        let parent = git(&["commit-tree", &tree, "-p", &root, "-m", "middle"]);
        let tip = git(&["commit-tree", &tree, "-p", &parent, "-m", "tip"]);
        let heads = BTreeSet::from([root.clone(), tip]);
        assert_eq!(heads_of_this_repository(&dir, &heads).unwrap(), heads);

        let object = dir
            .join(".git/objects")
            .join(&parent[..2])
            .join(&parent[2..]);
        let backup = dir.join("parent-object");
        fs::rename(&object, &backup).unwrap();
        assert!(proves_same_repository(&dir, &root).unwrap());
        assert_eq!(
            heads_of_this_repository(&dir, &heads).unwrap_err(),
            "repository_history_unverifiable"
        );
        fs::rename(backup, object).unwrap();
        assert_eq!(heads_of_this_repository(&dir, &heads).unwrap(), heads);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn transport_refs_do_not_change_basis_but_code_roots_invalidate_live_memo() {
        let dir = std::env::temp_dir().join(crate::work_selection::new_id().unwrap());
        fs::create_dir(&dir).unwrap();
        let git = |args: &[&str]| {
            String::from_utf8(transport_git(&dir, args, None).unwrap())
                .unwrap()
                .trim()
                .to_owned()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.invalid"]);
        fs::write(dir.join("f"), b"code").unwrap();
        git(&["add", "f"]);
        git(&["commit", "-qm", "code"]);
        let base = identity(&dir).unwrap();
        let tree = git(&["rev-parse", "HEAD^{tree}"]);
        let meta = git(&["commit-tree", &tree, "-m", "metadata root"]);
        git(&["update-ref", "refs/cord/local/test", &meta]);
        assert_eq!(identity(&dir).unwrap(), base);
        git(&["pack-refs", "--all", "--prune"]);
        assert_eq!(identity(&dir).unwrap(), base);
        let common = fs::canonicalize(dir.join(".git")).unwrap();
        let before = refs_state(&common);
        git(&["update-ref", "refs/cord/incoming/test", &meta]);
        git(&["pack-refs", "--all", "--prune"]);
        assert_eq!(refs_state(&common), before);
        assert_eq!(identity(&dir).unwrap(), base);
        git(&["update-ref", "refs/heads/other-root", &meta]);
        assert_ne!(
            identity(&dir).unwrap()["repository_fingerprint"],
            base["repository_fingerprint"]
        );
        git(&["update-ref", "-d", "refs/heads/other-root"]);
        assert_eq!(identity(&dir).unwrap(), base);
        git(&["update-ref", "-d", "refs/cord/local/test"]);
        git(&["update-ref", "-d", "refs/cord/incoming/test"]);
        git(&["update-ref", "refs/cord", &meta]);
        assert_eq!(identity(&dir).unwrap(), base);
        git(&["symbolic-ref", "HEAD", "refs/cord"]);
        assert!(refs_state(&common).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oids_are_full_lowercase_sha1_only() {
        assert!(require_oid(&"a".repeat(40)).is_ok());
        for invalid in ["HEAD", "--help", &"A".repeat(40), &"a".repeat(64)] {
            assert!(require_oid(invalid).is_err());
        }
    }

    #[test]
    fn full_header_parser_preserves_attached_and_detached_head() {
        let oid = "a".repeat(40);
        let attached = format!("/top\n/common\n/git-dir\nsha1\n{oid}\nrefs/heads/main\n");
        let parsed = parse_full_header(attached.as_bytes(), true).unwrap();
        assert_eq!(parsed.top, "/top");
        assert_eq!(parsed.common, "/common");
        assert_eq!(parsed.git_dir, "/git-dir");
        assert_eq!(parsed.head, oid);
        assert_eq!(parsed.branch.as_deref(), Some("refs/heads/main"));

        for detached in [
            format!("/top\n/common\n/git-dir\nsha1\n{}\nHEAD\n", "b".repeat(40)),
            format!("/top\n/common\n/git-dir\nsha1\n{}\n", "c".repeat(40)),
        ] {
            assert!(parse_full_header(detached.as_bytes(), true)
                .unwrap()
                .branch
                .is_none());
        }
    }

    #[test]
    fn full_header_parser_fails_closed_and_checks_object_format_before_head_status() {
        let oid = "a".repeat(40);
        for malformed in [
            Vec::new(),
            b"/top\n/common\n/git-dir\n".to_vec(),
            b"/top\n\n/git-dir\nsha1\n".to_vec(),
            b"/top\n/common\n/git-dir\nsha1\n".to_vec(),
            format!("/top\n/common\n/git-dir\nsha1\n{oid}\nrefs/heads/main\nextra\n").into_bytes(),
            format!("/top\n/common\n/git-dir\nsha1\n{}\n", "A".repeat(40)).into_bytes(),
            b"/top\n/common\n/git-dir\nsha1\ninvalid-\xff\n".to_vec(),
        ] {
            assert!(parse_full_header(&malformed, true).is_err());
        }
        assert_eq!(
            parse_full_header(b"/top\n/common\n/git-dir\nsha256\n", false).unwrap_err(),
            "git_sha256_repository_unsupported"
        );
        assert_eq!(
            parse_full_header(b"/top\n/common\n/git-dir\nunknown\n", false).unwrap_err(),
            "git_object_format_unsupported"
        );
        assert_eq!(
            parse_full_header(b"/top\n/common\n/git-dir\nsha1\n", false).unwrap_err(),
            "git_command_failed"
        );
    }

    #[test]
    fn safe_paths_keep_spaces_and_unicode_but_refuse_ambiguous_forms() {
        assert_eq!(
            safe_relative_path("dir/space 界🦀".as_bytes()).unwrap(),
            "dir/space 界🦀"
        );
        for invalid in [
            b"../escape".as_slice(),
            b"quote\"name",
            b"line\nname",
            b"back\\slash",
            b"invalid-\xff",
        ] {
            assert!(safe_relative_path(invalid).is_err());
        }
    }

    #[test]
    fn basis_relation_names_how_the_head_moved() {
        use std::process::Command;
        let root = std::env::temp_dir().join(format!("basis-relation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.invalid"]);
        git(&["config", "user.name", "t"]);
        let step = |name: &str| {
            std::fs::write(root.join(name), name).unwrap();
            git(&["add", name]);
            git(&["commit", "-qm", name]);
            inspect(&root, None).unwrap()["identity"].clone()
        };
        let a = step("a");
        let b = step("b");
        assert_eq!(basis_relation(&a, &a).unwrap(), "same");
        assert_eq!(basis_relation(&a, &b).unwrap(), "forward");
        assert_eq!(basis_relation(&b, &a).unwrap(), "rewind");
        git(&["checkout", "-q", "-b", "side", a["head"].as_str().unwrap()]);
        let c = step("c");
        assert_eq!(basis_relation(&b, &c).unwrap(), "diverged");
        assert_eq!(continuation_lost(&b, &c).unwrap(), None);
        // The strict check used by managed execution and fork/join is unchanged.
        assert_eq!(
            basis_lost(&root, &b, &c).unwrap().as_deref(),
            Some("workspace_head_drift")
        );
        let mut gone = b.clone();
        gone["head"] = json!("1234567890123456789012345678901234567890");
        assert_eq!(basis_relation(&gone, &c).unwrap(), "unverifiable");
        assert_eq!(
            continuation_lost(&gone, &c).unwrap().as_deref(),
            Some("workspace_head_unverifiable")
        );
        let moved = basis_moved(&b, &c, Some("diverged")).unwrap();
        assert_eq!(moved["forward"], false);
        assert_eq!(moved["relation"], "diverged");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn movement_reason_precedence_matches_python() {
        let base = json!({"head":"1111111111111111111111111111111111111111","dirty_fingerprint":"d1","branch_ref":"refs/heads/main"});
        let dirty =
            json!({"head":base["head"],"dirty_fingerprint":"d2","branch_ref":base["branch_ref"]});
        assert_eq!(
            basis_moved(&base, &dirty, Some("same")).unwrap()["reason"],
            "workspace_dirty_drift"
        );
        let head = json!({"head":"2222222222222222222222222222222222222222","dirty_fingerprint":"d2","branch_ref":"refs/heads/other"});
        let moved = basis_moved(&base, &head, Some("forward")).unwrap();
        assert_eq!(moved["reason"], "workspace_head_drift");
        assert_eq!(moved["saved_head"], "111111111111");
    }
}

/// Process constraints: every path that differs from `base` now — committed
/// since, staged, unstaged, deleted, and new untracked files (not ignored
/// ones). A fact of the workspace, whoever made the change. Bounded like
/// every other probe; no network, no lazy fetch.
pub(crate) fn changed_paths_since(workspace: &Path, base: &str) -> Result<Vec<String>, String> {
    let workspace = git_workspace(workspace)?;
    require_oid(base)?;
    let mut paths = std::collections::BTreeSet::new();
    for args in [
        vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            base,
            "--",
        ],
        vec![
            "-c",
            "core.quotePath=false",
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
        ],
    ] {
        let out = git_run(&workspace, os_args(&args))?;
        if !out.status.success() {
            return Err("git_command_failed".into());
        }
        for name in out.stdout.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            paths.insert(String::from_utf8_lossy(name).into_owned());
        }
    }
    Ok(paths.into_iter().collect())
}

/// A relative path glob: `**` matches any number of segments (including
/// none), `*` and `?` match within one segment, everything else is literal.
pub(crate) fn path_glob_matches(pattern: &str, path: &str) -> bool {
    fn segment(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => segment(&p[1..], s) || (!s.is_empty() && segment(p, &s[1..])),
            (Some(b'?'), Some(_)) => segment(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => segment(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn parts(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => parts(&p[1..], s) || (!s.is_empty() && parts(p, &s[1..])),
            (Some(a), Some(b)) => segment(a.as_bytes(), b.as_bytes()) && parts(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let p: Vec<&str> = pattern.trim_end_matches('/').split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    // A bare directory (`tests` or `tests/`) means everything under it too.
    parts(&p, &s)
        || (!pattern.contains('*')
            && path.starts_with(&format!("{}/", pattern.trim_end_matches('/'))))
}

#[cfg(test)]
mod process_constraint_tests {
    use super::path_glob_matches as m;

    #[test]
    fn globs_cover_directories_segments_and_literals() {
        assert!(m("tests/**", "tests/test_options.py"));
        assert!(m("tests/**", "tests/a/b/c.py"));
        assert!(m("tests", "tests/x.py") && m("tests/", "tests/x.py"));
        assert!(!m("tests/**", "src/tests_helper.py"));
        assert!(!m("tests", "testsuite/x.py"));
        assert!(m("src/click/*.py", "src/click/core.py"));
        assert!(!m("src/click/*.py", "src/click/sub/core.py"));
        assert!(m("**/conftest.py", "conftest.py") && m("**/conftest.py", "a/b/conftest.py"));
        assert!(m("CHANGES.rst", "CHANGES.rst") && !m("CHANGES.rst", "docs/CHANGES.rst"));
    }
}
