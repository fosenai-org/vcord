//! Structural codec for repository registration and legacy retirement fences.
//!
//! A decoded claim is NOT authority. The store must still read the original
//! pointer/capsule, verify the full task/source closure and repository identity,
//! and perform locked CAS before publishing. No production registration entry
//! is enabled here; no existing retired-record read path is relaxed.
use super::{checkpoint_format, Selection};
use serde_json::{json, Value};
use std::path::PathBuf;

pub(crate) mod address;
pub(crate) mod membership;
pub(in crate::checkpoint_store) mod preservation;
pub(crate) mod resolver;
pub(in crate::checkpoint_store) mod rotation;
pub mod source;

const RULE: &str = "repo-task-registration/v1";
const FENCE_RULE: &str = "repo-task-retirement/v1";
const RETIRED: &str = "cord-plg-workspace-fresh-selection/v1";
const MAX_BYTES: usize = 16 * 1024;
const INVALID: &str = "task_registration_invalid";

/// Syntax-checked claim. In particular, `root` and source membership must be
/// proved from originals by the caller; parsing does not certify ancestry.
#[derive(Clone, Debug)]
pub struct RegistrationClaim {
    value: Value,
    digest: String,
    raw: Vec<u8>,
}

fn exact(v: &Value, fields: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == fields.len() && fields.iter().all(|f| o.contains_key(*f)))
}

fn text<'a>(v: &'a Value, name: &str) -> Result<&'a str, String> {
    v[name].as_str().ok_or_else(|| INVALID.into())
}

fn sha(value: &str) -> Result<(), String> {
    super::require_digest(value).map_err(|_| INVALID.into())
}

