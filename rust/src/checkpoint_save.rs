//! INTERNAL publication coordinator, not an admitted memory-save command.
//!
//! Policy preparation (basis/workflow/protected handoff/installer ownership)
//! still belongs to the existing product. This seam accepts prepared bytes;
//! successful publication never becomes a Core effect or a workflow decision.
use crate::{checkpoint_format, checkpoint_ledger, checkpoint_store};
use serde_json::Value;
use std::path::Path;

pub fn publish_prepared(
    prefix: &Path,
    raw: &[u8],
    expected_parent: Option<&str>,
    fault: checkpoint_store::Fault,
    origin: &str,
    now: &str,
) -> Result<Value, String> {
    let _timing = crate::timing::span("save.publish");
    publish_lifecycle_prepared(
        prefix,
        raw,
        expected_parent,
        fault,
        origin,
        now,
        false,
        None,
    )
}

/// Workshop-only lifecycle publication. `new_work` requires a finished selected
/// parent verified again under the store lock; phase refusals are analytics only.
#[allow(clippy::too_many_arguments)]
pub fn publish_lifecycle_prepared(
    prefix: &Path,
    raw: &[u8],
    expected_parent: Option<&str>,
    fault: checkpoint_store::Fault,
    origin: &str,
    now: &str,
    new_work: bool,
    refused: Option<&str>,
) -> Result<Value, String> {
    let capsule = checkpoint_format::parse_capsule(raw)?;
    // The publisher checks expected_parent and returns that exact parent
    // snapshot under the shared Python-compatible lock. A separate pre-read
    // could attach the wrong analytics delta if another save wins in between.
    let mut result = if new_work {
        checkpoint_store::publish_new_work(
            prefix,
            raw,
            expected_parent.ok_or("checkpoint_conflict")?,
            fault,
        )?
    } else {
        checkpoint_store::publish(prefix, raw, expected_parent, fault)?
    };
    record_publication(prefix, &capsule, raw, &mut result, origin, now, refused);
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
/// Publish the Owner's acknowledged new work (see
/// `checkpoint_store::publish_acknowledged`), recorded like any save.
pub fn publish_acknowledged(
    prefix: &Path,
    raw: &[u8],
    origin: &str,
    now: &str,
) -> Result<Value, String> {
    let capsule = checkpoint_format::parse_capsule(raw)?;
    let mut result =
        checkpoint_store::publish_acknowledged(prefix, raw, checkpoint_store::Fault::None)?;
    record_publication(prefix, &capsule, raw, &mut result, origin, now, None);
    Ok(result)
}

pub(crate) fn publish_registered_fresh(
    prefix: &Path,
    raw: &[u8],
    expected: &str,
    now: &str,
) -> Result<Value, String> {
    let capsule = checkpoint_format::parse_capsule(raw)?;
    let mut result = checkpoint_store::publish_registered_fresh(prefix, raw, expected)?;
    record_publication(prefix, &capsule, raw, &mut result, "start_fresh", now, None);
    Ok(result)
}

pub fn publish_created_task(
    prefix: &Path,
    raw: &[u8],
    origin: &str,
    now: &str,
) -> Result<Value, String> {
    let capsule = checkpoint_format::parse_capsule(raw)?;
    let mut result = checkpoint_store::publish_created_task(prefix, raw)?;
    record_publication(prefix, &capsule, raw, &mut result, origin, now, None);
    Ok(result)
}

pub(crate) fn publish_repository_task(
    prefix: &Path,
    raw: &[u8],
    origin: &str,
    now: &str,
) -> Result<Value, String> {
    let (mut result, raw) = checkpoint_store::repo_task::source::create(prefix, raw)?;
    let cap = checkpoint_format::parse_capsule(&raw)?;
    record_publication(prefix, &cap, &raw, &mut result, origin, now, None);
    Ok(result)
}

/// Codex #342 F4: a publication confirmed after its own rollback failed is
/// finished through the same ledger record as a normal one, so stage, closure
/// and timing projections do not miss it. Idempotent at the ledger: a row for
/// this capsule digest is appended once (the failed publish wrote none).
pub(crate) fn finish_reconciled(
    prefix: &Path,
    raw: &[u8],
    result: &mut Value,
    origin: &str,
    now: &str,
) -> Result<(), String> {
    let capsule = checkpoint_format::parse_capsule(raw)?;
    if checkpoint_ledger::has_record_for(prefix, &checkpoint_format::digest(raw))? {
        result.as_object_mut().map(|r| r.remove("parent_capsule"));
        return Ok(());
    }
    record_publication(prefix, &capsule, raw, result, origin, now, None);
    Ok(())
}

fn record_publication(
    prefix: &Path,
    capsule: &Value,
    raw: &[u8],
    result: &mut Value,
    origin: &str,
    now: &str,
    refused: Option<&str>,
) {
    let parent = result
        .as_object_mut()
        .and_then(|r| r.remove("parent_capsule"))
        .filter(|v| !v.is_null());
    // Projection analytics deliberately cannot roll back a published capsule.
    // Never place this before publish, or return a failed-save result for it.
    if let Ok(record) =
        checkpoint_ledger::record(prefix, capsule, raw, parent.as_ref(), origin, now, refused)
    {
        let _ = checkpoint_ledger::append(prefix, &record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint_store::tests::{capsule, raw, test_prefix};
    use serde_json::json;

    #[test]
    fn a_reconciled_publication_is_recorded_once_like_a_normal_one() {
        let prefix = test_prefix("finish-reconciled");
        let first = capsule("/repo/work", "first");
        let first_raw = raw(&first);
        let first_digest = checkpoint_format::digest(&first_raw);
        checkpoint_store::publish(&prefix, &first_raw, None, checkpoint_store::Fault::None)
            .unwrap();
        let mut second = first.clone();
        second["summary"] = json!("second");
        second["lineage"] = json!({"kind":"resume","parent_capsule_sha256":first_digest,
            "parent_head":first["workspace_identity"]["head"]});
        let second_raw = raw(&second);
        // The rollback itself fails: published, but no ledger row was written.
        let err = checkpoint_store::publish(
            &prefix,
            &second_raw,
            Some(&first_digest),
            checkpoint_store::Fault::AfterScopedRollbackFailure,
        )
        .unwrap_err();
        assert!(err.starts_with("selection_pointer_rollback_failed"));
        let digest = checkpoint_format::digest(&second_raw);
        assert!(!checkpoint_ledger::has_record_for(&prefix, &digest).unwrap());
        let mut result =
            checkpoint_store::reconcile_publication(&prefix, &second_raw, Some(&first_digest))
                .unwrap();
        finish_reconciled(
            &prefix,
            &second_raw,
            &mut result,
            "auto_save",
            "2026-10-27T00:00:00Z",
        )
        .unwrap();
        assert!(checkpoint_ledger::has_record_for(&prefix, &digest).unwrap());
        assert!(
            result.get("parent_capsule").is_none(),
            "consumed like a normal publication"
        );
        // Finishing again appends nothing.
        finish_reconciled(
            &prefix,
            &second_raw,
            &mut result,
            "auto_save",
            "2026-10-27T00:00:01Z",
        )
        .unwrap();
        let rows = std::fs::read_to_string(prefix.join("ledger/projections.jsonl")).unwrap();
        assert_eq!(
            rows.lines()
                .filter(|l| l.contains(&digest) && l.contains("\"kind\":\"checkpoint\""))
                .count(),
            1
        );
        std::fs::remove_dir_all(prefix).unwrap();
    }
}
