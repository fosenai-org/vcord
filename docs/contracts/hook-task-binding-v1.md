# Hook task binding v1

A host session binds to the task of the workspace it works in. Session start
leaves the binding as it was, including an unbound session. Ordinary tool
events do not select a task or run Git to choose one. For an active
repository task whose capsule carries `task_address`, a successful
`memory_start` receipt can establish or replace the session binding. The
requested `work_id` must match the ID in the receipt, and the hook verifies
the receipt's capsule against that task's history in this workspace.
The session's first user instruction from a Git workspace with a saved task
can also select it through the native task context
(`work_selection::TaskContext`, task-context-v1), recording the binding in
hook state (`task_binding`: stable `work_id`, storage selection, workspace),
with a `task_bound` event. The binding governs events the host leaves unnamed.
A `work_id` on the host event itself supplies attribution for that event
(explicit-task-selection-v1). The binding does not override that attribution.
That field alone neither establishes nor changes the session binding. A cwd
change alone never rebinds. Every unnamed
event of a bound session carries the task's stable id as `task_id` beside its
storage attribution, which the binding does not change.
<!-- check: tests/acceptance/hook-task-binding.sh :: session_binds_to_the_workspace_task_once -->
<!-- check: tests/acceptance/hook-task-binding.sh :: recorded_instruction_carries_the_stable_task_id -->
<!-- check: tests/acceptance/hook-task-binding.sh :: cwd_change_did_not_rebind -->
The binding decides the task before any selection is made: an unnamed event
of a bound session is that task's for state, saves, records, report and
structure delivery (its storage selection). A named event's words belong to
the named task alone, so they cannot authorize the bound or default task.
<!-- check: tests/acceptance/hook-task-binding.sh :: named_event_is_the_hosts_attribution_not_the_bindings -->
<!-- check: tests/acceptance/hook-task-binding.sh :: unnamed_event_from_outside_is_the_bound_tasks -->
<!-- check: tests/acceptance/hook-task-binding.sh :: report_follows_the_bound_task_not_the_named_one -->
<!-- check: tests/acceptance/hook-task-binding.sh :: task_As_words_authorize_A_only -->

In Codex, a delegated window can receive its opening instruction as tool
output. In an unbound window, the first successful MCP read of the workspace
default can establish the binding from the receipt. The hook checks the
workspace, active default task ID and exact current checkpoint before binding.
The binding event records `source: start_receipt`. The delegation contributes
no user instruction. Explicit task selection keeps its existing rules.

A binding is validated on every event against the task's current state: the
explicit task must still be selected; a default task must still be the same
generation (its independent root, read from the anchor the binding kept) and
not closed. A stale binding (the task ended, or `start --fresh` replaced the
default) is refused, not followed: the session is told once at its next
instruction, its words are recorded unassigned, its report line becomes a
sentence, saves are refused, and nothing is assigned to the current task. A
new session binds afresh; named events keep working as the host's own.
<!-- check: tests/acceptance/hook-task-binding.sh :: stale_binding_is_told_once_and_not_followed -->
<!-- check: tests/acceptance/hook-task-binding.sh :: new_default_cannot_quote_the_stale_sessions_words -->

After the default task of a workspace is registered as a repository task, a
session bound before the registration is refused with
`task_binding_registered`. It is told once, at its next instruction, the
registered task's id (from the binding it proves) and the selection that
leads back: `memory_start` with that workspace and `work_id`. The successful
receipt of that call, observed by PostToolUse, installs the binding; a failed
receipt does not. Words said before it are recorded unassigned and are not
adopted later.
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: old_session_names_the_registered_task_and_the_way_back -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: old_session_binds_after_the_verified_receipt -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: failed_selection_receipt_does_not_bind -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_from_the_unbound_gap_are_not_adopted -->