/// The relations a registration kept without placing their setting words,
/// as the plan binds them.
fn validate_unplaced_binding(binding: &Value) -> Result<(), String> {
    let members = binding["members"].as_array().ok_or(INVALID)?;
    if !exact(binding, &["identity", "members"])
        || !checkpoint_format::valid_digest(&binding["identity"])
        || !(1..=crate::session::registration::UNPLACED_MEMBERS_MAX).contains(&members.len())
    {
        return Err(INVALID.into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for member in members {
        let id = member.as_str().ok_or(INVALID)?;
        if !crate::session::registration::written_relation_id(id) || !seen.insert(id) {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

/// The user's consent a registration of the retired decision version bound.
/// Read only: no current registration writes it.
fn validate_decision_binding(binding: &Value) -> Result<(), String> {
    let consent = &binding["consent"];
    if !exact(binding, &["identity", "consent"])
        || !exact(consent, &["session", "line", "prompt_sha256"])
        || !checkpoint_format::valid_digest(&binding["identity"])
        || !checkpoint_format::valid_digest(&consent["prompt_sha256"])
        || !consent["line"].as_u64().is_some_and(|line| line > 0)
    {
        return Err(INVALID.into());
    }
    let session = text(consent, "session")?;
    if session == ".active-index" || crate::hook_state::safe_id(session).as_deref() != Ok(session) {
        return Err(INVALID.into());
    }
    Ok(())
}

fn bounded(raw: &[u8]) -> Result<Value, String> {
    if raw.len() > MAX_BYTES {
        return Err("task_registration_too_large".into());
    }
    checkpoint_format::parse_exact(raw)
}

/// Uses an already-observed Git identity; does not inspect the filesystem or
/// prove that supplied path strings are canonical/current repository facts.
pub fn repo_key(identity: &Value) -> Result<String, String> {
    checkpoint_format::validate_identity(identity)?;
    repo_key_fields(identity)
}

/// A location observation is sufficient for lookup, not an execution basis.
pub(crate) fn lookup_repo_key(identity: &Value) -> Result<String, String> {
    if identity.as_object().is_some_and(|o| o.len() == 4) {
        checkpoint_format::stable_scope_digest(identity)?;
    } else {
        checkpoint_format::validate_identity(identity)?;
    }
    repo_key_fields(identity)
}

fn repo_key_fields(identity: &Value) -> Result<String, String> {
    let bytes = checkpoint_format::python_json(
        &json!({"rule":"repo-task-key/v1",
            "repository_common_dir": identity["repository_common_dir"],
            "repository_fingerprint": identity["repository_fingerprint"]}),
        false,
        false,
    )?;
    Ok(checkpoint_format::digest(&bytes)[7..].to_owned())
}

impl RegistrationClaim {
    /// Verify content addressing, exact fields and identity relationships.
    /// `expected_digest` is the locator used to read these proof bytes.
    pub(in crate::checkpoint_store) fn rotates_registered(value: &Value) -> bool {
        matches!(
            value["mode"].as_str(),
            Some("rotate_registered" | "relocate_registered")
        )
    }

    pub fn parse(raw: &[u8], expected_digest: &str) -> Result<Self, String> {
        if raw.len() > MAX_BYTES {
            return Err("task_registration_too_large".into());
        }
        sha(expected_digest)?;
        if checkpoint_format::digest(raw) != expected_digest {
            return Err("task_registration_digest_mismatch".into());
        }
        let value = bounded(raw)?;
        let relocating = value["mode"] == "relocate_registered";
        let rotating = Self::rotates_registered(&value);
        let mut fields = vec![
            "rule",
            "repo_key",
            "work_id",
            "generation",
            "mode",
            "source_identity",
            "source_work_id",
            "source_scope",
            "source_head",
            "root",
            "source_pointer_sha256",
        ];
        if rotating {
            fields.push("target_identity");
            if relocating {
                fields.push("relocation_plan");
                sha(text(&value, "relocation_plan")?)?;
            }
        }
        for (field, validate) in [
            (
                "history_decision",
                validate_decision_binding as fn(&Value) -> Result<(), String>,
            ),
            ("unplaced_history", validate_unplaced_binding),
        ] {
            if let Some(binding) = value.get(field) {
                if value["mode"] == "create_explicit" {
                    return Err(INVALID.into());
                }
                validate(binding)?;
                fields.push(field);
            }
        }
        if value.get("history_decision").is_some() && value.get("unplaced_history").is_some() {
            return Err(INVALID.into());
        }
        if !exact(&value, &fields) || value["rule"] != RULE {
            return Err(INVALID.into());
        }
        let identity = &value["source_identity"];
        checkpoint_format::validate_identity(identity)?;
        let key = if rotating {
            let target = &value["target_identity"];
            checkpoint_format::validate_identity(target)?;
            if !(if relocating {
                super::relocation::moved_identity(identity, target)
            } else {
                super::identity_rotation(identity, target)
            }) {
                return Err("task_registration_rotation_identity_mismatch".into());
            }
            repo_key(target)?
        } else {
            repo_key(identity)?
        };
        if value["repo_key"] != key {
            return Err("task_registration_repo_mismatch".into());
        }
        let work_id = text(&value, "work_id")?;
        Selection::parse(Some(work_id))?;
        let source_id = match &value["source_work_id"] {
            Value::Null => None,
            Value::String(s) => Some(s.as_str()),
            _ => return Err(INVALID.into()),
        };
        let selected = Selection::parse(source_id)?;
        let source_scope = selected.scope(&checkpoint_format::scope_digest(identity)?)?;
        if value["source_scope"] != source_scope {
            return Err("task_registration_source_mismatch".into());
        }
        for name in ["source_head", "root", "source_pointer_sha256"] {
            sha(text(&value, name)?)?;
        }
        if rotating {
            if source_id != Some(work_id) {
                return Err("task_registration_identity_mismatch".into());
            }
            if !value["generation"].is_null() {
                let generation = text(&value, "generation")?;
                sha(generation)?;
                if value["root"] != generation
                    || crate::work_selection::default_generation_id(generation) != work_id
                {
                    return Err("task_registration_generation_mismatch".into());
                }
            }
        } else {
            match source_id {
                None => {
                    let generation = text(&value, "generation")?;
                    sha(generation)?;
                    if value["mode"] != "promote_default"
                        || value["root"] != generation
                        || crate::work_selection::default_generation_id(generation) != work_id
                    {
                        return Err("task_registration_generation_mismatch".into());
                    }
                }
                Some(id) => {
                    if !matches!(
                        value["mode"].as_str(),
                        Some("register_explicit" | "create_explicit")
                    ) || id != work_id
                        || !value["generation"].is_null()
                        || value["mode"] == "create_explicit"
                            && value["root"] != value["source_head"]
                    {
                        return Err("task_registration_identity_mismatch".into());
                    }
                }
            }
        }
        Ok(Self {
            value,
            digest: expected_digest.to_owned(),
            raw: raw.to_vec(),
        })
    }

    pub(super) fn facts(&self) -> &Value {
        &self.value
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Keep the content-addressed bytes, not a re-encoding of parsed JSON.
    pub fn proof_bytes(&self) -> &[u8] {
        &self.raw
    }

    pub fn proof_path(&self) -> PathBuf {
        PathBuf::from("registration-proofs/v1")
            .join(&self.digest[7..])
            .join("proof.json")
    }

    /// This path is outside the legacy `selections/v1` enumeration domain.
    pub fn head_path(&self) -> PathBuf {
        PathBuf::from("repo-selections/v1")
            .join(self.value["repo_key"].as_str().unwrap())
            .join(self.value["work_id"].as_str().unwrap())
            .join("active.json")
    }

    /// Backup is content addressed, not an arbitrary path from a claim.
    pub fn source_pointer_path(&self) -> PathBuf {
        PathBuf::from("registration-sources/v1")
            .join(&self.value["source_pointer_sha256"].as_str().unwrap()[7..])
            .join("pointer.json")
    }

    fn sentinel(&self) -> String {
        let hash = checkpoint_format::digest(
            format!("repo-task-fence-selection/v1\0{}", self.digest).as_bytes(),
        );
        format!("work-{}", &hash[7..39])
    }

    fn fence_value(&self) -> Value {
        json!({"schema_version":RETIRED,
            "workspace_identity":self.value["source_identity"],
            "work_id":self.sentinel(),
            "registration":{"rule":FENCE_RULE,"proof_sha256":self.digest,
                "source_scope":self.value["source_scope"],
                "source_head":self.value["source_head"],
                "repo_key":self.value["repo_key"],
                "work_id":self.value["work_id"],"generation":self.value["generation"]}})
    }

    /// Construct bytes only. Publishing these requires original-source checks
    /// and the existing store transaction; this does not write anything.
    pub fn fence_bytes(&self) -> Result<Vec<u8>, String> {
        let fence = self.fence_value();
        let selected = Selection::from_value(&fence)?;
        if selected.scope(&checkpoint_format::scope_digest(
            &fence["workspace_identity"],
        )?)? == text(&self.value, "source_scope")?
        {
            return Err("task_registration_fence_scope_collision".into());
        }
        let raw = checkpoint_format::python_json(&fence, false, false)?;
        if raw.len() > MAX_BYTES {
            return Err("task_registration_too_large".into());
        }
        Ok(raw)
    }

    /// Strict structural match at the exact source scope. Scope mismatch by
    /// itself is never a successful result. Still not permission to recover:
    /// callers must verify source preservation and the actual repo head.
    pub fn check_fence(&self, raw: &[u8], pointer_scope: &str) -> Result<(), String> {
        let actual = bounded(raw)?;
        if pointer_scope != text(&self.value, "source_scope")? || actual != self.fence_value() {
            return Err("task_registration_fence_mismatch".into());
        }
        self.fence_bytes()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Value {
        json!({"repository_common_dir":"/fixture/repo/.git", "workspace":"/fixture/repo",
            "worktree_git_dir":"/fixture/repo/.git", "head":"a".repeat(40),
            "branch_ref":"refs/heads/main", "dirty_fingerprint":format!("sha256:{}","b".repeat(64)),
            "repository_fingerprint":format!("sha256:{}","c".repeat(64))})
    }

    fn source(explicit: bool) -> Value {
        let id = identity();
        let root = format!("sha256:{}", "d".repeat(64));
        let work = "work-11111111111111111111111111111111";
        let selection = if explicit {
            Selection::Work(work)
        } else {
            Selection::Default
        };
        json!({"rule":RULE,"repo_key":repo_key(&id).unwrap(),
            "work_id":if explicit { work.to_owned() } else { crate::work_selection::default_generation_id(&root) },
            "generation":if explicit { Value::Null } else { json!(root) },
            "mode":if explicit {"register_explicit"} else {"promote_default"},
            "source_identity":id,"source_work_id":selection.id(),
            "source_scope":selection.scope(&checkpoint_format::scope_digest(&id).unwrap()).unwrap(),
            "source_head":format!("sha256:{}","e".repeat(64)), "root":root,
            "source_pointer_sha256":format!("sha256:{}","f".repeat(64))})
    }

    fn parse(v: &Value) -> Result<RegistrationClaim, String> {
        let raw = serde_json::to_vec(v).unwrap();
        RegistrationClaim::parse(&raw, &checkpoint_format::digest(&raw))
    }

    #[test]
    fn proof_keeps_original_encoding_and_uses_its_digest_for_recovery() {
        let value = source(false);
        let raw = serde_json::to_vec_pretty(&value).unwrap();
        let digest = checkpoint_format::digest(&raw);
        let claim = RegistrationClaim::parse(&raw, &digest).unwrap();
        assert_eq!(claim.proof_bytes(), raw);
        assert_eq!(
            claim.proof_path(),
            PathBuf::from("registration-proofs/v1")
                .join(&digest[7..])
                .join("proof.json")
        );
        assert_ne!(
            checkpoint_format::python_json(&value, false, false).unwrap(),
            raw
        );
        assert!(!claim.proof_path().starts_with("selections"));
    }

    #[test]
    fn repository_key_excludes_worktree_and_basis_but_not_repository() {
        let a = identity();
        let mut b = a.clone();
        for (k, v) in [
            ("workspace", "/fixture/other"),
            ("worktree_git_dir", "/fixture/repo/.git/worktrees/b"),
            ("branch_ref", "refs/heads/other"),
        ] {
            b[k] = json!(v);
        }
        b["head"] = json!("0".repeat(40));
        assert_eq!(repo_key(&a), repo_key(&b));
        b["repository_common_dir"] = json!("/fixture/clone/.git");
        assert_ne!(repo_key(&a), repo_key(&b));
        b = a.clone();
        b["repository_fingerprint"] = json!(format!("sha256:{}", "0".repeat(64)));
        assert_ne!(repo_key(&a), repo_key(&b));
    }

    #[test]
    fn default_and_explicit_fences_have_foreign_scope_and_exact_identity() {
        for explicit in [false, true] {
            let v = source(explicit);
            let claim = parse(&v).unwrap();
            let raw = claim.fence_bytes().unwrap();
            let fence: Value = serde_json::from_slice(&raw).unwrap();
            assert!(checkpoint_format::is_retired_shape(&fence));
            assert_ne!(
                super::super::capsule_scope(&fence).unwrap(),
                v["source_scope"]
            );
            assert_eq!(fence["registration"]["work_id"], v["work_id"]);
            assert_eq!(fence["registration"]["generation"], v["generation"]);
            claim
                .check_fence(&raw, v["source_scope"].as_str().unwrap())
                .unwrap();
            assert!(claim.check_fence(&raw, &"0".repeat(64)).is_err());
            assert!(!claim.head_path().starts_with("selections"));
            assert!(claim
                .source_pointer_path()
                .starts_with("registration-sources/v1"));
        }
    }

    #[test]
    fn changed_or_ordinary_retirement_is_not_a_registration_fence() {
        let v = source(false);
        let claim = parse(&v).unwrap();
        let scope = v["source_scope"].as_str().unwrap();
        let fence = claim.fence_value();
        for key in ["registration", "workspace_identity", "work_id"] {
            let mut changed = fence.clone();
            changed.as_object_mut().unwrap().remove(key);
            assert!(claim
                .check_fence(&serde_json::to_vec(&changed).unwrap(), scope)
                .is_err());
        }
        let mut changed = fence.clone();
        changed["extra"] = json!(true);
        assert!(claim
            .check_fence(&serde_json::to_vec(&changed).unwrap(), scope)
            .is_err());
        let mut changed = fence;
        changed["registration"]["source_head"] = v["root"].clone();
        assert!(claim
            .check_fence(&serde_json::to_vec(&changed).unwrap(), scope)
            .is_err());
    }

    #[test]
    fn proof_rejects_extra_fields_rebinding_and_lost_generation() {
        let v = source(false);
        for (key, replacement) in [
            ("extra", json!(true)),
            ("generation", Value::Null),
            ("work_id", json!("work-22222222222222222222222222222222")),
            ("repo_key", json!("0".repeat(64))),
            ("source_scope", json!("0".repeat(64))),
            ("root", json!(format!("sha256:{}", "0".repeat(64)))),
        ] {
            let mut bad = v.clone();
            bad[key] = replacement;
            assert!(parse(&bad).is_err(), "{key}");
        }
        let mut bad = source(true);
        bad["generation"] = bad["root"].clone();
        assert!(parse(&bad).is_err());
    }

    #[test]
    fn bytes_duplicates_digest_and_size_are_checked() {
        let v = source(false);
        let raw = serde_json::to_vec(&v).unwrap();
        assert!(RegistrationClaim::parse(&raw, &format!("sha256:{}", "0".repeat(64))).is_err());
        let duplicate = b"{\"rule\":1,\"rule\":2}";
        assert_eq!(
            RegistrationClaim::parse(duplicate, &checkpoint_format::digest(duplicate)).unwrap_err(),
            "duplicate_json_key"
        );
        let huge = vec![b' '; MAX_BYTES + 1];
        assert_eq!(
            RegistrationClaim::parse(&huge, &checkpoint_format::digest(&huge)).unwrap_err(),
            "task_registration_too_large"
        );
    }
}
