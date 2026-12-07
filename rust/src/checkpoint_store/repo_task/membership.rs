//! Per-request locations and legacy selections from a verified primary chain.
//! No repository scan, mutable alias registry or authorization cache.
use super::{lookup_repo_key, resolver};
use crate::{checkpoint_store as store, work_selection::Selection};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(crate) struct Members {
    canonical: String,
    locations: BTreeMap<String, BTreeSet<Option<String>>>,
}

impl Members {
    /// A pre-registration hook used the local default selector while its
    /// native verification already carried the stable canonical task id.
    /// Only the proven original location/selection may bridge that direction.
    pub(crate) fn original_default_observation(
        &self,
        workspace: &str,
        observation: &Value,
        native: &Value,
    ) -> bool {
        Selection::from_value(observation).ok() == Some(Selection::Default)
            && native["work_id"].as_str() == Some(self.canonical.as_str())
            && self.matches(workspace, observation)
            && self.matches(workspace, native)
    }

    /// The caller must obtain `chain` from the common strict primary reader,
    /// with its own request budget. Provenance children are not task members.
    pub(crate) fn from_chain(
        prefix: &Path,
        chain: &[(String, Value)],
        attachment: &Value,
    ) -> Result<Option<Self>, String> {
        let head = &chain.first().ok_or("task_history_unavailable:empty")?.1;
        if head.get("task_address").is_none() {
            return Ok(None);
        }
        let root = store::trusted_prefix(prefix)?.join("workspace-checkpoints");
        let mut claim = resolver::node_claim(&root, head)?;
        if lookup_repo_key(attachment)? != claim.value["repo_key"] {
            return Err("task_registration_repository_mismatch".into());
        }
        let canonical = claim.value["work_id"]
            .as_str()
            .ok_or("task_address_invalid")?
            .to_owned();
        let root_digest = claim.value["root"].clone();
        let generation = claim.value["generation"].clone();
        let mut remaining = store::MAX_LINEAGE_BYTES;
        let mut locations: BTreeMap<String, BTreeSet<Option<String>>> = BTreeMap::new();
        for (_, capsule) in chain {
            let selection = Selection::from_value(capsule)?;
            if capsule.get("task_address").is_some() {
                let digest = capsule["task_address"]["proof_sha256"]
                    .as_str()
                    .ok_or("task_address_invalid")?;
                if digest != claim.digest() {
                    claim = super::address::read_history_claim(&root, digest, &mut remaining)?;
                    if claim.value["work_id"] != canonical
                        || claim.value["root"] != root_digest
                        || claim.value["generation"] != generation
                    {
                        return Err("task_history_unavailable:selection_mismatch".into());
                    }
                }
                claim.check_node(capsule)?;
            } else if selection.id() != claim.value["source_work_id"].as_str() {
                return Err("task_history_unavailable:selection_mismatch".into());
            }
            let workspace = capsule["workspace_identity"]["workspace"]
                .as_str()
                .ok_or("workspace_identity_invalid")?;
            locations
                .entry(workspace.into())
                .or_default()
                .insert(selection.id().map(str::to_owned));
        }
        // A verified explicit attachment can observe prompts before its first
        // save. It grants only canonical task membership, never this location's
        // independent default selection.
        let current = attachment["workspace"]
            .as_str()
            .ok_or("workspace_identity_invalid")?;
        locations
            .entry(current.into())
            .or_default()
            .insert(Some(canonical.clone()));
        Ok(Some(Self {
            canonical,
            locations,
        }))
    }

    pub(crate) fn workspaces(&self) -> impl Iterator<Item = &str> {
        self.locations.keys().map(String::as_str)
    }

    pub(crate) fn contains(&self, workspace: &str) -> bool {
        self.locations.contains_key(workspace)
    }

    pub(crate) fn matches(&self, workspace: &str, event: &Value) -> bool {
        let Some(selections) = self.locations.get(workspace) else {
            return false;
        };
        if event["attribution"] == "unassigned" || event.get("attribution_error").is_some() {
            return false;
        }
        let Ok(selected) = Selection::from_value(event) else {
            return false;
        };
        // The original event's explicit storage selector has always taken
        // precedence over the host session's task_id annotation. A host can
        // name another task without rebinding that session. For default rows,
        // task_id still distinguishes generations at the same location.
        if selected == Selection::Default
            && event["task_id"]
                .as_str()
                .is_some_and(|id| id != self.canonical)
        {
            return false;
        }
        selected.id() == Some(self.canonical.as_str())
            || selections.contains(&selected.id().map(str::to_owned))
    }
}

/// The chain view supports this reading: at every head of `chain` (head
/// first, read strictly), the membership read from the view's chain is the
/// one read from the originals — the same members or the same refusal — and
/// so is what each node closed. Returns how many heads the view answered.
#[cfg(test)]
pub(crate) fn view_agrees(prefix: &Path, chain: &[(String, Value)], attachment: &Value) -> usize {
    use crate::checkpoint_store::generation;
    let (head, capsule) = &chain[0];
    let _ = generation::resolve(
        prefix,
        &serde_json::json!({"digest":head,"capsule":capsule}),
    );
    generation::view_settle(prefix, chain);
    let mut answered = 0;
    for at in 0..chain.len() {
        let strict = &chain[at..];
        let Some(view) = generation::view_chain(prefix, &strict[0].0, &strict[0].1, 8192) else {
            continue;
        };
        answered += 1;
        let digests = |c: &[(String, Value)]| c.iter().map(|n| n.0.clone()).collect::<Vec<_>>();
        assert_eq!(digests(&view.nodes), digests(strict), "head {at}");
        assert_eq!(view.closed, generation::closed_from(strict), "head {at}");
        assert_eq!(
            Members::from_chain(prefix, &view.nodes, attachment),
            Members::from_chain(prefix, strict, attachment),
            "head {at}"
        );
    }
    answered
}
