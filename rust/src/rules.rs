//! Validated verifier grammar loading shared by native consumers.
use crate::{checkpoint_format, derive};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
const MAX_RULE_BYTES: u64 = 64 * 1024;

/// Load the shipped verifier grammar without following directory or file
/// symlinks. A missing `v1.json` means no verification rules; an existing but
/// malformed or unsupported grammar is an explicit error.
pub fn load_rules(prefix: &Path) -> Result<Vec<derive::Rule>, String> {
    load_rules_with_digest(prefix).map(|(rules, _)| rules)
}

/// The grammar plus, with verify tiers on, the workspace's declared commands
/// as observed rules, bound into the digest so a fold made without them is
/// never reused with them. `command` (a Bash command about to be classified)
/// skips the Git checks when it cannot be a declared one.
pub(crate) fn load_rules_for(
    prefix: &Path,
    workspace: &Path,
    command: Option<&str>,
) -> Result<(Vec<derive::Rule>, String), String> {
    let (rules, digest) = load_rules_with_digest(prefix)?;
    let (declared, observed) = crate::verify_record::observed(workspace, command);
    if declared.is_empty() {
        return Ok((rules, digest));
    }
    let mut all = declared
        .iter()
        .map(|d| derive::Rule::observed(&d.id, &d.run))
        .collect::<Result<Vec<_>, _>>()?;
    all.extend(rules);
    let mut hash = Sha256::new();
    hash.update(digest.as_bytes());
    hash.update(b"\0observed\0");
    hash.update(observed.as_bytes());
    Ok((all, format!("sha256:{:x}", hash.finalize())))
}

/// Bind the compiled grammar to the very bytes read, plus reducer semantics.
/// Changing grammar is an explicit fold incompatibility, never a silent replay.
pub(crate) fn load_rules_with_digest(prefix: &Path) -> Result<(Vec<derive::Rule>, String), String> {
    let (rules, raw) = load_rules_material(prefix)?;
    let mut hash = Sha256::new();
    hash.update(b"cord-plg-fact-fold/reducer-v1\0");
    hash.update(raw.as_deref().unwrap_or_default());
    let digest = format!("sha256:{:x}", hash.finalize());
    Ok((rules, digest))
}

/// Management diagnostics name the grammar bytes, without fold semantics.
/// Both digests and the classifier use the same bounded, validated read.
pub fn load_report_rules(prefix: &Path) -> Result<(Vec<derive::Rule>, Option<String>), String> {
    let (rules, raw) = load_rules_material(prefix)?;
    let digest = raw.map(|bytes| format!("sha256:{:x}", Sha256::digest(bytes)));
    Ok((rules, digest))
}

fn load_rules_material(prefix: &Path) -> Result<(Vec<derive::Rule>, Option<Vec<u8>>), String> {
    let Some(raw) = load_rule_bytes(prefix)? else {
        return Ok((Vec::new(), None));
    };
    let document = checkpoint_format::parse_exact(&raw)
        .map_err(|error| format!("invalid verifier grammar: {error}"))?;
    validate_rule_document(&document)?;
    Ok((derive::load_rules(&document)?, Some(raw)))
}

fn load_rule_bytes(prefix: &Path) -> Result<Option<Vec<u8>>, String> {
    let Some(bin) = direct_directory(&prefix.join("bin"), "verifier bin directory")? else {
        return Ok(None);
    };
    let Some(directory) = direct_directory(&bin.join("verifiers"), "verifier directory")? else {
        return Ok(None);
    };
    let path = directory.join("v1.json");
    read_bounded_regular(&path, MAX_RULE_BYTES, "verifier grammar")
}

fn validate_rule_document(document: &Value) -> Result<(), String> {
    let object = document
        .as_object()
        .ok_or_else(|| "verifier grammar must be an object".to_string())?;
    if object.get("kind").and_then(Value::as_str) != Some("cord-plg-verifiers")
        || object.get("id").and_then(Value::as_str) != Some("v1")
    {
        return Err("verifier grammar kind/id mismatch".into());
    }
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "kind" | "id" | "note" | "rules"))
    {
        return Err("verifier grammar contains an unknown top-level key".into());
    }
    if let Some(note) = object.get("note") {
        if !note.is_string() {
            return Err("verifier grammar note must be a string".into());
        }
    }
    let rules = object
        .get("rules")
        .and_then(Value::as_array)
        .ok_or_else(|| "verifier grammar rules must be an array".to_string())?;
    for (index, rule) in rules.iter().enumerate() {
        let rule = rule
            .as_object()
            .ok_or_else(|| format!("verifier rule {index} must be an object"))?;
        if rule
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "report" | "summary" | "failed"))
        {
            return Err(format!("verifier rule {index} contains an unknown key"));
        }
        for field in ["id", "report"] {
            if rule
                .get(field)
                .and_then(Value::as_str)
                .is_none_or(|value| value.is_empty())
            {
                return Err(format!(
                    "verifier rule {index} field {field:?} must be a non-empty string"
                ));
            }
        }
        if rule.get("summary").is_some_and(|value| !value.is_string()) {
            return Err(format!(
                "verifier rule {index} field \"summary\" must be a string"
            ));
        }
        if rule
            .get("failed")
            .is_some_and(|value| value.as_str().is_none_or(str::is_empty))
        {
            return Err(format!(
                "verifier rule {index} field \"failed\" must be a non-empty string"
            ));
        }
    }
    Ok(())
}

fn direct_directory(path: &Path, label: &str) -> Result<Option<PathBuf>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => Err(format!(
            "{label} must be a direct directory: {}",
            path.display()
        )),
        Ok(_) => Ok(Some(path.to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "cannot inspect {label} {}: {error}",
            path.display()
        )),
    }
}

pub(crate) fn read_bounded_regular(
    path: &Path,
    maximum: u64,
    label: &str,
) -> Result<Option<Vec<u8>>, String> {
    let before = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(format!(
                "{label} must be a direct regular file: {}",
                path.display()
            ))
        }
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "cannot inspect {label} {}: {error}",
                path.display()
            ))
        }
    };
    if before.len() > maximum {
        return Err(format!(
            "{label} exceeds {maximum} bytes: {}",
            path.display()
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let mut file = options
        .open(path)
        .map_err(|error| format!("cannot open {label} {}: {error}", path.display()))?;
    validate_open_regular(path, &file, &before, label)?;
    let mut raw = Vec::with_capacity(before.len() as usize);
    file.by_ref()
        .take(maximum + 1)
        .read_to_end(&mut raw)
        .map_err(|error| format!("cannot read {label} {}: {error}", path.display()))?;
    if raw.len() as u64 > maximum {
        return Err(format!(
            "{label} exceeds {maximum} bytes: {}",
            path.display()
        ));
    }
    Ok(Some(raw))
}

#[cfg(unix)]
fn validate_open_regular(
    path: &Path,
    file: &File,
    before: &Metadata,
    label: &str,
) -> Result<(), String> {
    let opened = file
        .metadata()
        .map_err(|error| format!("cannot inspect open {label} {}: {error}", path.display()))?;
    if !opened.is_file() || opened.dev() != before.dev() || opened.ino() != before.ino() {
        return Err(format!("{label} changed while opening: {}", path.display()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_open_regular(
    path: &Path,
    file: &File,
    _before: &Metadata,
    label: &str,
) -> Result<(), String> {
    if !file
        .metadata()
        .map_err(|error| format!("cannot inspect open {label} {}: {error}", path.display()))?
        .is_file()
    {
        return Err(format!("{label} is not regular: {}", path.display()));
    }
    Ok(())
}
