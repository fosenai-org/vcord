# Unassigned fact feedback v1

This supplements [explicit-task-selection-v1.md](explicit-task-selection-v1.md).

Session logs own facts; capsules and the existing publisher own task state.
`task_report` owns one world-level unassigned query, consumed by report,
history and start. No new registry, ledger, attribution write or current-task
pointer is added. Explicit task selection remains separate from fact projection.

## Public behavior

An unknown explicit task ID remains unassigned. History preserves the original
prompt text, its recorded digest/truncation, requested ID and attribution error.
Generic facts retain their original kind. Native verification retains the existing
`verification` / `verification_observation` public classification, and
`original_kind` identifies the source kind. `locator` contains the real source
path, session ID and zero-based event index. It locates an observation, not an
immutable snapshot; the log may grow. Verification's existing event/execution
references remain intact. A `--kind prompt` / `--grep TEXT` query searches the
original text; text output also includes attribution reason and source location.
<!-- check: tests/acceptance/task-attribution-feedback.py :: unknown_prompt_retains_kind_and_text -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: prompt_filter_and_text_search_preserved -->

The unassigned [world](verification-events-v1.md#world) block contains `status`, `matched`, `by_kind`, `by_reason`
and the existing verification cost breakdown. Start uses the same query and
includes its compact summary only when there are facts or a read failure.
A fresh hook start then displays a warning and a same-selection history command.
An empty successful query adds nothing to the raw output, and a hook with
nothing else to say stays silent.
<!-- check: tests/acceptance/task-attribution-feedback.py :: fresh_first_screen_uses_same_world_count -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: empty_fresh_hook_stays_silent -->

Malformed or unreadable relevant source material is not counted as zero.
Start keeps a valid continuation available and adds `status: inconclusive`,
`matched: null` and a reason. Report/history may fail with the underlying source
error; neither supplies a successful empty count. Feedback reads do not repair,
rewrite, assign or publish source material. The strict feedback reader shares
the session owner's safe open/parser path; other readers keep their tolerant parsing.
<!-- check: tests/acceptance/task-attribution-feedback.py :: source_failure_is_visible_not_zero -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: feedback_reads_preserve_logs_and_three_selections -->

## Conservation and limits

Unassigned facts stay outside the selected task's result, evidence and cost.
Native execution, reuse and host reference accounting retain their existing
single execution identity. Reading feedback cannot close an obligation or
advance workflow. Default no-ID history keeps its original behavior.
One host source can contain facts for two explicit tasks and visit another
world without
moving one world's facts into another. An ID known only in another world remains
unknown here; cross-world registration/aggregation is not implemented.
<!-- check: tests/acceptance/task-attribution-feedback.py :: explicit_tasks_and_legacy_prompt_partition -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: cross_world_source_isolated -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: conflicting_tool_keeps_original_and_reason -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: late_unidentified_tool_keeps_legacy_default -->
<!-- check: tests/acceptance/task-attribution-feedback.py :: unassigned_does_not_advance_result_or_task_cost -->

This contract adds no session-default inference, last-selection replay or
unique-world fallback, and writes no `work_selected` fact of its own (the
existing session-start selection record, see
[hook task binding](hook-task-binding-v1.md), is unchanged). Delayed tool results cannot be assigned by
arrival order alone. It supplies visible missing-attribution feedback; it does not
control arbitrary agent actions, enable verification tiers, prove fewer wrong
conclusions or establish a measured benefit. Real-host
collection and task identity across two worlds are not covered.

The first-screen query reads world logs in full. Scale cost and the
start-hook latency target are unverified; the fixture timing is not a
performance claim. No cache, migration or performance redesign is part of this
contract.
