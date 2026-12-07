//! Dataset basis: a directory holding `cord-basis.json` (kind
//! `cord-dataset-manifest`) needs no Git. version = the manifest, line = its
//! schema version, dirty = whether the listed files still match their recorded
//! digests. Manifests already list their files, so there are no touched files
//! (expiry falls back to the version). Versions carry no order: only an
//! unchanged version counts as "moved forward".
//!
//! Identity bytes are exactly those of the retired Python provider, so work
//! saved there continues here.
use crate::checkpoint_format::{digest, parse_exact, python_json};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const NAME: &str = "dataset";
pub const MANIFEST: &str = "cord-basis.json";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// A directory is a dataset when it holds a regular (not symlinked) manifest.
pub fn detect(workspace: &Path) -> bool {
    fs::symlink_metadata(workspace.join(MANIFEST)).is_ok_and(|m| m.file_type().is_file())
}

/// Whether a recorded identity belongs to this provider.
pub fn owns(identity: &Value) -> bool {
    identity["branch_ref"]
        .as_str()
        .is_some_and(|line| line.starts_with("refs/basis/schema/"))
        && identity["worktree_git_dir"]
            .as_str()
            .is_some_and(|path| Path::new(path).file_name() == Some(MANIFEST.as_ref()))
}

struct Manifest {
    top: PathBuf,
    path: PathBuf,
    value: Map<String, Value>,
    head: String,
}

fn invalid<T>() -> Result<T, String> {
    Err("basis_manifest_invalid".into())
}

fn text<'a>(m: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match m.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => invalid(),
    }
}

fn load(workspace: &Path) -> Result<Manifest, String> {
    let meta = fs::symlink_metadata(workspace).map_err(|_| "directory_unavailable")?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("directory_untrusted".into());
    }
    let top = fs::canonicalize(workspace).map_err(|_| "directory_unavailable")?;
    top.to_str().ok_or("directory_untrusted")?;
    let path = top.join(MANIFEST);
    let meta = fs::symlink_metadata(&path).map_err(|_| "file_unavailable")?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("file_untrusted".into());
    }
    let mut raw = Vec::new();
    File::open(&path)
        .map_err(|_| "file_unavailable")?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "file_unavailable")?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return invalid();
    }
    let value = match parse_exact(&raw) {
        Ok(Value::Object(m)) => m,
        Err(e) if e == "duplicate_json_key" => return Err(e),
        _ => return invalid(),
    };
    if value.get("kind").and_then(Value::as_str) != Some("cord-dataset-manifest") {
        return invalid();
    }
    for key in ["dataset_id", "version", "schema_version"] {
        text(&value, key)?;
    }
    let Some(files) = value.get("files").and_then(Value::as_array) else {
        return invalid();
    };
    let mut listed = Vec::with_capacity(files.len());
    for file in files {
        let Some(name) = file.get("path").and_then(Value::as_str) else {
            return invalid();
        };
        if name.starts_with('/') || name.split('/').any(|part| part == "..") {
            return invalid();
        }
        listed
            .push(json!({"path":name,"sha256":file.get("sha256").cloned().unwrap_or(Value::Null)}));
    }
    listed.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let canonical = json!({"dataset_id":value["dataset_id"],"version":value["version"],
        "schema_version":value["schema_version"],"files":listed});
    let bytes = python_json(&canonical, true, false).or_else(|_| invalid())?;
    let head = format!("{:x}", Sha256::digest(bytes))[..40].to_owned();
    Ok(Manifest {
        top,
        path,
        value,
        head,
    })
}

fn listed_file(top: &Path, name: &str) -> Option<PathBuf> {
    let path = top.join(name);
    let is_file = fs::metadata(&path).is_ok_and(|m| m.is_file())
        && fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_symlink());
    is_file.then_some(path)
}