A session that starts afterwards in that workspace is bound by its first
instruction: the source fence at that location (the marker registration
leaves in place of the default task's pointer; see repo-task-addressing-v1)
proves which registered task
the default became, and the task must still take instructions. That
instruction is recorded for the task, receives the task's structure as any
bound instruction does, and can be quoted like any other; a later explicit
selection of the task changes nothing. The attempt is recorded
(`task_bind_attempted`) before the binding takes effect and `task_bound`
only after it has, once: an attempt row alone does not say whether the
binding took effect. Instructions of one session that arrive together are
taken in turn, so only one of them establishes the binding and the
structure is given once. The receipt of a selection takes the same turn, so
a first binding prepared before it does not replace it. A hook saving
counters or Stop state preserves a selection committed since that hook read
its state. An unnamed instruction or a receipt that cannot take its turn
within the wait decides nothing: the
instruction is recorded unassigned and told so, the receipt installs no
binding, and the binding and what was delivered stay as they were. A host
notification or forwarded message does not ask the user to repeat it. An event
with a valid explicit task ID keeps its own attribution and can receive that
task's structure and advance its delivery cursor without binding the session.
When the attempt
or the binding cannot be written, the session stays unbound, the instruction
is recorded unassigned and is not adopted later, and the next instruction
tries again. So are words said while the workspace
or its task cannot be verified; only a workspace verified to have no active
task leaves them for its first save. Pasted material in the instruction
binds with it but is cited as material, never as the user's requirement. A
registered default is never described as a task without structure, and
neither is a workspace that cannot be identified for this instruction: the
ask waits until the structure state is known. Another worktree of the
repository has no such fence: it is not pointed at the task; it names it.
The start of a session known to have no binding, at that worktree, selects
that same task for its first screen by the same proof and records the
selection (`work_selected`, written before the screen is rendered: it says
which task was selected, not that the host showed it); it does not bind the
session, and a session left open from before the registration does not fail
it. A session whose binding cannot be read is not known to be unbound: its
start selects nothing and records no selection. A present null binding also
prevents automatic selection. When the binding key is absent, the same
session’s journal must be readable if it exists. A prior `task_bound` or a
successful start receipt naming the selected task prevents automatic selection;
a screen selection (`work_selected`) alone allows another start before the
first instruction. The start of an unbound
session at another worktree shows nothing of the task.
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_start_at_the_source_worktree_shows_the_registered_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: second_start_before_the_first_instruction_shows_the_registered_task_again -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: session_start_with_a_null_binding_selects_nothing -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: session_start_with_a_lost_state_and_a_recorded_binding_selects_nothing -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_start_is_not_failed_by_a_session_left_from_before_registration -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_start_does_not_bind_the_session -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: session_start_at_another_worktree_does_not_show_the_registered_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: session_start_with_an_unreadable_binding_selects_nothing -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_first_words_bind_the_session_to_the_registered_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_is_not_told_the_task_has_no_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_first_words_receive_the_task_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_second_words_do_not_repeat_the_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: an_attempt_that_was_not_kept_is_not_recorded_as_bound -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: the_binding_that_was_kept_is_recorded_once -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instructions_arriving_together_bind_the_session_once -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instructions_arriving_together_are_given_the_structure_once -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_out_of_turn_is_recorded_unassigned_and_told -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_out_of_turn_binds_nothing -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_in_turn_binds_and_receives_the_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_out_of_turn_leaves_the_binding_and_what_was_delivered -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_out_of_turn_is_not_adopted -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: selection_out_of_turn_installs_no_binding -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: selection_in_turn_installs_the_binding -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_is_not_told_its_words_belong_to_no_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_first_words_are_recorded_for_the_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_first_words_authorize_structure_before_any_selection -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: new_session_binds_after_the_verified_receipt -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: explicit_selection_after_the_first_words_keeps_the_same_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_with_pasted_material_binds_the_session -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: pasted_material_is_not_the_users_authorization -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_whose_binding_was_not_kept_are_recorded_unassigned -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_whose_binding_was_not_kept_cannot_be_quoted -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_once_the_binding_is_kept_authorize_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_whose_binding_was_not_kept_are_not_adopted -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: binding_is_not_kept_without_its_record -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: the_instruction_sent_again_binds_once -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_at_an_unrecognizable_worktree_are_recorded_unassigned -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_at_an_unrecognizable_worktree_are_not_adopted -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_once_the_worktree_is_back_bind_and_authorize_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_after_selection_at_the_recovered_worktree_authorize_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_at_an_unidentified_workspace_are_recorded_unassigned -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_at_an_unidentified_workspace_are_not_adopted -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: words_once_the_workspace_is_readable_bind_and_authorize_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: other_worktree_is_not_pointed_at_the_registered_task -->

Only a user instruction takes the notice or binds (possibly mixed with
pasted material); a host notification or another agent's or session's
message submitted as a prompt leaves both for the next instruction. While
the binding is refused, the report line and a paused edit name the same task and selection. Once the
registered task is closed there is no way back in: a new session is told the
task is closed and readable by its id, a session bound before is told its
task ended, and a selection of it installs no binding.
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: notification_does_not_take_the_old_sessions_notice -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: notification_does_not_take_the_new_sessions_notice -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: old_session_report_line_names_the_registered_task -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: old_session_edit_is_paused_with_the_way_back -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: unidentified_workspace_is_not_asked_for_a_first_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: unrecognizable_worktree_is_not_asked_for_a_first_structure -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: another_agents_message_does_not_take_the_old_sessions_notice -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: another_sessions_message_does_not_take_the_new_sessions_notice -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: instruction_with_pasted_material_binds_the_session -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: closed_task_is_named_without_a_way_back_in -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: closed_task_takes_no_words -->
<!-- check: tests/acceptance/fixtures/registered_hook_reselect.py :: old_session_of_a_closed_task_is_told_it_ended -->

A tool event from outside the workspace belongs to the task when its target,
resolved from the real cwd (relative paths joined, `..` and symlinks
canonicalized, a not-yet-existing tail kept at its nearest existing ancestor),
lies inside the real bound workspace; the written form decides nothing. The
boundary check then sees the real file. The same protected file is refused
from any cwd and by any spelling; an unrelated file outside, and a command
run outside, are not the task's.
<!-- check: tests/acceptance/hook-task-binding.sh :: protected_absolute_path_is_refused_from_any_cwd -->
<!-- check: tests/acceptance/hook-task-binding.sh :: equivalent_spellings_of_a_protected_target_are_all_refused -->
A named event from outside keeps its own attribution and is not tagged with
the session's task, so the named task can quote it wherever it was given.
<!-- check: tests/acceptance/hook-task-binding.sh :: named_event_from_outside_keeps_its_attribution_and_authorizes_its_task -->

An event from another Git workspace in the same session is recorded in that
workspace's own log, never tagged with the session's task, and never changes
the binding: the session stays bound to its task, and an operation's location
is neither its task nor its evidence.
<!-- check: tests/acceptance/hook-task-binding.sh :: another_workspace_is_recorded_apart_and_not_tagged -->
An unnamed instruction given there belongs to no task: it is recorded
unassigned, so
neither the bound task nor the default task of that workspace can quote it.
The session is told once per workspace it moves to, with both ways out: say
it again from the bound workspace, or open a new session in this one. A
session that starts in that workspace binds and authorizes there as usual.
When the binding cannot be verified, the words are unassigned as well. If the
hook state is lost and the session log either records a binding or cannot be
read whole, the notice says only that: the task cannot be verified, and a new
session in this workspace is the way on. If the hook state file is present
but cannot be read, the words are still unassigned and no notice is given,
because the once-per-workspace record lives in that file. Only a session
whose readable log shows it never bound is left as it was.
Carrying such words to the bound task, and rebinding one session across
workspaces, are not part of this contract.
<!-- check: tests/acceptance/hook-task-binding.sh :: words_said_in_another_workspace_are_recorded_unassigned -->
<!-- check: tests/acceptance/hook-task-binding.sh :: session_bound_elsewhere_is_told_once_with_both_ways_out -->
<!-- check: tests/acceptance/hook-task-binding.sh :: default_task_there_cannot_quote_the_visiting_sessions_words -->
<!-- check: tests/acceptance/hook-task-binding.sh :: bound_task_cannot_quote_words_said_in_another_workspace -->
<!-- check: tests/acceptance/hook-task-binding.sh :: session_that_starts_in_that_workspace_authorizes_its_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: bound_session_back_in_its_workspace_authorizes_again -->
<!-- check: tests/acceptance/hook-task-binding.sh :: session_is_told_once_per_workspace_across_a_round_trip -->
<!-- check: tests/acceptance/hook-task-binding.sh :: words_said_elsewhere_after_the_binding_state_was_lost_are_unassigned -->
<!-- check: tests/acceptance/hook-task-binding.sh :: unreadable_log_keeps_words_unassigned_without_claiming_a_binding -->
<!-- check: tests/acceptance/hook-task-binding.sh :: lost_state_notice_does_not_claim_more_than_it_knows -->
<!-- check: tests/acceptance/hook-task-binding.sh :: never_bound_session_speaking_elsewhere_is_left_as_it_was -->
<!-- check: tests/acceptance/hook-task-binding.sh :: never_bound_sessions_words_are_not_marked_unassigned -->

A cwd outside any workspace does not end the task. For a bound session
the instruction, report, stop and compaction hooks run against the bound
workspace; the event keeps the real cwd as `host_cwd`. A tool run outside the
resource (a command, or a relative target) is not recorded as the task's tool
event or verification. The
instructions given outside are this task's words: they can be quoted to
change the structure.
<!-- check: tests/acceptance/hook-task-binding.sh :: instruction_from_outside_is_recorded_for_the_bound_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: report_from_outside_is_the_task_report_not_an_empty_line -->
<!-- check: tests/acceptance/hook-task-binding.sh :: tool_run_outside_the_resource_is_not_the_tasks_verification -->
<!-- check: tests/acceptance/hook-task-binding.sh :: history_keeps_the_instructions_in_order_across_the_cwd_change -->
<!-- check: tests/acceptance/hook-task-binding.sh :: instruction_given_outside_can_still_authorize -->

A session with no binding in a non-workspace cwd is told once, at its
next instruction, that nothing is bound and how to bind; its report line is
replaced by one sentence, never left empty; nothing is recorded for any task;
tool hooks stay silent. It never adopts the most recent task.
<!-- check: tests/acceptance/hook-task-binding.sh :: unbound_session_is_told_once -->
<!-- check: tests/acceptance/hook-task-binding.sh :: unbound_report_line_is_a_sentence_not_empty -->
<!-- check: tests/acceptance/hook-task-binding.sh :: unbound_session_recorded_nothing_for_the_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: unbound_tool_hook_is_silent -->

Limits: the binding lives in the host session's hook state (restart of the
host keeps it as long as the session id is kept; a new session binds again);
`start --hook` outside a workspace shows the container notice only for an
unbound session (a bound session starts its task, task-context-v1); relocation
of a workspace, project goals and managed verifiers are other protocols.

