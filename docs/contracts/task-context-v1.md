# Task context: selected work, resource and evidence

A successful ordinary `memory_start` of an existing saved task binds that task
for this stdio connection. `history`, `details` and resource previews do not
select it. Explicit launcher bindings still constrain every request. A
conflicting selection refuses; it does not switch a running connection.
Restart discards the connection value. Select again, or use an explicit task
ID. A client multiplexing independent chats must isolate connections; the
server does not infer a chat identity from a process or cwd.
<!-- check: tests/acceptance/task-context-chain.py :: parallel_connections_are_isolated -->
<!-- check: tests/acceptance/task-context-chain.py :: history_preview_does_not_switch -->
<!-- check: tests/acceptance/task-context-chain.py :: restart_does_not_infer_a_binding -->

`work_selection::TaskContext` owns the resolved stable `work_id`, resource
locator, existing storage selection and optional legacy generation. `select`
is explicit admission; `snapshot` reads the existing selected pointer and
verified lineage without Git or cwd; `require_active` checks lifecycle;
`require_resource` separately checks the actual [world](verification-events-v1.md#world) before execution. A
snapshot is task state, not permission or proof of current resource validity.
No second task store or selected pointer is created.

Legacy default tasks retain their original capsule bytes and storage scope.
Their connection identity is a domain-separated hash of the verified
independent lineage root, not the latest capsule. Normal saves retain it.
`start --fresh` closes old work; the first new independent save creates the new
generation. An old connection cannot save or execute through that transition.
Default aliases are selected through MCP with their original locator (the
workspace where they were saved); selecting one never moves it or looks it up
in another workspace. The list of recently saved work shown outside a
workspace (below) is navigation only and selects nothing.
<!-- check: tests/acceptance/task-context-chain.py :: default_id_reselects_after_restart -->
<!-- check: tests/acceptance/task-context-chain.py :: fresh_has_new_stable_id -->
<!-- check: tests/acceptance/task-context-chain.py :: closed_to_new_work_changes_id -->

Verification snapshots attribution at launch. The native event and receipt
carry that stable identity even if another process closes/replaces the task
before execution finishes. Default-task reports and saved check experience
include these new attributed events. Old unassigned observations remain
unassigned; neither same cwd nor nearby time assigns them retrospectively.
A default task without a successful selection retains the existing unassigned
behavior, with `no_task_selected_at_launch` in its receipt. Same-generation
cache reuse is retained; another generation cannot acquire its execution.
<!-- check: tests/acceptance/task-context-chain.py :: selected_default_verify_is_attributed -->
<!-- check: tests/acceptance/task-context-chain.py :: completion_keeps_launch_task_after_external_fresh -->
<!-- check: tests/acceptance/task-context-chain.py :: MCP_report_has_actual_check -->
<!-- check: tests/acceptance/task-context-chain.py :: same_generation_reuses_without_another_run -->

The adapter resolves binding before the requested cwd. Metadata operations use
the bound task's original locator. Verification in a non-resource directory,
another world, or a replacement repository refuses before running. This does
not authorize resource migration: relocation, durable host-session bindings,
project hierarchy and multi-world consolidation retain their own protocols.
<!-- check: tests/acceptance/task-context-chain.py :: cwd_drift_does_not_lose_selected_metadata -->
<!-- check: tests/acceptance/task-context-chain.py :: same_path_replaced_repository_cannot_execute -->

Pure MCP carries no authenticated user-message channel. `trusted_user_input`
is false; agent-supplied text remains a proposal and cannot invent a quote or
lift a hard boundary. Hook adapters must supply their independently observed
sources, not relabel model arguments as user instructions.
<!-- check: tests/acceptance/task-context-chain.py :: MCP_cannot_invent_user_quote -->

## Display: which task, how its next came to be, what else is here

Every start names the task it is about, the same way for the hook text, the
CLI JSON, and the MCP full and compact replies (`task` in the JSON; the
`task:` line in the first screen's header, which the budget never drops):
the stable `work_id` with its selection kind — `default` under the
workspace's canonical default id, `explicit` for a named task, `none` when
nothing is saved yet — and how this consumer is bound (`process` through
`CORD_PLG_WORK_ID`, `connection` after a successful MCP start, else `none`).
<!-- check: tests/acceptance/task-selection-display.py :: default_task_has_canonical_id -->
<!-- check: tests/acceptance/task-selection-display.py :: explicit_start_names_explicit_selection -->
<!-- check: tests/acceptance/task-selection-display.py :: process_binding_is_named -->
<!-- check: tests/acceptance/task-selection-display.py :: mcp_full_task_bound_to_connection -->
<!-- check: tests/acceptance/task-selection-display.py :: mcp_compact_keeps_task -->
<!-- check: tests/acceptance/task-selection-display.py :: hook_text_has_the_same_task_line -->
<!-- check: tests/acceptance/task-selection-display.py :: fresh_start_names_no_task_yet -->

The saved `next` is shown with the capsule's own word for it — `declared` in
that save, `inherited` from an earlier save, `derived` by a tool — with the
save's file time and capsule digest. Who first wrote it and when is not
recorded and is not guessed. The screen says that `next` is the saved plan,
not a new user authorization: the current user instruction and the
constraints in force decide. This is a display rule, not evidence about how
a model acts on it.
<!-- check: tests/acceptance/task-selection-display.py :: default_task_names_next_provenance_declared -->
<!-- check: tests/acceptance/task-selection-display.py :: inherited_next_is_named_inherited -->
<!-- check: tests/acceptance/task-selection-display.py :: text_says_next_is_not_authorization -->

For a default task the screen offers the way to work on something else
here, by binding state, and only a way that works: from the CLI, `start
--new-task` then `--work-id`; on an MCP connection, which is bound to this
task, create the task by CLI and select it as the first `memory_start` of a
separate connection. The bound connection does not switch, and still refuses
`new_task`. The help is droppable; the identity line is not.
<!-- check: tests/acceptance/task-selection-display.py :: text_offers_new_task_for_other_work -->
<!-- check: tests/acceptance/task-selection-display.py :: mcp_full_help_names_a_separate_connection -->
<!-- check: tests/acceptance/task-selection-display.py :: bound_connection_refuses_new_task_as_before -->
<!-- check: tests/acceptance/task-selection-display.py :: offered_route_selects_the_other_task -->
<!-- check: tests/acceptance/task-selection-display.py :: budget_keeps_task_identity -->
<!-- check: tests/acceptance/task-selection-display.py :: budget_drops_help_before_obligations -->

A binding decides before the directory does: a host session bound to a task,
or a process bound to an explicit task, started outside any workspace starts
that task from its own workspace. Only when nothing is bound does a directory
that is not a workspace get, instead of silence, where saved work is: the
workspaces below it when it is a container, otherwise the most recently saved
tasks anywhere — at most five, most recent first by the saved record's file
time, each with workspace, task, branch, a short objective, whether it is open
or closed, whether the path still exists, and whether the scan was complete;
retired records are left out. The root directory
lists nothing, and a host-wide hook with nothing saved anywhere stays silent
rather than announcing an empty list every session; the CLI and MCP starts
still fail with the empty list and the way out. Nothing is selected, loaded
or written; the list is the same
in the hook text, the CLI JSON (`workspaces_recent`, `scan_complete`) and
the MCP full and compact replies.
<!-- check: tests/acceptance/task-selection-display.py :: bound_process_outside_starts_its_task -->
<!-- check: tests/acceptance/task-selection-display.py :: bound_hook_outside_shows_the_task_not_the_list -->
<!-- check: tests/acceptance/task-selection-display.py :: non_git_json_fails_with_recent_list -->
<!-- check: tests/acceptance/task-selection-display.py :: recent_list_is_bounded_and_ordered -->
<!-- check: tests/acceptance/task-selection-display.py :: non_git_hook_is_not_silent -->
<!-- check: tests/acceptance/task-selection-display.py :: root_lists_nothing -->
<!-- check: tests/acceptance/task-selection-display.py :: mcp_full_outside_lists_saved_work -->
<!-- check: tests/acceptance/task-selection-display.py :: mcp_compact_outside_keeps_the_list -->

A session binding routes only while its task is still selectable in its
workspace. A session whose bound task was replaced by a fresh start, closed, or
cannot be verified now is told so both inside and outside Git (`task_binding_stale`
or `task_binding_unverifiable`, with the task, its workspace and the ways
out); nothing is loaded in its name, no other task is read in its place, and
the binding is not replaced — the user re-selects explicitly. A binding that
still holds starts its task as before. Start checks that binding before cwd
classification and uses its storage selection. A stale default's canonical ID
is not advertised as an explicit-task recovery command. The way out inspects
the current task from a new session; it neither restores the old task nor
changes the old session binding.
<!-- check: tests/acceptance/task-selection-display.py :: bound_session_inside_resumes_its_task -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_inside_loads_nothing -->
<!-- check: tests/acceptance/task-selection-display.py :: bound_start_in_other_git_still_reads_bound_task -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_in_other_git_loads_nothing -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_survives_round_trip_unchanged -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_offers_current_inspection_not_old_id -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_inspection_command_works -->
<!-- check: tests/acceptance/task-selection-display.py :: new_host_can_read_current_default -->
<!-- check: tests/acceptance/task-selection-display.py :: inspection_does_not_rebind_old_session -->
<!-- check: tests/acceptance/task-selection-display.py :: bound_session_outside_resumes_its_task -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_outside_loads_nothing -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_names_task_workspace_and_way_out -->
<!-- check: tests/acceptance/task-selection-display.py :: stale_binding_is_not_replaced_by_the_new_default -->
<!-- check: tests/acceptance/task-selection-display.py :: new_default_itself_is_untouched -->

The text form of the list is bounded in UTF-8 bytes (2,000) by whole
entries: the heading and the way to continue are always present, an entry too
long on its own is shortened and says so, and entries left out are counted in
the text; the JSON carries them all. The text never implies that everything
is shown when it is not. Ordering uses the record's full file time; the time
is shown to the minute.
<!-- check: tests/acceptance/task-selection-display.py :: long_list_within_byte_budget -->
<!-- check: tests/acceptance/task-selection-display.py :: long_list_keeps_the_way_out -->
<!-- check: tests/acceptance/task-selection-display.py :: long_list_entries_are_whole -->
<!-- check: tests/acceptance/task-selection-display.py :: long_list_declares_what_is_left_out_or_shortened -->
<!-- check: tests/acceptance/task-selection-display.py :: same_minute_saves_keep_real_order -->

`scan_complete` is true only when every record was read: a limit, an
unreadable directory or entry, or a record that could not be read or parsed
leaves the set partial, and records skipped as unreadable are counted
(`scan_skipped_unreadable`) and said in the text. The scan ending is never
reported as the set being complete. An absent selections directory is empty
and complete.
<!-- check: tests/acceptance/task-selection-display.py :: unreadable_record_makes_scan_partial -->
<!-- check: tests/acceptance/task-selection-display.py :: unreadable_record_is_said_in_text -->
<!-- check: tests/acceptance/task-selection-display.py :: restored_record_makes_scan_complete_again -->

Full replies expose connection/source metadata in `task_context`. Compact
replies keep the selected `work_id` without repeating that invariant metadata;
its omission grants no source authority. Unbound reasons and refusal guidance
remain visible. Existing compact size gates remain unchanged.
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_task_identity_without_connection_metadata -->


Limit: the isolated managed-verifier route requires an explicit stored
task; default connection aliases refuse with
`task_context_managed_default_unsupported`. No public runner protocol or
attribution is silently changed. Existing explicit-task managed calls retain
their route. Desktop chat/process isolation, hook integration and physical
relocation require separate host acceptance; stdio tests do not prove them.
<!-- waiver: managed default aliases and real-host integration remain explicitly unqualified; the ordinary stdio checks above do not establish those paths. -->


## Persistent default-generation derivation

Default task identity derives from the original primary root: an independent,
fork or adopt edge ends the walk to that root and a resume or join edge
continues it. The derivation adds no capsule field or selected pointer. CLI/MCP default selection shares a
content-addressed `task-generation/v1` derived index. A normal current snapshot
still verifies its head and immediate lineage; a hot root lookup trusts the
previously verified historical prefix. It does not rehash every old byte.

A first cold lookup verifies the original objects and records small root,
depth and byte-budget facts. A later process reuses them, and a new tail extends
them. Source publication opportunistically extends a warm parent; a missing or
unwritable view never converts a successful source save into failure. Cold
rebuilds are never performed under the publication lock. An explicit task's
save may settle its cold parent once before taking that lock, best effort and
skipped while an audit runs or any audit marker exists; this is the only
rebuilding reader explicit tasks have. Bound-anchor checks and all
task-structure source/proposal checks remain separate and strict.
Rebuilt facts are published root first, each original synced before its fact,
so an interrupted rebuild keeps its root-side progress and the next one resumes.
Originals are made durable in batches of 64: each is handed to the device, one
barrier per batch makes the device keep them, then that batch's facts are
written; an interruption loses at most one batch of progress.
<!-- check: tests/acceptance/fork-join-root.sh :: settle_makes_originals_durable_in_batches -->
A head whose lineage exceeds the derivation limits is remembered as such (a
disposable note beside the facts, never read by audit); a save does not re-walk
it, and a head above it is judged from its parent's note with one read.
<!-- check: tests/acceptance/fork-join-root.sh :: marked_oversize_head_is_not_walked_again -->
<!-- check: tests/acceptance/fork-join-root.sh :: head_above_oversize_parent_is_judged_with_one_read -->
<!-- check: tests/acceptance/fork-join-root.sh :: cold_child_parent_is_settled_before_the_lock -->
<!-- check: tests/acceptance/fork-join-root.sh :: interrupted_settle_keeps_root_side_progress -->
<!-- check: tests/acceptance/fork-join-root.sh :: next_settle_resumes_above_progress -->
A task registered from a workspace's default task reads the same root: its
lineage root carries no task id, and the registration names that root, before
and after the repository's identity is migrated. A root without a task id that
the registration does not name is not the task's: the save walks.
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: save_on_a_task_registered_from_the_default_reads_its_root_without_a_walk -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: saves_after_an_identity_migration_read_the_root_without_a_walk -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: facts_naming_another_default_root_fall_back_to_the_walk -->
<!-- check: tests/acceptance/task-generation-projection.sh :: published_generation_is_warm -->
<!-- check: tests/acceptance/task-generation-projection.sh :: damaged_view_rebuilds_one_node -->
<!-- check: tests/acceptance/task-generation-projection.sh :: independent_root_changes_generation -->

`memory audit-generation` is an operator/diagnostic automation entry. It audits
all cached coverage heads and remembered failed/interrupted audit heads using original bytes,
including archived-source fallback; it does not attest all uncached storage or
provide a task report. Historical external corruption can remain undetected
until audit. The returned scope must remain visible. A failed/interrupted audit
requires source repair and successful audit; deleting disposable views cannot
erase this status. The same audit rederives the history facts
(`task-history/v1`, `docs/contracts/task-structure-v0.md`) of every node it
reads and fails on a stored fact or change body that differs; history facts
are neither read nor written while an audit runs or a failure is remembered.
A history-fact failure is remembered at the capsule it was found at, whatever
its reason; the repair is removing the disposable `history-v1` view inside the
generation view (it is rebuilt from the originals) and a passing audit, and
the audit's error says so.
The diagnostic does not select a task or mutate source
capsules. Its derived-store lock is nonblocking and never locks source writes.
<!-- check: tests/acceptance/task-generation-projection.sh :: explicit_audit_reads_sources -->
Failure scope is the remembered default generation, not the whole prefix. An
independent generation may continue; the affected generation cannot resume
merely because its cache was deleted or its source was repaired. A successful
original-byte audit of the remembered head clears that failure. Old head-only
markers use an uncached membership walk until audited. Invalid markers remain
errors rather than being treated as absent.
<!-- check: tests/acceptance/task-generation-projection.sh :: failed_old_generation_allows_independent_start -->

While an auditor holds the derived-store lock, readers fall back to a bounded,
uncached original-byte walk. They do not publish views, sync sources, or clear
audit status. Known failures are still enforced before and after the read;
only a live auditor's pending entry is nonblocking. Pending status left after
an interrupted audit requires a successful retry. Retrying cannot overwrite a
previous failure with another head. This fallback may be slow; it is not a
promise of bounded wall time or an atomic snapshot against external writes.
Bound-anchor consumers use the same failure scope and fallback.
<!-- check: tests/acceptance/task-generation-projection.sh :: failed_old_generation_allows_independent_start -->
<!-- check: tests/acceptance/task-generation-projection.sh :: failed_old_generation_allows_independent_save -->
<!-- check: tests/acceptance/task-generation-projection.sh :: failed_scope_survives_cache_loss_without_global_refusal -->
<!-- check: tests/acceptance/task-generation-projection.sh :: repair_without_audit_stays_rejected -->
<!-- check: tests/acceptance/task-generation-projection.sh :: independent_recovery_remains_warm -->
<!-- check: tests/acceptance/task-generation-projection.sh :: live_audit_start_uses_original_bytes -->
<!-- check: tests/acceptance/task-generation-projection.sh :: live_audit_fallback_does_not_publish_or_clear_marker -->
<!-- check: tests/acceptance/task-generation-projection.sh :: live_audit_mcp_full_ready -->
<!-- check: tests/acceptance/task-generation-projection.sh :: live_audit_mcp_compact_ready -->
<!-- check: tests/acceptance/task-generation-projection.sh :: live_audit_does_not_bypass_known_failure -->
<!-- check: tests/acceptance/task-generation-projection.sh :: live_audit_damaged_current_source_still_rejected -->
<!-- check: tests/acceptance/task-generation-projection.sh :: interrupted_audit_requires_successful_retry -->
<!-- check: tests/acceptance/task-generation-projection.sh :: interrupted_audit_recovers_by_verified_retry -->
<!-- check: tests/acceptance/task-generation-projection.sh :: explicit_audit_reads_sources -->
<!-- check: tests/acceptance/task-generation-projection.sh :: audit_detects_historical_damage -->
<!-- check: tests/acceptance/task-generation-projection.sh :: dropping_views_does_not_clear_failed_audit -->
<!-- check: tests/acceptance/task-generation-projection.sh :: repaired_sources_require_successful_audit -->
<!-- check: tests/acceptance/task-generation-projection.sh :: audit_does_not_change_selection -->

This derivation is not a report-history, session-contribution or authorization
index. Its counters only establish generation lookup work; the complete start,
save, report and hook costs require separate measurement. Large-history checks
run the actual CLI in separate processes. Cold work may scale with history;
warm generation reads must not scan that history again. Explicit whole-history
report limits are retained, independently of the generation index's bounds.
<!-- check: tests/acceptance/task-generation-projection.sh :: generation_1000_restart_no_old_reads -->
<!-- check: tests/acceptance/task-generation-projection.sh :: generation_2000_restart_no_old_reads -->
<!-- check: tests/acceptance/task-generation-projection.sh :: generation_2000_only_new_suffix -->

Only one process rebuilds a cold head at a time. A contender receives an
explicit retry response without changing selection; a warm head does not wait
for that rebuild lease. This is per-head contention control, not a claim that
concurrent rebuilds of different heads have bounded aggregate I/O.
<!-- check: tests/acceptance/task-generation-projection.sh :: warm_process_does_not_wait_for_rebuild_lease -->
<!-- check: tests/acceptance/task-generation-projection.sh :: cold_process_returns_retry_without_second_builder -->
<!-- check: tests/acceptance/task-generation-projection.sh :: cold_process_recovers_when_builder_releases -->