fn file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|_| "file_unavailable")?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|_| "file_unavailable")?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn files(m: &Manifest) -> &[Value] {
    m.value["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The seven identity keys.
pub fn identity(workspace: &Path) -> Result<Value, String> {
    let m = load(workspace)?;
    let mut actual = vec![];
    for file in files(&m) {
        let name = file["path"].as_str().unwrap_or("");
        actual.push(match listed_file(&m.top, name) {
            Some(path) => json!({"path":name,"sha256":file_hex(&path)?,
                "size":fs::symlink_metadata(&path).map_err(|_| "file_unavailable")?.len()}),
            None => json!({"path":name,"sha256":null,"size":null}),
        });
    }
    actual.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let body = python_json(&json!({"head":m.head,"actual":actual}), true, false)?;
    let top = m.top.to_str().ok_or("directory_untrusted")?;
    let id = text(&m.value, "dataset_id")?;
    Ok(json!({"repository_common_dir":top,
        "repository_fingerprint":digest(format!("dataset\0{id}").as_bytes()),
        "workspace":top,"worktree_git_dir":m.path.to_str().ok_or("directory_untrusted")?,
        "branch_ref":format!("refs/basis/schema/{}", text(&m.value, "schema_version")?),
        "head":m.head,"dirty_fingerprint":digest(&body)}))
}

/// D2: one declared resource of this dataset as content: the version string
/// (`dataset`), the schema string (`schema`), or a listed file's digest (null
/// when the listed file is absent). A file the manifest does not list is not
/// a resource of this dataset.
pub fn resource(workspace: &Path, resource: &str) -> Result<Value, String> {
    let m = load(workspace)?;
    match resource {
        // The dataset as content, not as a name: its manifest and the listed
        // files as they are (the identity's fingerprint); a version republished
        // under the same name, or a file re-cleaned without a republish, moves it.
        "dataset" => {
            Ok(json!({"kind":"dataset","content":identity(workspace)?["dirty_fingerprint"]}))
        }
        "schema" => Ok(json!({"kind":"schema","content":text(&m.value, "schema_version")?})),
        name => {
            if !files(&m).iter().any(|f| f["path"] == name) {
                return Err("resource_unsupported:not_listed".into());
            }
            let content = match listed_file(&m.top, name) {
                Some(path) => json!(format!("sha256:{}", file_hex(&path)?)),
                None => Value::Null,
            };
            Ok(json!({"kind":"path","content":content}))
        }
    }
}

/// The scope half of the identity, without hashing the listed files.
pub fn stable(workspace: &Path) -> Result<(Value, PathBuf), String> {
    let m = load(workspace)?;
    let top = m.top.to_str().ok_or("directory_untrusted")?;
    let id = text(&m.value, "dataset_id")?;
    let stable = json!({"repository_common_dir":top,
        "repository_fingerprint":digest(format!("dataset\0{id}").as_bytes()),
        "workspace":top,"worktree_git_dir":m.path.to_str().ok_or("directory_untrusted")?});
    Ok((stable, m.top))
}

/// Facts for the projection, read now.
pub fn fresh(workspace: &Path) -> Result<Value, String> {
    let m = load(workspace)?;
    let mut dirty = 0;
    for file in files(&m) {
        let name = file["path"].as_str().unwrap_or("");
        let diverged = match listed_file(&m.top, name) {
            None => true,
            // As before: only a recorded (truthy) digest can diverge.
            Some(path) => match &file["sha256"] {
                Value::Null | Value::Bool(false) => false,
                Value::String(s) if s.is_empty() => false,
                Value::Number(n) if n.as_f64() == Some(0.0) => false,
                Value::String(recorded) => format!("sha256:{}", file_hex(&path)?) != *recorded,
                _ => true,
            },
        };
        dirty += usize::from(diverged);
    }
    Ok(json!({"basis":NAME,
        "branch":format!("schema/{} · {}@{}", text(&m.value, "schema_version")?,
            text(&m.value, "dataset_id")?, text(&m.value, "version")?),
        "head":m.head,"head_short":&m.head[..7],"dirty":dirty,"upstream":null}))
}
