# Task report v0

Status: candidate.

`cord-plg --json [--work-id ID] memory report` reports the selected work in
this workspace. With no explicit ID it uses the process binding, if present,
otherwise the workspace's default task (the legacy default). `memory close` carries a compact `task_report`
in its JSON and text view and leaves one ledger row.
<!-- check: tests/acceptance/process-task-binding.py :: bound_report_keeps_identity -->
<!-- check: tests/acceptance/task-report.sh :: close_carries_the_report -->

## What a task is

An explicit `work_id` selects its own continuation chain and attributed
session facts in the verified workspace. Events belonging to other tasks or
marked unassigned do not become this task's result or cost. Mixed sessions
contribute only the selected task's events; unassigned observations remain
separate. The default task (no explicit `work_id`) instead counts the workspace's
events from the time of its first recorded checkpoint onward.
<!-- check: tests/acceptance/task-attribution-feedback.py -->
<!-- check: tests/acceptance/task-report.sh :: other_task_cost_is_not_swept -->
<!-- check: tests/acceptance/task-report.sh :: default_keeps_legacy_time_window -->

## Contents

- **Current qualification**: `result_part.current_completion` is the native
  workflow's read-only decision on the selected task and current basis.
  `closure_recorded` and `closure_carry_over` separately describe the saved
  closure. Eligibility alone is not a published close or objective success;
  without a selected workflow, eligibility is `not_applicable`, not pass.
  <!-- check: tests/acceptance/current-task-eligibility.py -->
  <!-- check: tests/acceptance/workflow-close.sh -->
- **Historical result**: objective; obligations closed, closed without
  evidence, open; `verified_after_last_change` means at least one recorded
  verification after the last observed edit and all such checks passed.
  Earlier failures and their costs remain even when current completion is
  eligible; this boolean is not current eligibility. Within a session, ordering
  follows recorded steps; session-start ordering across sessions is not proof
  of causality.
  <!-- check: tests/acceptance/current-task-eligibility.py :: history_retains_failure_despite_current_eligibility -->
- **Verifications**, each with its source: vcord ran a declared command, vcord
  ran it, a declared command run in Bash, or recognised in the output; and
  whether it is a declared `full` command.
- **Process**: sessions, compactions, killed sessions, steps before the first
  edit in each session. Mixed-session counts are not exclusive shares of the
  workspace totals or proof that this task caused termination. The text view
  prints the per-session steps as a resumption diagnostic and the ledger row
  keeps them; it is a number to look at, not a benefit: sessions work on
  different parts of the task and a trivial first edit makes it small.
  <!-- check: tests/acceptance/task-report.sh :: resumption_diagnostic_in_text_and_ledger_summary -->
  The process part also carries `instructions`: prompts received and, by
  session containment, those whose session registered no obligation and
  changed no file. A `decision` part gives the tool calls since the last save
  that closed an obligation, the last verification and the edits after it;
  these feed the first screen's decision frame (mcp-server-v0) and are counts,
  never a judgement.
  <!-- check: tests/acceptance/explicit-task-selection.py :: mixed_source_counted_once_per_task -->
- **Cost**: tool calls, verification runs and time split into iteration
  (before the last edit) and final (after it), declared full-suite time, and
  redundant re-runs as lower and upper bounds. Explicit-task `wall_s` is null:
  mixed host wall time cannot be assigned to one task. Verification-time sums
  include complete known durations only; partial/unknown runs remain visible
  in `verifications` and `verification_incomplete_time_runs`.
  Exact complete subtotals are `verification_time_ms`,
  `iteration_verification_time_ms`, `final_verification_time_ms`, and
  `full_suite_time_ms`. Their `_s` counterparts round the integer subtotal
  to the nearest 100 ms (50 ms ties up) for display only. Sum across sessions
  before rounding; rounded iteration and final displays need not add to the
  rounded total. An undeclared full command keeps both full-suite fields null.
  Overflow of a millisecond subtotal is an error, never a wrapped or saturated cost.
  <!-- check: tests/acceptance/runner-task-identity.py :: unknown_task_wall_not_filled_zero -->
  <!-- check: tests/acceptance/task-report.sh :: cost_iteration_vs_final_and_full_suite -->

Facts come from the capsules, session logs and ledger, using the same
classification as hooks and experience export. A report never says what vcord
saved: one task has no control group (only an A/B comparison can measure that).
<!-- check: tests/acceptance/task-report.sh :: verified_after_last_change -->