## Verification receipts and start contention

A resolved native verification receipt names a canonical task, not necessarily
an explicit storage selection. For a bound default task, a matching receipt
keeps `task_id` and the default storage selector (no `work_id`). The native
receipt and execution record retain their original task identity. A receipt
for another task, or one with no attribution, must not acquire the host's
binding: the host observation stays unassigned and cannot authorize an
exclusive default-session automatic save. Explicit selections keep their
existing `work_id`. Only the existing receipt resolver establishes resolved
references; observing a tool response does not create a second execution.
<!-- check: tests/acceptance/start-stop-recovery.py :: resolved_receipt_keeps_task_identity_without_explicit_storage_selection -->
<!-- check: tests/acceptance/start-stop-recovery.py :: verify_then_save_then_stop_preserves_default_auto_save -->
<!-- check: tests/acceptance/start-stop-recovery.py :: foreign_receipt_conflicts_with_bound_default -->
<!-- check: tests/acceptance/start-stop-recovery.py :: unassigned_receipt_stays_unassigned -->

If the selected snapshot changes during start, the consistency guard
fails. Hook output provides a SessionStart recovery notice, and JSON/MCP
output provides a retryable failure with a read command. Hook transport returns
zero so the host can consume the notice; automatic restore is recorded
as failed. Neither emits a
successful checkpoint view nor advances a successful-delivery marker. Retry
uses the same workspace and task and checks its returned identity; this does
not authorize `--fresh`, `--new-task`, or automatic default-generation changes.
There is no implicit retry loop. Existing journal records are not rewritten.
<!-- check: tests/acceptance/start-stop-recovery.py :: hook_race_is_explicit_retryable_failure -->
<!-- check: tests/acceptance/start-stop-recovery.py :: json_race_is_explicit_retryable_failure -->
<!-- check: tests/acceptance/start-stop-recovery.py :: mcp_race_is_explicit_retryable_failure -->
<!-- check: tests/acceptance/start-stop-recovery.py :: failed_hook_has_no_successful_checkpoint_body -->
