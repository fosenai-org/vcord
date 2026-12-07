# Explicit task selection

## Outcome and authority

Two tasks in one verified workspace can save and resume their own goals,
obligations and evidence without overwriting each other.
One worktree can therefore hold several tasks; fail-closed continuation,
verified [world](verification-events-v1.md#world) identity and evidence validity remain mandatory.

The capsule and existing selection publisher own task state. Session logs own
observed facts. Their derived folds, coverage and reports are rebuildable.
No registry, ambient current-task switch or second lifecycle store is added.

## Public selection

`memory_start({new_task:true, workspace})` creates a random, content-independent
`work_id` (`work-` plus 32 lowercase hex digits), publishes an initial capsule
with unknown fields and returns a continuation containing that ID. CLI spelling:
`cord-plg --json start --new-task`.

Subsequent `memory_start`, `memory_save` and `verify` accept `work_id`.
Start history queries retain the same ID. CLI start/save/close/report/history
accept `--work-id ID`. A read of an unknown ID refuses without registering it.
Clients must carry the returned ID explicitly; no identity is inferred from
a branch, window, source session, cwd text or summary.
<!-- check: tests/acceptance/explicit-task-selection.py :: all_selection_refusals_preserve_three_pointers -->

- `new_task` conflicts with an explicit ID, fresh, history and hook/agent start.
- `fresh` with an ID is refused; without an ID it applies to the default task.
- Invalid/empty IDs and explicit JSON null IDs refuse; omission selects default.
- A closed explicit task cannot silently become another work under the same ID.
- Runtime-supplied external ID registration, cross-world task aggregation,
  inference rules and runner orchestration are out of scope; fork and join are in
  [task-fork-join-v1.md](task-fork-join-v1.md).
<!-- check: tests/acceptance/explicit-task-selection.py :: closed_task_cli_save_refused -->
<!-- check: tests/acceptance/explicit-task-selection.py :: new_with_explicit_id -->

## Storage and conservation

Capsules carry an optional top-level `work_id`, separate from the seven-field
world identity and from user fields. Explicit pointers use a domain-separated
hash of the existing stable world scope plus the ID in the existing selection
store. Publication uses existing locks, CAS and rollback. A parent from another
selection is refused; an explicit lookup never falls back to a world/global
pointer and never changes the legacy default mirror (the global pointer
described in selection-legacy-pointer-ownership).
<!-- check: tests/acceptance/explicit-task-selection.py :: explicit_concurrent_updates_leave_default_pointer -->

No-ID records retain their old scope, canonical bytes and default behavior.
Explicit task records must not cause a default lookup to report a mismatched
selection or consume another task's pending work. Saving A cannot mark B's
events covered or kill B merely because A starts in the same world.
<!-- check: tests/acceptance/explicit-task-selection.py :: auto_b_still_has_unconsumed_source_slice -->

## Facts and cost

Events may carry an explicit ID. Attribution and authenticated source type are
separate: a native MCP fact is not inherently unassigned. An explicitly selected
verification contributes execution cost only to its own task. A cache reuse
by another task contributes a new zero-incremental-cost observation linked to
the original execution; it does not transfer or duplicate that execution cost.
Late host references retain that provenance and must not count another run.
<!-- check: tests/acceptance/verify-events.py :: late_hooks_resolve_without_second_execution -->
<!-- check: tests/acceptance/explicit-task-selection.py :: reuse_task_has_only_zero_incremental_observation -->

Report session and killed-session counts include only sources with facts for
the selected task. A mixed source counts once for each participating task;
these counts are not exclusive shares of world totals or proof of which task
caused termination. Lifecycle-only legacy sources retain default behavior.
<!-- check: tests/acceptance/explicit-task-selection.py :: other_task_killed_sources_excluded -->
<!-- check: tests/acceptance/explicit-task-selection.py :: mixed_source_counted_once_per_task -->

Unknown or mixed attribution is retained and made visible, not guessed into
the default task. An automatic save without enough attribution may refuse;
the observed event log is preserved. Explicit selection does not infer attribution.
<!-- check: tests/acceptance/explicit-task-selection.py :: mixed_source_auto_cannot_guess_default -->

Two explicit tasks declaring the same touched file retain their own basis.
The shared-world change invalidates relevant claims on read and an explicit
other-task overlap is visible. A workspace dirty list alone cannot prove which
task changed a file; reporting must not invent authorship. The projection names
another task's saved observation and asks for review; it does not assert that
the other task authored every dirty file.
<!-- check: tests/acceptance/explicit-task-selection.py :: overlapping_file_change_is_visible_for_review -->

## Acceptance

Public isolated CLI/MCP checks must cover independent task creation, interleaved
and concurrent process saves, unknown/invalid/conflicting IDs, foreign parents,
close behavior, default compatibility, same-source mixed events, history/report
and verification attribution, cross-task reuse and same-file overlap. Git and
dataset basis handling share the same native selection implementation.
Default-task and verification-event acceptance also applies.
<!-- check: tests/acceptance/explicit-task-selection.py -->
<!-- check: tests/acceptance/verify-events.py -->

Passing these checks establishes these local mechanisms only. It does not establish
behavioral benefit, control over arbitrary agent commands, cancellation, paired
results or training benefit.

## Connection selection

The default-task connection mapping and MCP launch attribution are defined in
[task-context-v1](task-context-v1.md). CLI storage without an ID and earlier
unassigned facts keep their meaning; a successful MCP selection is explicit
connection state, distinct from history/detail previews.