Task experience export reuses its already-read task window to derive the
report; it does not load a second history window. The selected capsule digest
is still checked against the current selection before proceeding, and a
changed task is refused. This is request-local reuse, not a new persistent
state or an atomic snapshot across all files. Start/save supplementary views
derive from one report per request; unavailable declaration counts remain null
with a reason in the text (mcp-server-v0).
<!-- check: tests/acceptance/task-experience.py :: author_consumer_exact_facts -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: view_faults_keep_unknown_and_nonblocking -->

The obligations part also carries `open_sources`: for each open item whose
statement the agent tied to a recorded instruction (ledger rows
`obligation_source` of this work's chain, latest per statement digest), the
`{kind, session, sha256}` of that prompt. It is provenance the agent declared,
not evidence and not coverage (mcp-server-v0, Obligation sources).
<!-- check: tests/acceptance/p3-mcp-server.sh :: obligation_sources_declared_verified_and_pointed -->

The result part also carries `requirements_backing`: for every constraint and
open obligation, the backing the agent declared (ledger rows
`requirement_backing` of this chain) classified against the recorded runs and
the last edit — `current`, `stale`, `failed`, `no_run`, `unknown_run`, `none` —
with `without_current_backing`, the `unbacked` statements and
`shared_backing_max` (how many requirements lean on one check). Declared
association plus recorded runs; coverage is not judged (mcp-server-v0,
Requirement backing). Order across sessions: a run vcord executed lives in its
own MCP session, which sorts after the host session that asked for it; when a
host session holds a resolved observation of that run, the run takes the
position of the host step before the observation, so `current`/`stale` and
`edits_after_last_verification` follow the host's order, not session start
times.
<!-- check: tests/acceptance/p3-mcp-server.sh :: requirement_backing_declared_classified_and_shown -->

Each `requirements_backing` item also carries the agent's `criterion`,
`reading` and `unspecified` points (ledger rows `requirement_backing` and
`requirement_interpretation`; the latest declaration per requirement wins) and
the counts `without_criterion` / `without_criterion_items`; `current` means
"associated checks passing after the last edit", not that the requirement is
satisfied. The result part also carries `instructions_without_source_link`
(prompt events of the work's sessions that no `obligation_source` row points
at). `completion_report(report)` derives the completion report from the same
task report — every entry tagged `fact` or `claim` — and `memory report`
prints it after the Result block; the experience export carries the ledger
declaration rows (`declarations`) so a consumer can rebuild the same statuses.

A **reuse** (vcord returned a recorded receipt instead of running the command
again) is evidence, not a run. It never enters `verifications`, so run counts,
`last_verification` and `edits_after_last_verification` stay execution-only and
the original execution's time is not counted twice. A backing finds evidence in
this task's executions or in a reuse whose origin resolves through the same
reference check as receipts (source present in this [world](verification-events-v1.md#world), digest, identity, an
execution, every copied fact equal); the reuse's own position decides `current`
or `stale`, and `by.reused: true` marks it. A tampered or missing origin is no
evidence (`unknown_run`). The run a backing names is the execution id, which a
reuse reply carries in `recording.execution_id`; an export carries it in the
reuse event's reference, so a consumer can resolve it.
<!-- check: tests/acceptance/p3-mcp-server.sh :: reuse_is_evidence_not_a_run -->
<!-- check: tests/acceptance/task-report.sh :: completion_report_in_text_and_export_declarations -->

## Ledger row

`{kind: task_report, ts, capsule_sha256, report}` where `report` holds compact
counts, booleans and nulls — never objectives, commands or paths. `wall_s` is
seconds; verification time fields copy the report's exact integer `*_ms`
subtotals, never reconstructing them from rounded `_s` displays. For example,
31,450 ms displays as 31.5 s but the ledger retains 31,450 ms. Existing ledger
rows are not rewritten. A row that
cannot be written is said on stderr; the close is not affected.
<!-- check: tests/acceptance/task-report.sh :: ledger_row_is_text_free -->

## Verification

`tests/acceptance/task-report.sh`: no work yet; fail → change → pass, evidence
closure, cost split, text view, subsequent edits, close and text-free ledger.
The anchored task-attribution and eligibility suites distinguish current
qualification, retained history and execution cost ownership.


## User-facing turn view

`obligations.closed_items` lists named historical removals from the already-read
continuation chain, newest first, deduplicated and excluding currently reopened
items. It is a record of closure, not a semantic judgement that the item or the
whole objective succeeded. A bounded or unavailable chain cannot establish
complete lifetime coverage. Across history a removed item may have been
rewritten, merged or moved, so the user report names only what this update's
observed saves closed and gives history as a total that says it includes such
items; unknown cumulative progress stays unknown. When no item was newly
registered in the update, the newest registered open items are named before the
remaining count, so open work never collapses into a bare number. Without a
recorded tradeoff the decisions line is left out (the closing sentence already
says unrecorded work is unknown); it never claims that nothing needs a
decision. The existing closure totals and technical report are unchanged.
<!-- check: tests/acceptance/turn-report-display.sh :: history_closures_counted_not_named -->

Right under its title the user report of a saved task names that task and
the workspace it was read from: the task id, the workspace's directory name and
whether the task is that workspace's own default task or a task selected by
its id (one created by id, or a registered task). Two default tasks in two worktrees of one repository
therefore never read as one, and a registered task keeps its id from every
worktree. Workspaces whose directories share a name are told apart by the
path in the data, not by this line. The report data carries the same identity as `task` (`work_id`,
`kind`, and `workspace` as the whole path). The line shows the selection already made; it selects
nothing and moves no task.
<!-- check: tests/acceptance/fixtures/report_task_line.py :: report_names_the_task_and_workspace -->
<!-- check: tests/acceptance/fixtures/report_task_line.py :: chinese_report_names_the_task_and_workspace -->
<!-- check: tests/acceptance/fixtures/report_task_line.py :: two_worktrees_default_tasks_show_different_ids -->
<!-- check: tests/acceptance/fixtures/report_task_line.py :: report_data_carries_the_same_identity -->
<!-- check: tests/acceptance/fixtures/report_task_line.py :: task_created_by_id_is_not_reported_as_a_default -->
<!-- check: tests/acceptance/fixtures/report_task_line.py :: registered_task_read_from_the_other_worktree_keeps_its_id -->
<!-- check: tests/acceptance/fixtures/report_task_line.py :: the_other_worktrees_default_task_is_still_its_own -->

The displayed goal is the task's registered goal, not vcord's own product goal.
The view separates current attributed progress, earlier agent statements,
recorded closures, remaining responsibilities, checks and next steps. No new
capsule field, declaration form, workflow gate or memory store is introduced.
Agent statements must remain statements; a command's successful exit is not a
claim that it covers the user's requirements. This view does not change any
completion decision or automatically retire long-lived goals.
<!-- check: tests/acceptance/turn-report-display.sh :: user_goal_not_generic_and_trailing_condition_preserved -->
<!-- check: tests/acceptance/turn-report-display.sh :: old_stage_not_presented_as_current_progress -->
<!-- check: tests/acceptance/turn-report-display.sh :: named_delivery_and_current_open_responsibility -->
<!-- check: tests/acceptance/turn-report-display.sh :: large_old_list_not_dumped_or_deleted -->
<!-- check: tests/acceptance/turn-report-display.sh :: missing_decision_not_inferred_from_no_conflict -->
<!-- check: tests/acceptance/turn-report-display.sh :: history_closures_counted_not_named -->
<!-- check: tests/acceptance/turn-report-display.sh :: newest_open_items_named_when_none_new -->
<!-- check: tests/acceptance/turn-report-display.sh :: observed_save_progress_and_condition_not_cut -->
<!-- check: tests/acceptance/turn-report-display.sh :: duplicate_placeholders_expand_once -->
<!-- check: tests/acceptance/turn-report-display.sh :: expanded_batch_with_marker_not_expanded_twice -->
<!-- check: tests/acceptance/turn-report-display.sh :: partial_stream_marker_has_no_delivery -->
<!-- check: tests/acceptance/turn-report-display.sh :: final_stream_marker_delivers -->


## Complete task history admission

A report may use whole-task counts and source membership only after reaching
the task root. Resume/join primary edges extend this task; fork/adopt boundaries
end membership but their immediate provenance edges are still verified. The
8,000-node limit admits a root at exactly 8,000; an additional primary ancestor
refuses with `task_history_incomplete:node_limit`, and a chain over the shared
512 MiB read budget refuses with `task_history_incomplete:byte_limit`. Read, digest, format, permission
or edge failure refuses with `task_history_unavailable:<reason>`. Neither case
returns a successful shortened report or interprets the missing tail as empty.
Normal report-generation failure/provision rules apply: no report identifier or
provided-range advance on failure. This is shared by report and history queries.
<!-- check: tests/acceptance/report-chain.sh :: exact_limit_task_root_is_complete -->
<!-- check: tests/acceptance/report-chain.sh :: more_than_limit_is_not_successful_partial_report -->
<!-- check: tests/acceptance/report-chain.sh :: old_bad_digest_never_becomes_partial_report -->
<!-- check: tests/acceptance/report-chain.sh :: old_bad_permissions_never_become_partial_report -->
<!-- check: tests/acceptance/report-chain.sh :: missing_ancestor_never_becomes_partial_report -->

### Chain view

Reaching the task root is the strict path. What a report and a history
window take from the nodes between the head and the root
is only each node's digest, the obligations it closed (open in its primary
parent and not in it, in the parent's order; none at the root), its
`lineage.children` and, for the membership of a registered task, its
`lineage.kind`, `work_id`, `task_address`, `workspace_identity` and
`basis_provider`, each copied as stored. That is kept beside the generation
facts as a chain view (`task-view/v2`, in the directory `view-v1`; a
`task-view/v1` body is not read and is replaced by the next strict read; once
a view has shipped in a release, the rule number and the directory name change
together): one body per capsule holding the entries since the last
sealed segment, at most 64; a full body is a sealed segment. A body is derived
only from its capsule and its parent's verified body, names its parent and its
last sealed segment by digest, and is written only where the capsule's
generation fact exists, at publication when the parent's body is there and by
a strict read for the whole chain it verified. A reader takes the head and
the root as stored capsules and everything between from the view, so a warm
task reads a number of small files that grows by one for every 64 saves
instead of every original. The view answers only in full: a missing or
mismatching body, a body that is not the selected capsule's, a running audit
or a remembered audit failure sends the request to the strict read. The
relation history (`memory history --relation`, which reads every node's
structure) always reads strictly.

A registered task's report reads its membership from the same chain: the
membership rule is the one applied to the originals, run over the copied
fields, with the registration proofs and the current attachment read at the
time of the report. Where that reading refuses, the report reads
the originals and reports what they say. Reading fewer files does not make the
membership check constant: it still visits every node. That fallback covers
a refusal only: a body rewritten so that the reading still succeeds is found
by `memory audit-generation`, not by the report. The view remains display
only: source authorization reads the originals, and so does the experience
export, whose window is always read whole.
<!-- check: tests/acceptance/chain-view.sh :: registered_membership_uses_warm_chain_view -->
<!-- check: tests/acceptance/chain-view.sh :: registered_membership_matches_strict_originals -->
<!-- check: tests/acceptance/chain-view.sh :: registered_membership_refusal_rereads_originals -->
<!-- check: tests/acceptance/chain-view.sh :: registered_membership_strict_read_repairs_view -->
<!-- check: tests/acceptance/chain-view.sh :: registered_report_rechecks_registration_proof -->
<!-- check: tests/acceptance/chain-view.sh :: registered_report_rechecks_current_attachment -->
<!-- check: tests/acceptance/chain-view.sh :: registered_warm_report_keeps_display_only_boundary -->
<!-- check: tests/acceptance/chain-view.sh :: registered_experience_requires_originals -->
<!-- check: tests/acceptance/chain-view.sh :: registered_generation_audit_finds_missing_original -->
<!-- check: tests/acceptance/chain-view.sh :: registered_originals_and_audit_restore_report -->

The trust boundary is the one of the generation facts: a warm task's originals
are not reread, so an original damaged or removed afterwards is found by
`memory audit-generation`, which also rederives the view of the nodes it reads
and remembers a mismatch. The audit lock and the remembered failure are shared
with the generation and history facts: a view failure stops the history facts
and the generation fast path of that store as well until the view is removed
and an audit passes. The view is display only and authorizes nothing.
<!-- check: tests/acceptance/chain-view.sh :: warm_view_reads_only_head_and_root -->
<!-- check: tests/acceptance/chain-view.sh :: cold_view_reads_the_whole_chain -->
<!-- check: tests/acceptance/chain-view.sh :: cold_and_warm_reports_are_equal -->
<!-- check: tests/acceptance/chain-view.sh :: the_strict_read_settles_the_view -->
<!-- check: tests/acceptance/chain-view.sh :: publication_extends_the_view -->
<!-- check: tests/acceptance/chain-view.sh :: relation_history_reads_whole_nodes -->
<!-- check: tests/acceptance/chain-view.sh :: changed_segment_falls_back_to_the_strict_read -->
<!-- check: tests/acceptance/chain-view.sh :: warm_view_answers_over_a_missing_original -->
<!-- check: tests/acceptance/chain-view.sh :: generation_audit_finds_the_missing_original -->
<!-- check: tests/acceptance/chain-view.sh :: after_a_failed_audit_the_report_is_not_answered_from_the_view -->
<!-- check: tests/acceptance/chain-view.sh :: after_a_passing_audit_the_report_is_the_same -->
<!-- check: tests/acceptance/chain-view.sh :: audit_finds_a_rewritten_view_and_names_the_repair -->
<!-- check: tests/acceptance/chain-view.sh :: removing_the_view_and_auditing_recovers -->
<!-- check: tests/acceptance/chain-view.sh :: inventory_accepts_a_store_with_a_view -->

The same holds for membership walks that look for particular saves on this
chain (a report window's own saves, a start-binding receipt, a confirmation's
observed capsule): a walk that cannot finish (an unreadable candidate, head or
ancestor, an invalid edge, a cycle, or the node or byte limit) is
`task_history_unavailable:<reason>`, never "not in this task". A report then
says that this update's saves could not be read in full, rather than showing no
progress and no obligation changes. Such a provision does not advance the
provided range while the reason may be transient (a read failure), so those
saves are retried by the next report; after two such provisions in a row, or at
once for a structural reason (a node or byte limit, a cycle, an invalid edge),
it gives up: the range advances and the report says those saves will not be
retried or reported later. An assistant echo of a provision carries the same
fields. A binding or confirmation is refused with that reason.
<!-- note: the fixture reaches this state synthetically (selection rewound, the save's bytes removed), standing for a save unreadable after gc, archiving or rollback. -->
<!-- check: tests/acceptance/report-chain.sh :: unreadable_window_save_is_said_not_hidden -->
<!-- check: tests/acceptance/report-chain.sh :: unreadable_window_save_record_holds_range -->
<!-- check: tests/acceptance/report-chain.sh :: echoed_unreadable_report_keeps_its_fields -->
<!-- check: tests/acceptance/report-chain.sh :: second_unreadable_report_still_retries -->
<!-- check: tests/acceptance/report-chain.sh :: third_unreadable_report_gives_up -->
<!-- check: tests/acceptance/report-chain.sh :: after_giving_up_the_range_moves_on -->

A query-local reader reuses content-verified nodes but checks each consumed
relationship (including join children and fork/adopt provenance). It is not a
persistent cache, a filesystem snapshot, or permission to skip validation in a
later request. Loose/archive resolution and private-file admission remain in
force. Retention is bounded by 4,096 objects and the existing lineage byte
envelope (129 times the capsule size limit). A full cache is evicted and objects
are reloaded with the ordinary checks; cache capacity cannot reject an otherwise
admissible query. Per-capsule and per-edge admission budgets still apply.
No persistent data, user request or environment flag can weaken these checks.
<!-- check: tests/acceptance/report-chain.sh :: chain_nodes_read_hashed_and_decoded_once -->

The query reader computes rotation-content digests (of a capsule without its
lineage and location fields) only for a resume edge to its first parent that
keeps the same work and whose workspace identity differs from the parent's
only by a repository-fingerprint rotation or a planned relocation (see
[Basis providers](basis-providers.md)). Ordinary edges
still validate identity and head, and every node still receives byte digest,
format and permission checks. Computed rotation digests live only in that reader;
reuse cannot turn a rotation with changed state into a legal continuation.
<!-- check: tests/acceptance/report-chain.sh :: ordinary_chain_has_no_rotation_content_hashes -->
<!-- check: tests/acceptance/report-chain.sh :: rotation_report_keeps_complete_history -->
<!-- check: tests/acceptance/report-chain.sh :: rotation_hashes_only_its_two_nodes -->
<!-- check: tests/acceptance/report-chain.sh :: rotation_cannot_change_summary -->
<!-- check: tests/acceptance/report-chain.sh :: rotation_cannot_change_stage -->
<!-- check: tests/acceptance/report-chain.sh :: rotation_cannot_change_evidenceRefs -->

<!-- check: tests/acceptance/report-chain.sh :: archived_ancestor_is_verified -->
<!-- check: tests/acceptance/report-chain.sh :: partial_live_entry_does_not_hide_behind_archive -->
<!-- check: tests/acceptance/report-chain.sh :: restored_history_recovers_without_cached_failure -->

<!-- check: tests/acceptance/report-chain.sh :: broken_history_display_no_provision -->
<!-- check: tests/acceptance/report-chain.sh :: broken_history_display_failure_recorded -->
<!-- check: tests/acceptance/report-chain.sh :: history_recovery_same_message_provides_once -->

## Complete ledger input for task reports

Full report construction consumes a complete checkpoint-ledger fold for one
frozen source boundary. On first use, rule/identity change or invalid derived
state, it strictly reads the complete regular file. Warm queries may reuse the
verified prefix under the managed coverage protocol below, then strictly read
the remaining suffix. Unreadable sources are not empty facts. Duplicate keys,
non-object records and an unterminated final record are failures; unknown object
kinds remain permitted and do not change fact selection.

Capsule-chain and session validation remain independent. An unmanaged change
during a read produces `report_ledger_unavailable:source_changed`. Changed
snapshots or unterminated tails retry once with a fresh candidate, inside the
caller's original deadline; MessageDisplay's 15-second wait is not renewed.
Other read/parse failures do not retry. A tail must become complete, never be
silently omitted. `report.ledger_attempt` timing spans expose attempts. No
parsed prefix escapes a failed full query. Metadata is a change detector, not
protection against undetectable hostile filesystem mutation.
<!-- check: tests/acceptance/fixtures/ledger_read_race.py -->

A failed query supplies no report ID and does not advance the provision range.
MessageDisplay uses its existing unavailable notice and recovery path. An
ordinary save remains a separate operation with its existing outcome handling.
History-only navigation keeps its legacy tolerant ledger reader and cannot be
used to construct a complete report. No public response schema changes.

Controls: `report-chain.sh` exercises malformed/partial/non-object/duplicate-key/
invalid-UTF8 sources, missing/nonregular files, no provision on failure, recovery
of the same message, and ordinary saves. Native unit controls cover mid-read I/O
failure and deterministic append/file/directory replacement. Passing input controls alone makes no latency or action-effect claim. The
ledger-only view used by reports is specified below.

<!-- check: tests/acceptance/report-chain.sh :: missing_ledger_not_empty_counts -->
<!-- check: tests/acceptance/report-chain.sh :: nonregular_ledger_not_empty_counts -->
<!-- check: tests/acceptance/report-chain.sh :: restored_ledger_full_report -->
<!-- check: tests/acceptance/report-chain.sh :: ledger_recovery_same_message_provides_once -->
<!-- check: tests/acceptance/report-chain.sh :: ordinary_save_not_rolled_back_by_bad_report_source -->

### Unavailable source and recovery

`invalid_line:N`, `nonobject_line:N` and `incomplete_line:N` identify the first
failing one-based line. A damaged source stays unavailable until repaired;
retrying or saving again is not a repair. Preserve the original ledger and its
identity before investigation, with appropriate privacy/access controls. Do
not edit it while writers are active. Locate a verified original/backup and
check references and task membership before an explicitly authorized recovery.
Run the complete report again after recovery; failure must still not advance
provision. Do not delete or skip a bad row to make a report appear complete:
source/backing declarations may not be reconstructible from capsules alone.
<!-- check: tests/acceptance/report-chain.sh :: ledger_recovery_same_message_provides_once -->

The ledger-only explicit audit below reports the first failing line. There is
no automated recovery or repair: this path does not delete, skip or repair
source rows. A valid
recovery must preserve facts, or explicitly keep affected coverage unknown or
unavailable. Ordinary saves can succeed independently; that does not certify
the damaged ledger or supply a successful report.
<!-- check: tests/acceptance/report-chain.sh :: ordinary_save_not_rolled_back_by_bad_report_source -->

<!-- check: tests/acceptance/fixtures/ledger_read_race.py -->


### Cross-process ledger view and explicit audit

The JSONL is the sole source. Every ledger append (`checkpoint_ledger::append`) tries the
source-file flock once with `LOCK_NB`: there is no lock-wait loop. If acquired, it appends
the original record and atomically replaces a disposable coverage hint, without
adding a per-append fsync. If busy or unavailable, it still appends but does not
refresh the hint. The old stamp then forces reconstruction; a following managed
writer must not certify the skipped bytes under the old generation. Lock/hint
failure never changes a successful source append into failure. This preserves
the existing append path, not a new atomic multi-writer transaction guarantee.
<!-- check: tests/acceptance/fixtures/ledger_projection_race.py :: busy_source_save_finishes_before_unlock -->

A hint cannot authorize work, prove a save, or serve as a durability receipt.
Before persisting a view covering new bytes, the reader syncs the source outside
the source lock. It then tries the source lock once, rechecks source stamp and
observed hint, and atomically replaces the small hint without fsync. It releases
that lock before writing/syncing buckets and HEAD. Hint loss forces rebuilding.
Busy lock or a change after the completed snapshot check skips view publication;
the already checked in-memory facts remain usable. A change during parsing still
discards all candidate facts and follows the existing bounded retry. A source
sync failure prevents view publication and warns, without invalidating the
already checked query or changing the original append outcome. No selection or
session locks are acquired inside these locks. This is not a high-concurrency
capacity or filesystem-I/O latency guarantee.

The hint contains a rule, generation and source device/inode/size/timestamps.
A matching hint permits reuse only of the matching view generation. Missing or
unexplained hints, replacement/truncation, rule changes and damaged view files
force a strict full scan. A metadata-preserving unobserved mutation is outside
the hot-path guarantee; the explicit audit reads source bytes. The hint and
view files are derived: an append that leaves the hint stale, such as one by
an earlier version, forces a strict full scan.

The disposable `.report-fold-v1` view contains 32 checkpoint-key buckets and
one ordered claims bucket, plus a checksummed HEAD with bucket digests, covered
byte/row position, rule/generation and a rolling digest over **every** raw row.
The existing native Facts fold remains the sole classifier: last checkpoint
per digest wins, and rows of the four claim kinds (`obligation_source`, `requirement_backing`,
`requirement_interpretation`, `requirement_claim_unbound`) keep every
duplicate in order. No task,
project, authorization, resource observation or report provision cursor moves
into this view. Queries still return complete report inputs; they load relevant
folded rows, not the ignored projection payloads.

A separate `.report-fold-v1.lock` serializes derived-view readers, publishers
and audits, never source writers. It is attempted once without waiting. A busy
or unavailable derived lock makes ordinary reports strictly read the frozen
source without using or publishing a view; known audit failures still reject.
Explicit audit instead returns `audit_view_busy_or_unavailable` and must be
retried, so it cannot compare or clear a moving audit checkpoint. Neither lock
is a second source of task state. Source parsing, syncing and bucket writes do
not hold the source lock. Dirty buckets are written before HEAD. An interrupted
or failed publication cannot validate a mixed view: a digest mismatch forces
reconstruction. An unavailable view location does not prevent returning a
successfully checked source result. Once the coordination lock file exists, no-change queries write no view or hint. A timed-out query may have updated this
derived view, but cannot publish a report, source fact or provision cursor;
read-only report semantics refer to those authoritative objects. Bucket count is bounded, but folded fact size
still grows with the relevant source facts; the rest of the report is not
built incrementally.
<!-- check: tests/acceptance/fixtures/ledger_projection_race.py :: busy_view_reads_source_without_publishing -->

`memory audit-ledger` is an operator/diagnostic automation command, not an agent
confirmation. It rereads all frozen ledger bytes with the same strict parser,
recomputes the fold, and, where a valid prior view exists, compares the covered
prefix digest and facts before processing new rows. It does not authenticate
human authorship, audit capsule/session bytes, provide a report, or advance a
report cursor. A malformed/missing derived view is rebuilt from source; a valid
prior view with divergent covered bytes is an explicit audit failure. This
comparison is to the retained checkpoint, not an immutable signed historical
ledger. A full rebuild after an unexplained generation change establishes a
new checkpoint; it is not proof that earlier unobserved changes never happened.
<!-- check: tests/acceptance/report-ledger-projection.sh :: audit_detects_changed_covered_bytes -->

On divergence, keep the prior view for comparison and record an audit
failure marker; hot reports refuse with `audit_required`. Preserve originals,
restore a verified source, then rerun audit. A successful audit removes the
marker. If the prior view is unavailable while a failure marker exists, audit
refuses with `audit_recovery_checkpoint_unavailable`; losing the checkpoint
does not clear a known failure. Never delete source rows or the failed-audit marker merely to make a
report succeed. If the prior derived checkpoint itself is wrong/unavailable,
explicitly authorized recovery must establish the correct source and rebuild
that derived state; no automatic bypass is supplied. Failure to record the
marker is reported as `failure_record_unavailable`, not as a successful audit.
<!-- check: tests/acceptance/report-ledger-projection.sh :: known_audit_failure_blocks_hot_report -->

Timing counters measure ledger source bytes/rows parsed, loaded buckets, dirty
bucket writes and failed view publication. Lock wait has its own span. They
measure work, not the validity of all report sources. Source and publication
fsync costs, cold builds, ordinary saves, initialized MCP and CLI reports must
be measured separately; the file view makes no claim about database
stores or whole-product latency.
<!-- check: tests/acceptance/report-ledger-projection.sh :: explicit_audit_reads_all_bytes_once -->

<!-- check: tests/acceptance/report-ledger-projection.sh :: cold_build_checks_every_source_row -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: cross_process_warm_report_reads_no_source_rows -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: cold_warm_complete_report_identical -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: idle_report_does_not_republish_view -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: managed_save_preserves_epoch_and_new_progress -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: managed_save_tail_does_not_reparse_full_source -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: old_writer_forces_full_rebuild -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: broken_derived_bucket_rebuilds_from_source -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: bad_tail_not_partial_success -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: explicit_audit_reads_all_bytes_once -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: audit_detects_changed_covered_bytes -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: known_audit_failure_blocks_hot_report -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: repaired_original_audit_restores_reports -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: cache_failure_does_not_refuse_saved_progress -->
<!-- check: tests/acceptance/report-ledger-projection.sh :: audit_does_not_create_or_advance_report_provision -->

<!-- check: tests/acceptance/report-ledger-projection.sh :: lost_checkpoint_does_not_clear_known_audit_failure -->

<!-- check: tests/acceptance/fixtures/ledger_projection_race.py :: busy_source_save_finishes_before_unlock -->
<!-- check: tests/acceptance/fixtures/ledger_projection_race.py :: busy_source_start_finishes_before_unlock -->
<!-- check: tests/acceptance/fixtures/ledger_projection_race.py :: skipped_coverage_forces_complete_rebuild -->
<!-- check: tests/acceptance/fixtures/ledger_projection_race.py :: changed_during_sync_skips_stale_publication -->
<!-- check: tests/acceptance/fixtures/ledger_projection_race.py -->

### Repeated public reads after cache loss

With missing generation facts and no usable chain view, consecutive reports
on the default task read the original chain and agree on its contents. With
all generation facts missing on the synthetic chain, one start rebuilds them;
subsequent reports hit the view, read at most the head and root and need no
generation source reads. A start can already have a valid head fact when
an interior fact is missing. In this case recovery of the interior fact is
not guaranteed; the strict read remains available. A registered reader
continues to serve the complete report when cache publication is unavailable.
<!-- check: tests/acceptance/fixtures/write_time_readers.py :: default-generation-loss -->
<!-- check: tests/acceptance/fixtures/write_time_readers.py :: missing-interior -->
<!-- check: tests/acceptance/fixtures/write_time_readers.py :: start_can_rebuild_the_same_default_fixture -->
<!-- check: tests/acceptance/fixtures/write_time_readers.py :: read_only_report_preserves_content -->

When `sessions/.active-index` is absent, a reader scans the session
directories directly and does not recreate it; a command that writes session
records recreates it. While it exists, a reader that takes the catalog rebuild
lock without waiting can rebuild and publish the catalog manifest; when that
lock is busy, the reader still scans every session and publishes nothing.
<!-- check: tests/acceptance/fixtures/write_time_readers.py :: busy_catalog_reads_all_sessions -->
<!-- check: tests/acceptance/fixtures/write_time_readers.py :: catalog_recovers_after_release -->

## Report language

The installation-wide setting `vcord config report-language [auto|en|zh]` applies to newly generated report labels. With `auto` (the initial setting), terminal labels are English. In chat the latest user instruction supplies the language signal. Quoted names and code are excluded; ambiguous or absent language evidence defaults to English. Without an instruction, the display hook can use the reply and MCP can use the saved task text. A single terminal report accepts `vcord --lang en memory report` or `--lang zh`. User and agent text retains its original wording. Retrieval by report ID returns the recorded text and digest in the original language.
