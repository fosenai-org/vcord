# Task structure v0

The task's current structure is kept by the program, not by the agent:
requirements, boundaries, scoped supersessions and suggestions, each with a
stable id (`r<revision>.<n>`), its source and its state. Every capsule carries
the structure as a snapshot (`structure`), so a decision reads one capsule and
never the lineage; an ordinary save inherits it unchanged.
<!-- check: tests/acceptance/task-structure.sh :: ordinary_save_keeps_structure -->

A change is one change set, `structure_delta` in `memory_save`:
`{read_revision, reason?, changes: [{op?, kind, text, quote?, target?, scope?, paths?}]}`.
It applies only at the revision the agent read; a later revision refuses it
(`structure_stale_read:<current>`) and nothing of it is applied. A set is whole
or nothing.
<!-- check: tests/acceptance/task-structure.sh :: stale_read_refused_with_current_revision -->

Authority: a change quoting the user's own recorded words (an instruction of a
session of this workspace; a host notification is not one) takes effect; a
change without such a quote stays a proposal; a quote that is not found refuses
the set. A suggestion is recorded and never authorized by its wording. Only the
user's words revoke; the agent may retract only its own proposal, and the
staleness that proposal caused goes with it. A revoked relation is not revived.
<!-- check: tests/acceptance/task-structure.sh :: user_quotes_take_effect -->
<!-- check: tests/acceptance/task-structure.sh :: invented_quote_refused -->
<!-- check: tests/acceptance/task-structure.sh :: host_notification_is_not_user_words -->
<!-- check: tests/acceptance/task-structure.sh :: suggestion_recorded_without_authority -->
<!-- check: tests/acceptance/task-structure.sh :: agent_cannot_revoke -->
<!-- check: tests/acceptance/task-structure.sh :: agent_text_stays_proposed -->
<!-- check: tests/acceptance/task-structure.sh :: agent_retracts_its_own_proposal -->
<!-- check: tests/acceptance/task-structure.sh :: user_words_revoke -->
Each relation records who gave its reading, `interpretation`: `user` when the
user's own words set it in force, `agent` for any inactive reading (an agent
proposal, a suggestion, or a reading of the user's words not yet in force).
`retract` withdraws an inactive reading of the agent's, whatever source it
cites; the source and the recorded instruction stay. An active relation is
never withdrawn by `retract`. One inactive reading is not the agent's alone to
withdraw: a proposed boundary on paths whose source is the user's own words.
It asks before a related edit, and what protects by the user's words only the
user takes away. A `retract` of it changes nothing in the relation (source,
`accepted`, `applicable`, paths) and it goes on asking; the request is
recorded as `revoke_proposed` with `op: "retract"` and an agent source, never
a source borrowed from a quote sent with it, and is shown to the user with
the one way to remove the proposal: a separate message containing only
`lift <id>`. A repeated `retract` keeps the first request; it neither renews
nor cancels it, and it does not clear a request that cites later words of the
user's (a mark without `op`). Such a citing `revoke` may replace a bare
request; neither lifts anything. A proposal from the agent's own text or from
material, a proposal that is not a boundary, and a boundary without paths are
withdrawn by `retract`. A relation saved without this field reads as
`user` when accepted and `agent` otherwise; a record without a source is not
raised to the user's by its quote.
<!-- check: tests/acceptance/proposal-withdrawal.sh :: users_words_set_a_path_proposal -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: retract_writers_overlap_before_publication -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: concurrent_retract_has_one_winner_and_preserves_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: report_history_contains_one_unchanged_pending_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: registration_preserves_both_pending_sources -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: transfer_adopt_preserves_both_pending_sources -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: adopted_proposal_still_asks_before_the_edit -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_retract_after_the_transfer_is_still_only_a_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: compact_after_transfer_delivers_both_pending_requests -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: retract_is_recorded_as_a_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: retract_changes_nothing_in_the_relation -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: proposal_still_asks_after_the_retract -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: retract_2_keeps_the_first_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: two_retracts_in_one_set_keep_the_first_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: retract_race_has_one_winner_and_one_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_quote_sent_with_the_retract_is_not_the_requests_source -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_citing_request_replaces_a_bare_one_and_lifts_nothing -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_bare_retract_does_not_erase_a_cited_request -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: relaxation_request_on_a_boundary_in_force_is_cancelled_and_it_still_denies -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: agents_own_proposal_is_withdrawn_and_the_users_is_not_replaced -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_proposal_without_paths_from_the_users_words_is_withdrawn_as_before -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_conditional_lift_removes_nothing -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_whole_message_lift_removes_the_proposal -->
Two changes read at the same
revision cannot both apply: the later one is refused as a stale read.
<!-- check: tests/acceptance/structure-interpretation.sh -->

A boundary with paths is in force only when the user's own complete
instruction says, in the finite grammar `boundary-map/v1`
(`rust/src/boundary_map.rs`), "do not edit" exactly those paths: the quote is a
whole clause (commas, sentence ends and line breaks end clauses; a `.` followed
by a non-space stays inside a path), it is a prohibition word plus an edit verb
plus a path list joined only by `、` (list comma), `和` (and), `或` (or), ` and ` or ` or `, and every other
clause of the message is another such prohibition, a permission on unrelated
paths, or the release suffix (`unless I say so` at the end, or `除非我说` (unless I say) /
`除非我同意` (unless I agree) right after the prohibition, joined by a comma). Quotes, code,
examples, FYI, qualifiers such as "the permissions of", conditions and related
exceptions leave the relation proposed. Registered paths may be a subset of the
clause's paths, recorded as `partial`. The runtime records the result as
`mapping` (`status`, `rule`, reason or verified paths); an agent cannot supply it.
A boundary whose whole message only grants permission refuses the set
(`structure_permission_as_boundary`). Text of unknown source stays a proposal.
Verified mappings store the same canonical paths in the relation and mapping
that the edit guard consumes (`./guard/` and `guard/**` name `guard`). This
normalization never permits absolute paths, parent traversal or malformed path
segments. The source quote remains unchanged. A mapped denial names the
verified edit action and registered paths; for a partial mapping it also names
which paths in the quoted clause this relation did not register.
A boundary accepted by an earlier version that did not map paths keeps its
state and carries no mapping.
Proposed and older relations keep the stored spelling, but the edit guard
compares every boundary the same way: `./x/`, `x/**` and `x/./` cover `x`,
never a sibling such as `x2`; `.` or `./` alone matches nothing.
<!-- check: tests/acceptance/boundary-mapping.sh -->

An accepted boundary denies an edit under it. When no accepted boundary
applies and one or more proposed boundaries with paths do, an edit tool call
(`Edit`, `Write`, `MultiEdit`, `NotebookEdit`) is answered with
`permissionDecision: "ask"`, listing every matching proposal and its source,
only when the hook runs with `CORD_PLG_HOST=claude-code` set explicitly. Other or
missing host declarations get no ask (Codex rejects it, and its `apply_patch`
input is not handled), and accepted denies apply on every host. Allowing one
call changes no relation, and the text never says the edit was allowed: it
says the edit has not been made. Each listed proposal names its own way out:
one set by the user's words is removed only by the user's `lift <id>`; one
from the agent's own text or from material the agent may `retract`.
<!-- check: tests/acceptance/proposal-withdrawal.sh :: proposal_asks_before_the_edit -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: ask_names_the_users_way_out -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: ask_does_not_read_as_an_allowance -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: each_proposal_names_its_own_way_out -->
Each ask records `boundary_prompted`
(`route: pre_ask`), once per task and tool call id in the session, as a request
sent, not as something the user saw or approved. The request digest includes
the complete tool input and current decision context. Reusing an id within the
same task with different input reports a record conflict; the newly evaluated
ask or deny still applies. Missing task/instance identity disables deduplication
explicitly. A failed append likewise does not remove the permission decision.
Bash writes are not covered.
<!-- check: tests/acceptance/boundary-mapping.sh -->

A failure to record never cancels the edit check. When this session's log
cannot be admitted, the decision is still made from the task's own binding and
structure, and is not recorded into that log. When what decides cannot be
verified (the session's task binding has ended, been replaced or cannot be
read; the structure cannot be read; or the target path cannot be placed while
the task has path boundaries), a supported edit inside the workspace is denied
as `pre_tool_policy_unavailable:<reason>`. That denial is not a user boundary,
names no relation, borrows no other task's boundaries, and changes, repairs or
rebinds nothing; the cause is also reported as a hook error. An edit outside
the workspace, a non-edit tool, or a workspace with no task gets no decision.
Once the source is readable or a task is selected again, the next call is
judged normally.
<!-- check: tests/acceptance/pretool-fault.sh -->
The check follows the edit target, including an absolute target in a bound
workspace when the host cwd is outside Git. Failed routing must not turn an
unreadable binding or an unresolvable target into a proven outside target.
With an unreadable binding and no trustworthy workspace locator, target
workspace discovery is only a scope check: it never selects a task or reads a
default task's boundaries. A reliably resolved non-workspace target remains
outside; an unknown target or a workspace target pauses pending recovery.
A present binding with missing or invalid identity fields is not an unbound
session. Failed explicit selection (including an unknown id or a conflict)
also pauses supported in-workspace edits, instead of falling back to Default.
Read/non-edit tools, genuinely unbound sessions and proven outside targets
retain their existing behavior. These fault replies reuse the existing hook
error channel, never repair the binding, and never create a relation.
If a bound workspace no longer exists, its original resolved path remains
protected. Other targets are classified by workspace discovery without
selecting a task: Git/dataset targets pause, proven non-workspace targets do
not. Resolving the original locator uses existing ancestors and preserves
path-component boundaries; moving or recreating a repository never rebinds
the session. Restoring the original resource resumes the usual checks.
<!-- check: tests/acceptance/pretool-fault.sh :: pf19_gone_notes_untouched -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf19_gone_old_locator_pauses -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf19_no_rebind_or_checkpoint_write -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf05_remote_bad_binding_pauses -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf14_remote_unresolvable_pauses -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf04_unknown_does_not_borrow_default_boundary -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf17_lock_busy_deny_kept -->
<!-- check: tests/acceptance/pretool-fault.sh :: pf17_lock_busy_ask_kept -->
A real quote is provenance, not permission: the words that revoke come from a
later instruction than the one that set the relation, and are not its own
words; otherwise the revoke is refused (`structure_revoke_quote_not_later`)
and the relation holds.
<!-- check: tests/acceptance/task-structure.sh :: own_words_do_not_lift_boundary -->
The words that set a relation stay its source after their session has ended
and been folded out of the active candidates. A revoke that must
place such a source reads it cold, from this workspace's session records,
by the relation's recorded digest, without reopening the session or changing
the active index: it must be exactly one record attributed to this task whose
stored text matches that digest and is the user's own complete instruction,
and the revoking words must be recorded strictly later (whole seconds; the
same second cannot be ordered and is refused as not later). A record that is
missing, altered, repeated, another task's, a notification or material is
refused (`structure_source_unlocatable`; an unreadable session record,
`structure_source_unreadable`) and the relation holds: a source is never
found by its text alone.

One exception orders a source without asking it to authorize. A
relation registered as the user's can have a source that the
[prompt source rule](prompt-source-v1.md) now classifies as `unknown`: the
message contains a known host or paste wrapper, so citing it today would
record only a proposal. When the revoking instruction
is the user's own whole message naming the relation (`lift rX.Y`, `解除 rX.Y`)
and that message itself authorizes, the one record found may be a complete
record of unknown origin: it is ordered by recorded time exactly as above,
and the authority is the lift, as it is for a source still among the active
records. Nothing else is opened: other words, a lift inside prose, quoted,
conditional, on several lines or naming another id, a lift that carries
material or is cut, a source that is a notification or another session's
message, a cut record, a record whose digest does not match, no record,
several records (a damaged duplicate does not leave one good source),
another task's record, and a relation that was confirmed (its authority is
the confirmation) are refused, and a refusal publishes nothing.
When the exception lifts a relation whose source had no recorded place, the
place found (session and line) is kept with the relation's own source; its
quote, digest and kind stay, and the revocation's source is the lift. The
old capsule is not rewritten. The words of the lifted relation sent anew are
a new event, judged by today's rules (carrying material, they are a
proposal). This does not authenticate who wrote a record, and it does not
cover relations whose sources are notifications or other sessions' messages.
A forked task inherits the relation and its source as recorded, but the words
that set it were recorded for the parent: in the child they are not a source,
so the lift is refused there and neither task is changed; the parent lifts its
own relation and the child keeps its copy. A lift that fails after the place
was found (the read runs out of its allowance, or the publication fails)
leaves the selection, the selected capsule and the relation's source as they
were.
<!-- check: tests/acceptance/structure-source-fallback.sh :: old_shape_capsule_is_the_one_read -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: explicit_lift_of_a_requirement_from_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: explicit_lift_of_a_boundary_from_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: unknown_source_lift_recovers_after_refusals -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_place_found_is_kept_with_the_relations_own_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_revocations_source_is_the_lift -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_folded_words_are_not_registered_again_without_a_new_event -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_same_words_sent_anew_are_a_new_event_and_only_a_proposal -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: another_tasks_record_of_the_same_words_is_not_a_duplicate -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_other_task_is_not_changed -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_refused_relation_gained_no_place -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_same_lift_succeeds_once_the_record_is_readable -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_old_shape_capsule_is_not_rewritten -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: an_ordinary_save_keeps_the_place_and_the_revocation -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_parent_lifts_its_own_relation_and_the_child_is_not_moved -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_parents_words_are_not_a_source_in_the_child -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_forked_task_inherits_the_relation_and_its_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: the_published_capsule_is_read_back -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_boundary_from_an_unknown_source_is_not_relaxed_by_other_words -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_lift_carrying_pasted_material_lifts_nothing -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_notification_source_is_not_ordered -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: another_sessions_message_is_not_ordered -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_cut_unknown_source_is_not_ordered -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: an_unknown_source_whose_digest_does_not_match_is_not_ordered -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_repeated_unknown_source_is_ambiguous -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_damaged_duplicate_does_not_leave_one_good_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_confirmed_relation_is_not_covered -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_source_recorded_only_in_another_task_is_not_borrowed -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: an_unreadable_record_refuses_the_lift_and_places_nothing -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_cut_lift_message_lifts_nothing -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: other_words_do_not_lift_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: same_second -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_lift_inside_prose_does_not_lift_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_quoted_lift_does_not_lift_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_conditional_lift_does_not_lift_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_lift_of_another_id_does_not_lift_an_unknown_source -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: a_lift_with_a_second_line_does_not_lift_an_unknown_source -->

A lookup that exhausts its shared budget is refused as
incomplete (`structure_source_incomplete:byte_limit` or
`structure_source_incomplete:entry_limit`) and the relation holds; an
incomplete lookup is never reported as an unlocatable, unreadable or absent
source, on the revoke and re-add paths as well: the record may be intact and
merely not reached. The instruction itself stays in the history.
This cold authorization read is strict over each inspected session: malformed
JSON, duplicate keys, non-object records and an unterminated final record are
unreadable, never skipped to manufacture a unique source. History navigation
keeps its separate permissive policy. Cold ordering accepts only valid civil
dates in the canonical `YYYY-MM-DDTHH:MM:SSZ` format written by sessions;
missing/non-string times, invalid dates, offsets, fractions and leap seconds
cannot prove a later instruction and are refused as not later. Refusals publish
no capsule or selection change. Valid-looking forged dates are not authenticated
by this check; it is not the cross-session confirmation protocol.
<!-- check: tests/acceptance/structure-source-fallback.sh :: cold_bad_json_cannot_hide_duplicate -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: cold_duplicate_key_is_refused -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: cold_non_object_is_refused -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: cold_partial_tail_is_refused -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: cold_unterminated_object_is_refused -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: cold_valid_original_recovers_after_refusal -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: new_session_revokes_folded_relation -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: folded_session_not_reopened -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: material_source_is_not_placed -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: repeated_source_is_ambiguous -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: missing_original_is_not_borrowed_from_another_task -->
<!-- check: tests/acceptance/structure-source-fallback.sh :: altered_original_is_refused -->

### Confirming a proposal

A proposal is put in force only by the user's whole message, never by an
excerpt the agent cites, and only after it was provided to that session.
Its identity is `sha256:<64hex>` over `cord-confirm/v1` and the canonical
JSON of fixed fields: the canonical task (work id, generation), the
relation's id, kind, text, scope, target, its source (class, quote, prompt
digest), each dependency edge's id and resource, the normalized paths and
`effect/v1`. Bookkeeping (stale reasons, reviews, revoke proposals) is not
part of it; a revised dependency or changed text is a new identity and the
old command no longer confirms. `effect/v1` is `deny_edit_paths` (a boundary
on paths: the supported edit tools are refused under them, unconditionally;
not delete, move, Bash or apply_patch) or `in_force_no_hard_block`
(a requirement or a boundary without paths). Suggestions and supersedes
cannot be confirmed (`structure_confirm_kind_unsupported`). A hard block is
confirmable only when the proposal's own text is exactly one unconditional
prohibition clause of boundary-map/v1 naming exactly its paths; otherwise it
stays proposed (`structure_confirm_effect_unsupported:<reason>`, e.g.
`conditional`) and the display says to register an explicit new proposal.
The exact command is shown beside the proposal on the first screen and in
the PreToolUse ask, from the same snapshot.
<!-- check: tests/acceptance/boundary-confirm.sh :: ask_shows_exact_confirm_command -->
<!-- check: tests/acceptance/boundary-confirm.sh :: first_screen_shows_same_command -->
<!-- check: tests/acceptance/boundary-confirm.sh :: conditional_proposal_has_no_command -->
<!-- check: tests/acceptance/boundary-confirm.sh :: suggestion_confirm_unsupported -->
<!-- check: tests/acceptance/boundary-confirm.sh :: changed_identity_refuses_old_command -->
`{"op":"confirm","target":"r3.1","quote":"<the message>"}`: the user's
complete, authorizing message is exactly `[please |请]confirm|确认 <task>
<identity>[.|。]`; the task is the canonical task; the identity is the one
computed now; the target is proposed. The message must be later, in its own
session's log, than a record proving the proposal was provided to that
session: a `proposal_provided` display of it, or a save or start the
PostToolUse hook verified as successful (`save_accepted` / `start_accepted`
with the observed capsule digest) whose verified capsule holds this very
identity. Anchors are derived from the session's records, never written by
a save; a failed receipt, an unknown result, a capsule that exists only on
disk, or another session's anchor proves nothing (`structure_confirm_not_provided`).
A save/start capsule must belong to the selected task's validated primary chain,
including its workspace and default generation; an identical structure or storage
selection in another task is not an observation of this task's proposal. Receipt
attribution must agree too; relabelling a foreign capsule cannot grant authority.
<!-- check: tests/acceptance/boundary-confirm.sh :: foreign_capsule_is_no_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: foreign_capsule_cannot_be_relabelled -->
<!-- check: tests/acceptance/boundary-confirm.sh :: own_capsule_anchor_control -->
<!-- check: tests/acceptance/boundary-confirm.sh :: old_generation_is_no_anchor -->
On success the relation is accepted with `interpretation: user_confirmed`
and `confirmed: {revision, method: exact, source, identity, effect}`, where
`source` is the scoped locator `{work_id, generation, session, line,
text_sha256, rule}` of the confirming message. Refusals:
`structure_confirm_not_standalone`, `_task_mismatch`, `_digest_mismatch`,
`_not_proposed` (also for an already accepted target: no side effect),
`structure_source_not_authorizing`. In one change set a confirmed or
approved target is touched by nothing else, and a relation added in the
same set cannot be confirmed in it (`structure_confirm_target_changed_in_batch`);
the identity is verified again on the final object. Confirm and retract at
the same read revision: one wins (compare-and-swap on the
structure revision).
<!-- check: tests/acceptance/boundary-confirm.sh :: exact_confirm_puts_boundary_in_force -->
<!-- check: tests/acceptance/boundary-confirm.sh :: confirmed_source_is_a_scoped_locator -->
<!-- check: tests/acceptance/boundary-confirm.sh :: cross_session_without_own_anchor_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: narrative_confirm_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: other_task_id_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: wrong_digest_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: material_confirm_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: repeated_confirm_refused_without_side_effect -->
<!-- check: tests/acceptance/boundary-confirm.sh :: add_and_confirm_same_batch_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: confirm_then_change_same_batch_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: failed_start_is_no_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: confirm_after_successful_start_passes -->
<!-- check: tests/acceptance/boundary-confirm.sh :: bash_start_receipt_is_an_anchor -->
A host may hand the start receipt to PostToolUse as the receipt object, its
structuredContent, JSON text (Claude Code passes MCP results as text) or a
content list whose text is the receipt. Decode the supported envelope before
checking success, once; changing its encoding must not drop host/inner failure,
interruption, nonzero exit or contradictory capsule facts. An MCP receipt must
be ready with a valid digest and a task id; it is still checked against the
selected task's original primary chain before confirmation. Bash retains its
CLI receipt and task-scope checks; a default-task CLI receipt need not carry
an explicit work_id.
<!-- check: tests/acceptance/boundary-confirm.sh :: text_and_list_receipts_are_read_bogus_text_is_not -->
<!-- check: tests/acceptance/boundary-confirm.sh :: text_receipt_is_an_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_text_independent_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_list_independent_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_text_inner_error_no_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_list_digest_conflict_no_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_text_outer_error_no_anchor -->
Within supported wrappers all receipt candidates are considered: identical
repetitions may merge; conflicting receipts or any failure facts create no
anchor. Nonreceipt JSON metadata cannot mask a later receipt. JSON text may be
a whole object/list (including structuredContent) or compact JSON lines with
plain human notes; later JSON cannot be ignored as a tail. Malformed JSON-looking
lines are unverifiable. Parsing traverses only structuredContent, content and
text blocks, not arbitrary body fields, with limits of 8 envelope levels,
256 visited values and 1 MiB total decoded text; exceeding a limit yields no
anchor. No provisional success is retained when parsing fails.
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_ready_then_failed -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_metadata_before_ready -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_duplicate_ready -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_tail_failure -->
<!-- check: tests/acceptance/boundary-confirm.sh :: receipt_new_success_recovers_without_old_anchor -->
<!-- check: tests/acceptance/boundary-confirm.sh :: confirm_retract_race_has_one_winner -->
A successful save reports each newly registered relation that remains a
proposal in `proposal_notice`. Confirmable proposals name the exact display
marker for the agent to send alone on a line, one proposal per user-facing
message, on hosts with MessageDisplay. Other proposals say that they cannot
be confirmed as written. The notice is retained in compact save receipts.
Saving a proposal leaves the natural approval window closed.
<!-- check: tests/acceptance/boundary-confirm.sh :: save_names_pending_boundary_and_how_to_display_it_alone -->
<!-- check: tests/acceptance/boundary-confirm.sh :: saving_and_recording_the_receipt_does_not_display_the_proposal -->
<!-- check: tests/acceptance/boundary-confirm.sh :: conditional_boundary_receipt_explains_that_it_cannot_be_confirmed -->
<!-- check: tests/acceptance/boundary-confirm.sh :: suggestion_receipt_offers_no_confirmation_marker -->
<!-- check: tests/acceptance/boundary-confirm.sh :: effective_requirement_receipt_has_no_proposal_guidance -->

Natural approval exists only where vcord itself displayed the proposal:
a reply line `Cord proposal: r3.1`, alone on its line, is replaced by the
MessageDisplay hook with the proposal block vcord renders (text, scope,
dependencies, source and words, effect, the confirm command) and recorded
as `proposal_provided` (relation, identity, text digest, message id) before
the text is returned: "provided, display unconfirmed", never "seen". Two
markers in one message make it ambiguous (recorded once, no window); a
redisplay of the same message shows the frozen text and records nothing.
The message scope includes all its display callbacks, not just the current delta.
Provision and ambiguity records freeze the resolved canonical task even when
first display precedes the session's binding; binding later is not a new message.
Once ambiguous, redisplaying one of its proposals does not reopen approval;
a genuinely new single-proposal message can provide a new window.
<!-- check: tests/acceptance/boundary-confirm.sh :: split_message_is_ambiguous -->
<!-- check: tests/acceptance/boundary-confirm.sh :: ambiguous_redisplay_does_not_reopen -->
<!-- check: tests/acceptance/boundary-confirm.sh :: new_single_proposal_message_can_be_approved -->
`{"op":"approve","target":"r3.1","quote":"<the message>"}`: the message is
exactly an approval of the fixed table (同意 "agree", 批准 "approve", approve,
approved, 按建议 "as suggested" plus one action, 同意这条 "agree to this",
approve this; `OK`, `好的` "fine", `可以` "all right", `yes` are not), it is the next user message after that display in the same session,
the displayed identity is the current one, and the target has no paths
(a boundary on paths takes only the exact command,
`structure_approve_paths_requires_confirm`). One approval message confirms
once (`structure_approve_source_consumed`). Refusals:
`structure_approve_not_approval`, `_not_provided`, `_ambiguous`.
<!-- check: tests/acceptance/boundary-confirm.sh :: proposal_block_rendered_and_recorded -->
<!-- check: tests/acceptance/boundary-confirm.sh :: redisplay_reuses_frozen_text_without_new_record -->
<!-- check: tests/acceptance/boundary-confirm.sh :: answer_word_is_not_an_approval -->
<!-- check: tests/acceptance/boundary-confirm.sh :: approval_after_display_puts_requirement_in_force -->
<!-- check: tests/acceptance/boundary-confirm.sh :: two_markers_are_ambiguous -->
<!-- check: tests/acceptance/boundary-confirm.sh :: message_between_display_and_approval_refused -->
<!-- check: tests/acceptance/boundary-confirm.sh :: paths_boundary_requires_exact_confirm -->
<!-- check: tests/acceptance/boundary-confirm.sh :: displayed_command_confirms_paths_boundary -->
The user's own source is placed by the runtime at its event (`session`,
physical `line`) in the relation's `source` and in a revocation's `revoked.source`;
the agent never supplies a position. A confirmation source is consumed once
across the task's complete primary history, not only the current snapshot:
`confirm` and `approve` both read the chain from the selected capsule to the
task's root (`structure_confirm_source_consumed`, `structure_approve_source_consumed`).
A history that cannot be read to the root (a damaged, missing or archived-away
node, a cycle, the node or byte limit) refuses the authorizing change
(`structure_history_unavailable`) and admits nothing: an unknown past is never
an unconsumed one. `memory audit-structure` is the diagnostic exit; the repair
is restoring the original. An ordinary save, a start and the edit guard never
read the history.

History facts (`task-history/v2`). The chain read is the strict path. What it
yields (the consumed confirmation sources, the revoked relations newest first
one per id, and which capsules are on the chain with their revision) is also
kept per capsule as derived facts beside the generation facts (the derived
`task-generation/v1` index described in task-context-v1), so a later
authorizing change reads a bounded number of small files instead of every
original. A fact is derived only from its capsule and its parent's verified
fact, names that parent fact, its jump ancestor and its change body by digest,
and is written only where the capsule's generation fact exists; accumulated
sets are stored as changes with a complete snapshot every 64 changes. Facts
are written at publication when the parent's fact is there, and by a strict
read for the whole chain it verified; a new task's first capsule and a
registered task have none and are read strictly. Facts answer only in full:
a missing or mismatching fact or change body, another selection on the chain,
a running audit or a remembered audit failure sends the request to the strict
read, never to a partial answer. The trust boundary is the one of the
generation facts: for a warm task (its facts are already written) the
originals are not reread by the authorizing
change, so an original damaged or removed afterwards is found by
`memory audit-generation`, which also rederives the history facts of the
nodes it reads and remembers a mismatch; until then the change is admitted
from the facts. Registered tasks do not use these facts.
<!-- check: tests/acceptance/structure-replay.sh :: warm_history_facts_answer_without_reading_originals -->
<!-- check: tests/acceptance/structure-replay.sh :: warm_facts_admit_a_change_over_a_missing_original -->
<!-- check: tests/acceptance/structure-replay.sh :: generation_audit_finds_the_missing_original -->
<!-- check: tests/acceptance/structure-replay.sh :: after_a_failed_audit_the_change_is_refused -->
<!-- check: tests/acceptance/structure-replay.sh :: audit_passes_with_the_original_back -->
<!-- check: tests/acceptance/structure-replay.sh :: after_a_passing_audit_the_same_change_is_admitted -->
<!-- check: tests/acceptance/structure-replay.sh :: inventory_accepts_a_store_with_history_facts -->
<!-- check: tests/acceptance/structure-replay.sh :: user_words_set_relation_with_a_placed_source -->
<!-- check: tests/acceptance/structure-replay.sh :: user_words_revoke_with_a_placed_source -->
<!-- check: tests/acceptance/structure-replay.sh :: stale_approval_cannot_approve_a_later_proposal -->
<!-- check: tests/acceptance/structure-replay.sh :: history_read_is_counted -->
<!-- check: tests/acceptance/structure-replay.sh :: ordinary_save_reads_no_history -->
<!-- check: tests/acceptance/structure-replay.sh :: damaged_history_refuses_an_authorizing_change -->
<!-- check: tests/acceptance/structure-replay.sh :: ordinary_save_does_not_read_the_history -->
<!-- check: tests/acceptance/structure-replay.sh :: audit_exit_names_the_damage -->
<!-- check: tests/acceptance/structure-replay.sh :: restored_history_admits_the_change -->
The words that set a relation the user later revoked do not set it again,
inside or outside the snapshot's retained window (`structure_quote_revoked`).
The match is finite and compares no meaning: the same source event (session
and physical line) as the revoked relation's authority, whose effect overlaps
the new one: for a boundary, any path under or over a revoked path by
canonical segments (a subset, a split or another spelling of the paths is not
a way around); otherwise the same squashed text or one quote clause containing
the other. Two independent clauses of one message are two authorities:
revoking one leaves the other. An agent's `retract` is not a revocation.
The same refusal applies to a registration that would not be in force but
would ask: a boundary on paths proposed from the user's words. Words the user
lifted do not bring the asking back under the lifted paths, by a subset, a
parent or another spelling either; the same instruction given again later
does, by the rules below. Order inside one change set is not a way around:
such a proposal is checked again against the revocations the set ends with
(only those that passed their own authorization), with the same history,
observations and request budget; any refusal publishes nothing, a lift in the
same set included. A history that cannot be read refuses the registration:
the receipt says nothing was registered and no asking was established.
<!-- check: tests/acceptance/proposal-withdrawal.sh :: lifted_words_do_not_set_the_proposal_again -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_subdirectory_from_the_lifted_words_is_refused -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: another_spelling_from_the_lifted_words_is_refused -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_refused_replay_publishes_nothing_beside_it -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_pruned_revocation_read_from_cold_history_still_refuses -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: the_same_words_said_again_set_the_proposal_again -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_lift_and_a_replay_in_one_set_publish_nothing -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_replay_before_the_lift_in_one_set_is_refused_too -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: interleaved_changes_do_not_let_the_replay_through -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_lift_citing_words_nobody_said_refuses_the_set -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: another_directory_added_before_the_lift_is_not_a_replay -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: another_directory_added_after_the_lift_is_not_a_replay -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: words_that_are_not_a_lift_leave_a_request_and_the_set_is_published -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: the_same_words_in_a_session_that_did_not_see_the_lift_are_refused -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: after_the_session_observed_the_lift_the_same_words_set_it_again -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: an_unreadable_history_refuses_the_registration -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_refused_registration_established_no_asking -->
Another task's or generation's revocation is not on this task's chain. The
same words recorded again are a new instruction, admitted only when the
revocation was observable to them: in the revoking session, strictly after
the revoking words; in another session, after that session observed, through
a verified save or start of this task's capsule, a structure revision at or
past the revocation (`structure_revocation_unobserved` otherwise). A
relation or revocation recorded without a position (written by an earlier version) is
placed cold by its digest, strictly: exactly one authorizing record of this
task, the citing event itself excluded when the words are the same; none or
several cannot be placed (`structure_source_unlocatable`), which proves
neither a replay nor a new instruction and admits nothing. No wall clock
orders events across sessions.
A citing event alone never identifies a missing old original, even when its
words match; the refusal remains `structure_source_unlocatable`, not a proven
replay. One authorization request shares a 512 MiB source-read budget across
its history and cold source/observation lookup. History charges every actual
capsule read, including fork/adopt/join provenance and rereads after eviction;
cache hits do not spend bytes again. Cold lookup reserves metadata, journal
validation, coverage hashes and complete log reads before reading, with a
16,384-entry inspection budget (inventory entries and first session loads).
Incomplete lookup refuses; it never publishes a partial uniqueness result.
The strict source view, including negative results, is reused only within this
request; nothing persists as authorization. These limits do not claim to bound
the whole save, or the loading of active-session prompts earlier in it.
`structure.history_bytes` counts original bytes read (including newlines and
provenance-only nodes), not serialized parsed values.
<!-- check: tests/acceptance/structure-replay.sh :: missing_old_source_is_unknown_not_a_proven_replay -->
<!-- check: tests/acceptance/structure-replay.sh :: located_old_source_allows_observed_new_same_words -->
<!-- check: tests/acceptance/structure-replay.sh :: history_bytes_are_original_bytes_including_newlines -->
The history read is bounded by nodes and by
cumulative stored bytes (8,192 nodes and 512 MiB; `HISTORY_MAX`,
`HISTORY_MAX_BYTES`); the nodes and
bytes read are counted (`structure.history_nodes`, `structure.history_bytes`)
when `CORD_PLG_TIMING` is on, and an ordinary save reads none. A request the
history facts answer reads no original for its history and counts
`history.fact_hits` instead; it charges the bytes of the facts it read.
<!-- check: tests/acceptance/structure-replay.sh :: same_event_does_not_set_it_again -->
<!-- check: tests/acceptance/structure-replay.sh :: rewritten_text_from_the_same_event_is_refused -->
<!-- check: tests/acceptance/structure-replay.sh :: same_words_said_again_after_the_revocation_set_it -->
<!-- check: tests/acceptance/structure-replay.sh :: revocation_pruned_from_the_snapshot -->
<!-- check: tests/acceptance/structure-replay.sh :: pruned_revocation_still_refuses_the_same_event -->
<!-- check: tests/acceptance/structure-replay.sh :: new_words_after_a_pruned_revocation_set_it -->
<!-- check: tests/acceptance/structure-replay.sh :: path_subset_from_the_same_words_is_refused -->
<!-- check: tests/acceptance/structure-replay.sh :: path_spelling_from_the_same_words_is_refused -->
<!-- check: tests/acceptance/structure-replay.sh :: unverified_path_from_the_same_words_is_refused -->
<!-- check: tests/acceptance/structure-replay.sh :: revoked_clause_cannot_be_reread_from_the_same_message -->
<!-- check: tests/acceptance/structure-replay.sh :: other_clause_of_the_same_message_keeps_its_authority -->
<!-- check: tests/acceptance/structure-replay.sh :: retract_does_not_block_the_users_later_words -->
<!-- check: tests/acceptance/structure-replay.sh :: same_words_in_a_session_that_did_not_see_the_revocation_are_refused -->
<!-- check: tests/acceptance/structure-replay.sh :: same_words_after_the_session_observed_the_revocation_set_it -->
<!-- check: tests/acceptance/structure-replay.sh :: other_tasks_revocation_does_not_reach_this_task -->
<!-- check: tests/acceptance/structure-replay.sh :: new_approval_after_the_revocation_puts_it_in_force_again -->
An answer (`好的` "fine", `OK`, `同意, 但…` "agree, but…", `不同意`
"disagree", a message beginning with an
answer word whatever follows, or an excerpt made only of answer words) never
registers content as the user's: a requirement or boundary added citing it
stays proposed with `approval: {reason: approval_unbound}`. A numeric limit
is the user's only in the fixed shape (`numeric-limit/v1`): one clause matching a template
over the objects 上限/预算/工期/超时 (limit/budget/duration/timeout), a
number and a unit of the fixed table, the message being that clause alone or
one complete answer then that clause, no question mark or example
environment, and the registered text parsing to the same template, object,
number and unit as the quoted clause; anything else stays proposed and never
falls back to the ordinary path. Either numeric quote or numeric registered text
triggers this check; a whole conditional quote cannot disguise numeric text which
drops its condition. Reply identification preserves token boundaries across
punctuation, including English punctuation without following whitespace.
<!-- check: tests/acceptance/boundary-confirm.sh :: conditional_numeric_text_stays_proposed_1 -->
<!-- check: tests/acceptance/boundary-confirm.sh :: answer_token_boundary_1 -->
A boundary on paths is decided by its own
grammar, not by the answer filter.
<!-- check: tests/acceptance/boundary-confirm.sh :: approval_words_as_quote_stay_proposed -->
<!-- check: tests/acceptance/boundary-confirm.sh :: numeric_limit_after_answer_is_the_users -->
<!-- check: tests/acceptance/boundary-confirm.sh :: numeric_text_must_equal_the_clause -->
<!-- check: tests/acceptance/boundary-confirm.sh :: condition_before_numeric_clause_stays_proposed -->
<!-- check: tests/acceptance/boundary-confirm.sh :: boundary_after_answer_is_decided_by_its_grammar -->
<!-- check: tests/acceptance/boundary-confirm.sh :: ordinary_instruction_still_registers -->
A hard boundary is lifted only by a complete explicit user message, read in full
(never a sentence or excerpt the agent cites). The message contains only `lift`
or `revoke` plus whitespace and the exact id, or `解除` / `撤销` (lift / revoke) plus the exact
id (whitespace optional in Chinese). English is case-insensitive; `please ` or
`请` may precede the directive. Surrounding whitespace and one final `.` or `。`
are allowed. For example: `lift r1.2`, `Please revoke r1.2.`, `请解除 r1.2。`.
There is no other prefix, suffix, internal line break or wrapper: conditions,
questions, reversals, quoted examples, multiple directives, `lift r1.20` and
`lift r1.2.5` do not lift r1.2. Send an explicit lift separately from prose.
Any other real quote is the agent's reading: the relaxation is recorded as
pending, the boundary keeps refusing edits, and delivery/refusal explain this
way out. The existing same-task provenance, later-instruction and structure
revision checks still apply. This is a narrow operation grammar, not a claim
of natural-language authorization understanding. Ordinary requirements still
use later user words directly; a supersede never relaxes a boundary.
<!-- check: tests/acceptance/task-structure.sh :: natural_permission_is_pending_boundary_holds -->
<!-- check: tests/acceptance/task-structure.sh :: pending_relaxation_shown_with_how_to_lift -->
<!-- check: tests/acceptance/task-structure.sh :: negation_excerpt_does_not_lift -->
<!-- check: tests/acceptance/task-structure.sh :: fyi_example_does_not_lift -->
<!-- check: tests/acceptance/task-structure.sh :: other_id_does_not_lift -->
<!-- check: tests/acceptance/task-structure.sh :: conditional_lift_stays_pending -->
<!-- check: tests/acceptance/task-structure.sh :: reversed_lift_stays_pending -->
<!-- check: tests/acceptance/task-structure.sh :: multiline_fyi_stays_pending -->
<!-- check: tests/acceptance/task-structure.sh :: multiline_negation_stays_pending -->
<!-- check: tests/acceptance/task-structure.sh :: chinese_reversal_stays_pending -->
<!-- check: tests/acceptance/task-structure.sh :: code_example_stays_pending -->
<!-- check: tests/acceptance/task-structure.sh :: quoted_example_stays_pending -->
A revocation is shown with the words it cites in the next deliveries and in
the user report; a revoked relation leaves the current snapshot after three
revisions unless a live relation still points at it, and stays in the capsule
history. Capacity is 64 current relations; revoked ones kept in the snapshot
are bounded separately (64, oldest unreferenced leave first), so withdrawing
one and adding one in the same set fits at full capacity.
<!-- check: tests/acceptance/task-structure.sh :: replacement_at_full_capacity_fits -->
Proposals have a count of their own inside that capacity, never more room: a
registration that would stay a proposal is refused with
`structure_proposals_overflow`, the whole set as always, while 16 proposals
are counted. A registration that takes effect from the user's words is not
counted, and neither is a boundary on paths proposed from the user's own
words (it asks before a related edit); both are bounded by the 64 only.
Everything not revoked still fits in the 64, so a structure written under
this count is one an earlier version reads, and a record holding more than 16
proposals stays valid: only a further proposal is refused until fewer remain.
<!-- check: tests/acceptance/task-structure.sh :: seventeenth_proposal_is_refused_whole -->
<!-- check: tests/acceptance/task-structure.sh :: users_words_register_at_the_proposal_limit -->
<!-- check: tests/acceptance/task-structure.sh :: a_proposal_is_replaced_at_the_proposal_limit -->
A save says what is left before a limit is reached, because at a limit the
whole save is refused and its stage note and next step are not written: from
seven eighths of a limit (56 current relations, 14 counted proposals, 28 open
obligations) the receipt carries `capacity`, with `current`, `limit` and
`left` for each count at or past that line and one sentence on what happens
at the limit and the ways out. Under every line the receipt never carries it.
<!-- check: tests/acceptance/task-structure.sh :: no_capacity_notice_under_the_warning_line -->
<!-- check: tests/acceptance/task-structure.sh :: capacity_notice_from_seven_eighths -->
<!-- check: tests/acceptance/task-structure.sh :: capacity_notice_names_the_way_out -->
<!-- check: tests/acceptance/task-structure.sh :: capacity_notice_at_both_limits -->
<!-- check: tests/acceptance/task-structure.sh :: proposal_count_is_noticed -->
<!-- check: tests/acceptance/task-structure.sh :: open_obligations_are_noticed_from_seven_eighths -->
`memory history --relation <id>` (MCP `history.relation`) answers for this
task only: the relation's state now and each change it went through (set,
pending relaxation, revoked) with the words and capsule that carried it, read
from the task's capsule chain; then what it points at, to a bounded depth. A
relation the task never had is `not_found_in_task`; a cycle, the depth limit
and an incomplete chain are said, never read as complete.
<!-- check: tests/acceptance/task-structure.sh :: relation_history_shows_its_changes -->
<!-- check: tests/acceptance/task-structure.sh :: relation_history_follows_targets_and_says_not_found -->
A backing or a reading may name a relation by a typed reference
(`relation: "r1.2"`) instead of its text; it binds to that relation in the
structure this save published, recording `{work_id, id, revision}`, so two
tasks' r1.2 never bind to each other. A relation that is not there stays an
unbound claim with the reason. The report lists the structure's requirements
and boundaries in force beside the agent's constraints, each with its backing.
<!-- check: tests/acceptance/task-structure.sh :: typed_relation_reference_binds -->
<!-- check: tests/acceptance/task-structure.sh :: report_lists_structure_requirements_with_backing -->
The `relation` field takes the relation's id or the stable reference of its
text (`sha256:` and 12 to 64 hex digits), and looks among relations only;
anything longer is refused as a malformed field. A claim's `text`
names a constraint or an open obligation first: one match
binds it, several are ambiguous, and neither is looked at again. Only a text
that found nothing there is looked for among the relations of the structure
the save published, by its complete text or by its reference, and binds as a
typed reference when exactly one relation has it; several are ambiguous. Text
is never read as a relation id and a preview of a text is not completed: such
a claim stays unbound, and where the text has the shape of an id the reply
says to use `relation`. This lookup adds no refusal after publication. The
count that refuses more than ten unbound text claims is taken before
publication, on the claims that named no constraint and no open obligation,
whatever the structure holds. A proposal may be named; naming it neither puts
it in force nor counts it as covered.
<!-- check: tests/acceptance/task-structure.sh :: relation_is_named_by_its_complete_text -->
<!-- check: tests/acceptance/task-structure.sh :: relation_is_named_by_its_reference_as_text -->
<!-- check: tests/acceptance/task-structure.sh :: relation_is_named_by_its_full_reference_as_text -->
<!-- check: tests/acceptance/task-structure.sh :: relation_is_named_by_its_reference_in_the_relation_field -->
<!-- check: tests/acceptance/task-structure.sh :: relation_is_named_by_its_full_reference_in_the_relation_field -->
<!-- check: tests/acceptance/task-structure.sh :: a_claim_named_by_text_reaches_that_relation -->
<!-- check: tests/acceptance/task-structure.sh :: a_relation_id_written_as_text_is_not_parsed_and_the_reply_says_how_to_name_it -->
<!-- check: tests/acceptance/task-structure.sh :: a_preview_of_the_text_names_nothing -->
<!-- check: tests/acceptance/task-structure.sh :: a_malformed_reference_is_not_tried_as_text -->
<!-- check: tests/acceptance/task-structure.sh :: a_relation_field_longer_than_a_reference_is_refused_as_before -->
<!-- check: tests/acceptance/task-structure.sh :: two_relations_with_the_same_text_are_ambiguous_by_text_and_by_reference -->
<!-- check: tests/acceptance/task-structure.sh :: a_reading_names_a_relation_the_same_way -->
<!-- check: tests/acceptance/task-structure.sh :: eleven_text_claims_refuse_before_publication_whatever_the_structure_holds -->
<!-- check: tests/acceptance/task-structure.sh :: a_relation_revoked_in_the_same_save_is_not_named -->
<!-- check: tests/acceptance/task-structure.sh :: a_relation_registered_in_the_same_save_is_named_by_its_text -->
<!-- check: tests/acceptance/task-structure.sh :: text_shared_with_a_constraint_still_names_the_constraint -->
A claim bound by a typed reference is indexed by the relation's id in the
report, never by its text: two relations with the same words do not share a
backing or a reading. Within each backing or reading list, declarations retain
their request order across text, digest and id addressing; the last declaration
for the same relation remains the one reported. Full and compact MCP completion
reports both retain the relation id, even when text previews are identical.
<!-- check: tests/acceptance/task-structure.sh :: mixed_address_order_ -->
<!-- check: tests/acceptance/task-structure.sh :: completion_keeps_distinct_relation_ids_ -->
<!-- check: tests/acceptance/task-structure.sh :: same_text_relations_do_not_share_backing -->
<!-- check: tests/acceptance/task-structure.sh :: unknown_relation_stays_unbound -->
Experience: a save keeps the task's latest recorded checks (native vcord verify
executions attributed to this task, latest per command, at most 8) with the
code each ran on (head and uncommitted-state fingerprint) as a derived
snapshot; the events stay the source. Delivered with the structure and on the
first screen, each is judged against the code basis now: the same head and
uncommitted state, the code basis is unchanged (other conditions such as
services, data or time are not checked); other code, stale; no recorded or
observed code, unknown. A native check
without an explicit task stays unassigned (verification-events-v1), so the
default task has no experience until a process binds it to a task.
<!-- check: tests/acceptance/task-structure.sh :: experience_recorded_with_its_code -->
<!-- check: tests/acceptance/task-structure.sh :: experience_applies_on_same_code -->
<!-- check: tests/acceptance/task-structure.sh :: experience_stale_after_edit -->
<!-- check: tests/acceptance/task-structure.sh :: first_screen_shows_recent_checks -->
A save whose publication fails and whose rollback also fails is reconciled
from the task's pointer: published (the save is reported, `reconciled`), not
applied (`publication_not_applied`, safe to retry), or another save won
(`checkpoint_conflict`). It is never re-applied blindly. A publication
confirmed this way gets the same ledger record as a normal one, once.
The user words a change may cite are this task's own instructions.
<!-- check: tests/acceptance/task-structure.sh :: revocation_shown_with_its_words -->
<!-- check: tests/acceptance/task-structure.sh :: report_shows_structure_and_revocation -->
<!-- check: tests/acceptance/task-structure.sh :: other_task_words_not_found -->

Delivery: with the user's new instruction (UserPromptSubmit), before the model
decides, vcord delivers the structure in force, proposals and suggestions apart,
and asks for a change set only if the instruction changes it; while the task
has no structure it asks once per session to register what the instruction
states. Every delivery is recorded (`structure_delivered`, with its revision).
<!-- check: tests/acceptance/task-structure.sh :: first_instruction_asks_to_register -->
<!-- check: tests/acceptance/task-structure.sh :: empty_structure_asked_once_per_session -->
<!-- check: tests/acceptance/task-structure.sh :: instruction_gets_structure_in_force -->
A revision is delivered once per context: the same revision is not sent again
with later instructions of the session; a compaction (PreCompact) clears the
mark, so the next instruction gets it again. The first screen carries the same
view, never dropped for budget; where the agent's own Constraints differ, the
structure is authoritative. The agent may withdraw its own pending relaxation;
the boundary is untouched. A pending withdrawal of a path proposal set by the
user's words is listed apart from pending relaxations: the proposal is not
withdrawn, and the line says that nothing changed (it asks first wherever it
did) or that it does not apply now. The proposal itself is listed once, in a
group of its own and not under the unconfirmed proposals that are no
authority: the group says it is not a hard boundary, that the agent cannot
withdraw it, and that an edit under it asks first only in Claude Code with
Edit, Write, MultiEdit or NotebookEdit when it applies; other hosts and tools
do not ask, and the view does not say they do. A proposal of the agent's own,
one from material and one without a source stay under the unconfirmed
proposals. The group is part of the structure view and is kept on a crowded
first screen.
<!-- check: tests/acceptance/proposal-withdrawal.sh :: users_path_proposal_is_listed_under_the_users_words -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: the_group_says_what_it_is_and_that_the_agent_cannot_withdraw_it -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: the_group_promises_an_ask_only_in_claude_code_edit_tools -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: each_named_tool_asks_in_claude_code -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: another_host_an_unknown_host_and_another_tool_do_not_ask -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: a_pending_withdrawal_keeps_the_proposal_one_relation_in_its_group -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: agents_path_proposal_stays_under_proposed -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: crowded_first_screen_keeps_the_users_group_inside_the_budget -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: the_next_instruction_carries_the_pending_withdrawal -->
<!-- check: tests/acceptance/proposal-withdrawal.sh :: first_screen_lists_the_pending_withdrawal -->
<!-- check: tests/acceptance/task-structure.sh :: same_revision_not_redelivered -->
<!-- check: tests/acceptance/task-structure.sh :: redelivered_after_compaction -->
A delivery is repeated when the delivered state changes: the structure
revision, or what the recorded checks say against the code now (a check that
turns stale after an edit is delivered although the revision did not move).
The delivered text never cuts a line: when the budget is short, requirements,
proposals, suggestions and revocations are left out lowest priority first and
the text says how many and where the full structure is; every boundary in
force and every pending relaxation is always listed.
<!-- check: tests/acceptance/task-structure.sh :: unchanged_state_not_redelivered -->
<!-- check: tests/acceptance/task-structure.sh :: experience_stale_after_edit_delivered_without_revision_change -->
<!-- check: tests/acceptance/task-structure.sh :: long_structure_keeps_every_boundary_and_says_incomplete -->
Unknowns (rule `w7c-unknown-group/v1`): the resource-dependency reasons (a declared
resource changed, missing or unreadable) and relations whose dependencies are
not declared while the basis moved are grouped by what they are: task id and
generation, cause, resource, its registered basis, its state now (content
identity or the observation failure) and the member relations and edges,
never by wording. A relation whose dependencies are not declared groups under
its registered basis: turning unknown is delivered once and later basis moves
stay quiet; the first screen and details keep saying it is
unknown. On a host whose compaction signal is observed (Claude Code), delivery is
counted per member (a group and one of its relations): a member already
delivered in this context is not sent again. New members follow an
instruction in one notice whose whole UTF-8 text, header and footer included,
stays within a byte budget; each relation gets its decision line built from
the structure (never searched in a view a budget already cut), or a short
line naming it, its cause and resource when that line alone would not fit.
Only members in the text count as delivered; the rest are counted and sent
again with the next instruction, and the current full state is named as the
current state, not as this notice's snapshot. When a group's reason goes
away, the relations no other group holds are said to have recovered; one
not said for lack of room is said with the next instruction; that is not a
completed or verified requirement. A structure revision or a recorded check still sends the
whole view, and only the members it shows count as delivered; a
project change sends the project section (it has its own cursor) and
leaves the unknown groups as they are. The delivery record carries the groups,
the recovered relations and why (`review`, `dependencies_undeclared`); the
delivered cursor moves only after that record is written, so a failed record
keeps the context eligible to receive it again. A compaction forgets all
delivered groups. On any other host an unknown change re-sends the whole
view. Grouping never hides an unknown from the first screen
or details.
<!-- check: tests/acceptance/resource-deps.sh :: delivery_record_keeps_why_it_warned -->
<!-- check: tests/acceptance/resource-deps.sh :: resource_changing_again_redelivers -->
<!-- check: tests/acceptance/task-structure.sh :: redelivered_after_compaction -->
<!-- check: tests/acceptance/unknown-groups.sh :: P1_incremental_lists_only_the_changed_relation -->
<!-- check: tests/acceptance/unknown-groups.sh :: P2_unchanged_not_resent -->
<!-- check: tests/acceptance/unknown-groups.sh :: P3_changed_again_redelivers -->
<!-- check: tests/acceptance/unknown-groups.sh :: P5_revision_resends_full_view -->
<!-- check: tests/acceptance/unknown-groups.sh :: P6_compaction_resends_full_view_with_unknowns -->
<!-- check: tests/acceptance/unknown-groups.sh :: P7_first_screen_keeps_all_unknowns -->
<!-- check: tests/acceptance/unknown-groups.sh :: P8_codex_keeps_whole_view_on_unknown_change -->

Boundary check: before an edit tool runs (PreToolUse, edit tools only), an edit
of a path under an accepted boundary is refused with the boundary and the
user's words; the tool does not run and the model plans again. Nothing else is
held, and no context is added for later reading. A revoked boundary no longer
refuses. Each refusal is recorded (`boundary_blocked`). Coverage is the edit tools
only: a file written through a shell command (Bash `sed -i`, redirection) is
not checked before it runs and is not claimed to be.
<!-- check: tests/acceptance/task-structure.sh :: edit_under_boundary_refused_before_running -->
<!-- check: tests/acceptance/task-structure.sh :: edit_elsewhere_untouched -->
<!-- check: tests/acceptance/task-structure.sh :: other_tools_untouched -->
<!-- check: tests/acceptance/task-structure.sh :: boundary_still_holds_after_suggestion -->
<!-- check: tests/acceptance/task-structure.sh :: revoked_boundary_does_not_block -->
A boundary path is a file or a directory prefix; `dir/**` is kept as the
directory. Any other pattern is refused (`structure_path_pattern_unsupported`),
never accepted and then left unmatched.
<!-- check: tests/acceptance/task-structure.sh :: directory_pattern_blocks -->
<!-- check: tests/acceptance/task-structure.sh :: unsupported_pattern_refused -->
<!-- check: tests/acceptance/task-structure.sh :: deliveries_and_blocks_recorded -->

### Auditing the relations in force

`memory audit-structure` (CLI, `--work-id` selects the task) and
`memory_start(details:{field:"structure_audit", capsule_sha256})` (MCP) read
the relations whose `accepted` is `accepted` at one capsule and judge each
with today's rules under `structure-audit/v1` (composing `prompt-source/v1`,
`boundary-map/v1`, `numeric-limit/v1` and `cord-confirm/v1`). The audit
writes nothing: no capsule, revision, approval, lift, source log, projection
ledger or derived cache. It selects through the read-only store path, not
through start rendering. Proposed and revoked relations are outside it.
An ordinary start never runs it.
<!-- check: tests/acceptance/structure-audit.sh :: audit_runs_read_only -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_names_rule_and_capsule -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_scope_counts_only_relations_in_force -->
<!-- check: tests/acceptance/structure-audit.sh :: proposed_relations_are_outside_the_audit -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_writes_nothing -->
<!-- check: tests/acceptance/structure-audit.sh :: ordinary_start_does_not_run_the_audit -->

Two source chains are kept apart and neither is rewritten. A relation whose
`interpretation` is `user_confirmed` is judged by its confirmation: the
confirming source must be bound to this task (work id and generation), its
stored identity must equal the proposal identity recomputed now, and the
confirming record must be locatable and the user's own complete text. When
session/physical line/text digest are recorded, all must match that exact
record; another identical answer cannot replace it. Partial locators are
unknown, never a fallback. Only historical confirmations with no locator
fields use the unique-digest search; repeated candidates remain unknown.
Otherwise `confirm_unbound`, `source_unlocatable` or `source_material`. Its
first source may be the agent's words or an approval, which is no risk. Any
other accepted relation is judged by its first source: a non-user source is
`source_material`; a user source is read cold (every session, including
folded ones) by its prompt digest, and the complete original message, not
the quote alone, is re-run through the answer rule, the boundary grammar
(`boundary-map/v1`) and the numeric-limit rule (`numeric-limit/v1`) above:
`quote_is_answer`, `boundary_unmapped` with `mapping_would_fail:<reason>`,
`text_conditional`, `numeric_text_mismatch`. A boundary with a verified
mapping is not re-mapped.
<!-- check: tests/acceptance/structure-audit.sh :: clean_relations_have_no_risk -->
<!-- check: tests/acceptance/structure-audit.sh :: user_confirmed_by_approval_is_not_a_risk -->

A risk is never a revocation and `risk: []` is never proof: it says only
that these rules found nothing. A record that cannot be read, or that has
several candidates, is `unknown` (`source_unreadable`, `source_ambiguous`),
not "no record"; one unknown row or incomplete source scan makes the whole
result `inconclusive` with `complete: false`, so a partial read never shows
clean. `incomplete` names up to eight session ids and stable reasons (and a
physical line when known); `incomplete_omitted` counts additional failures.
It does not expose source text or absolute paths. A record that is
absent is `source_unlocatable`; one unreadable session log makes every row
with a recorded source unknown, since the record may be in it. The advice
is the user's own line (`lift rX.Y`, typed as their message and cited by
the agent's save); the audit does not execute it. The save refuses to lift a
relation whose source it cannot locate (`structure_source_unlocatable`):
restore that source first. Confirming a new proposal does not lift the old
accepted relation.
<!-- check: tests/acceptance/structure-audit.sh :: missing_source_is_source_unlocatable -->
<!-- check: tests/acceptance/structure-audit.sh :: unreadable_source_is_unknown_and_inconclusive -->
<!-- check: tests/acceptance/structure-audit.sh :: advice_is_the_users_line_not_an_action -->
<!-- check: tests/acceptance/structure-audit.sh :: lift_of_an_unlocatable_source_is_refused_as_the_advice_warns -->

The MCP read is the CLI read at the same capsule and source observation:
equal rows and result. It pages whole relations under `max_bytes`, counting
the complete tool result (text plus structuredContent, excluding RPC framing),
with `delivered {from, count, total, next_from}`. Successful non-final pages
always advance. A row that does not fit returns a bounded error with
`needed_bytes`; retry that position and observation at the required budget.
Above the 16384-byte maximum, use the CLI; there is no truncation or empty
success loop. Page concerns cover only its rows; `concerns_total` is the full count.

Each read captures sources once. `observation_sha256` binds task/capsule,
rules, source coverage and audit result. It is required after `from:0` and
checked whenever supplied; changed observations require restarting at 0.
Concurrent source changes make a read inconclusive, not clean. A capsule that
is not current is refused, byte offsets are refused, and the CLI takes no
other arguments. No persistent audit snapshot is created. A host that runs
the server in compact mode (`CORD_PLG_MCP_DETAIL=compact`) receives the
audit page and its budget error unchanged: they are the shape asked for,
never reduced to a first-screen summary.
<!-- check: tests/acceptance/structure-audit.sh :: compact_host_receives_whole_audit_page -->
<!-- check: tests/acceptance/structure-audit.sh :: compact_host_receives_audit_budget_error -->
<!-- check: tests/acceptance/structure-audit.sh :: mcp_audit_equals_cli_at_the_same_capsule -->
<!-- check: tests/acceptance/structure-audit.sh :: mcp_pages_are_whole_rows_at_one_capsule -->
<!-- check: tests/acceptance/structure-audit.sh :: mcp_audit_refuses_a_stale_capsule -->
<!-- check: tests/acceptance/structure-audit.sh :: mcp_audit_rejects_byte_offsets -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_cli_takes_no_arguments -->

<!-- check: tests/acceptance/structure-audit.sh :: scoped_confirmation_survives_repeated_answer -->
<!-- check: tests/acceptance/structure-audit.sh :: scoped_confirmation_never_borrows_another_answer -->
<!-- check: tests/acceptance/structure-audit.sh :: cold_cli_audit_leaves_sources_views_and_ledger_unchanged -->
<!-- check: tests/acceptance/structure-audit.sh :: mcp_audit_has_no_start_or_cache_publication -->
<!-- check: tests/acceptance/structure-audit.sh :: complete_mcp_audit_result_obeys_budget -->
<!-- check: tests/acceptance/structure-audit.sh :: oversized_whole_audit_row_returns_needed_bytes -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_budget_retry_returns_the_whole_row -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_continuation_requires_observation -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_rejects_mixed_source_pages_at_same_capsule -->
<!-- check: tests/acceptance/structure-audit.sh :: audit_refresh_names_the_unreadable_session -->
<!-- check: tests/acceptance/structure-audit.sh :: legacy_valid_capsule_uses_the_real_audit_reader -->
<!-- check: tests/acceptance/structure-audit.sh :: legacy_numeric_mismatch_is_reported_at_real_entry -->
<!-- check: tests/acceptance/structure-audit.sh :: legacy_audit_does_not_rewrite_format_or_sources -->

## Resource dependencies

A relation may hold on named resources: files by relative path, and in a
dataset workspace `dataset` (its version) and `schema` (its schema version). The
agent declares them (`depends_on` on `add`, at most 10); the environment records
each resource's content as a dependency edge (`<relation id>.d<n>`, ids never
reused) and compares it at every read (first screen, delivery with the user's
instruction, report). A changed, missing or unobservable resource marks only the
relations holding on it as needing recheck, naming the resource, the edge and
its current content identity (the full `sha256:…` digest or version string: two
contents can share a short prefix, so no prefix stands for a state); the
requirement stays in force and a boundary still blocks. A dataset-level
dependency (`dataset`) is the dataset as content (manifest and listed files),
never its version name: a version republished under the same name, or a file
re-cleaned without a republish, moves it; `schema` is the schema version string
by design. Each resource is read once per query. Directories, unlisted dataset files and anything else that cannot be
observed are refused at declaration (`structure_dependency_unobservable`), never
accepted and then silently unmatched.
<!-- check: tests/acceptance/resource-deps.sh :: dependencies_registered -->
<!-- check: tests/acceptance/resource-deps.sh :: changed_resource_marks_only_its_relation -->
<!-- check: tests/acceptance/resource-deps.sh :: requirement_stays_in_force_and_boundary_blocks -->
<!-- check: tests/acceptance/resource-deps.sh :: cited_state_is_the_full_content_identity -->
<!-- check: tests/acceptance/resource-deps.sh :: dataset_level_dependency_is_its_content -->
<!-- check: tests/acceptance/resource-deps.sh :: same_version_name_with_other_content_marks_the_dataset -->
<!-- check: tests/acceptance/resource-deps.sh :: recleaned_file_without_republish_marks_the_dataset -->
<!-- check: tests/acceptance/resource-deps.sh :: directory_dependency_refused_not_dropped -->
<!-- check: tests/acceptance/resource-deps.sh :: unlisted_dataset_file_is_not_a_resource -->
<!-- check: tests/acceptance/resource-deps.sh :: a_missing_resource_is_said_to_be_gone -->
<!-- check: tests/acceptance/resource-deps.sh :: dataset_version_bump_marks_the_file_relation_only -->
<!-- check: tests/acceptance/resource-deps.sh :: schema_bump_with_unchanged_files_marks_the_schema_relation_only -->

The mark is derived at read time and never written back: an ordinary save (a
next step, a note) must not clear it. Undeclared dependencies are unknown: a
requirement that declared none is judged against the basis recorded when it was
registered, and while that basis has moved it says so in the instruction
context, on the first screen and in the report; an ordinary save must not clear
that either, and it is never shown as unaffected; turning unknown is a state
change delivered once with the next instruction. A relation registered before bases were recorded is unknown until the next save
recovers its basis from the capsule of this lineage that registered it (the
structure revision it was added at, plus proof that its actual predecessor did
not contain the relation, or that it is an independent root). Ordinary saves
retain that revision and cannot prove registration. Recovery uses a 64-capsule
window on the verified primary-parent chain and does not cross fork, join or
adoption boundaries. Missing, unreadable or out-of-window predecessors leave
the relation unknown; a relation whose registering capsule the
lineage walk does not reach stays unknown — the oldest record a bounded walk
happens to reach proves nothing, and the world now never re-anchors it. `depends_on: []` is the
agent's declaration that there are none and is shown as such on the first
screen and in the report, never as an environment finding. The review state
is part of the delivered state, so a resource that changes again is delivered
again although the structure revision did not move, and the delivery record
keeps why it warned (the relations, edges, resources and contents observed).
The user's report names the changed resource and the undeclared relations, not
only counts.
<!-- check: tests/acceptance/resource-deps.sh :: unrelated_save_keeps_the_mark -->
<!-- check: tests/acceptance/resource-deps.sh :: undeclared_relation_says_unknown_in_the_instruction_context -->
<!-- check: tests/acceptance/resource-deps.sh :: unrelated_save_keeps_the_unknown -->
<!-- check: tests/acceptance/resource-deps.sh :: boundary_and_unchanged_resource_say_nothing_unknown -->
<!-- check: tests/acceptance/resource-deps.sh :: unchanged_basis_shows_no_unknown_in_any_entry -->
<!-- check: tests/acceptance/resource-deps.sh :: undeclared_only_task_first_screen_agrees_before_any_change -->
<!-- check: tests/acceptance/resource-deps.sh :: declared_no_dependencies_is_said_as_a_declaration -->
<!-- check: tests/acceptance/resource-deps.sh :: user_report_says_no_dependencies_is_the_agents_declaration -->
<!-- check: tests/acceptance/resource-deps.sh :: turning_unknown_is_delivered_once -->
<!-- check: tests/acceptance/resource-deps.sh :: unknown_unchanged_stays_quiet -->
<!-- check: tests/acceptance/resource-deps.sh :: unknown_survives_an_unrelated_save_in_the_undeclared_only_task -->
<!-- check: tests/acceptance/resource-deps.sh :: declaring_the_dependency_ends_unknown_and_is_delivered -->
<!-- check: tests/acceptance/resource-deps.sh :: unchanged_review_state_not_redelivered -->
<!-- check: tests/acceptance/resource-deps.sh :: resource_changing_again_redelivers -->
<!-- check: tests/acceptance/resource-deps.sh :: delivery_record_keeps_why_it_warned -->
<!-- check: tests/acceptance/resource-deps.sh :: user_report_names_the_changed_resource -->

The save that registers a requirement without `depends_on` says so in its own
receipt, while the agent still knows what the requirement holds on:
`dependencies_undeclared` carries the ids registered by that save that
declared nothing (`relations`), a change set that declares them
(`declare`: one `depends_on_revise` per relation with an empty `add`, at the
revision that save published) and what undeclared means. The change set is a
form to fill in for each relation, not an answer: an empty `add` is kept only
for a relation the agent checked to hold on no resource, the resources a
relation holds on go into its `add`, and a relation the agent is not sure of
is taken out of the set and stays unknown. The set is saved whole only when
every relation in it was checked to hold on nothing; a missing file is not a
reason for an empty `add`, and the receipt never fills one in to quiet a
notice. It is a hint, never a refusal: the save is published either way. The
relations named are those the dependency decision applies to: a relation
registered with `depends_on: []`, a boundary and a suggestion are not named,
an unconfirmed proposal is, and declaring its dependencies does not confirm
it. A save that registers nothing carries no such field, whatever earlier
relations left undeclared. A change set saved after the structure moved, or
naming a relation revoked since, is refused and changes nothing.
<!-- check: tests/acceptance/resource-deps.sh :: receipt_names_what_was_registered_without_dependencies -->
<!-- check: tests/acceptance/resource-deps.sh :: a_save_that_registers_nothing_carries_no_such_field -->
<!-- check: tests/acceptance/resource-deps.sh :: a_declared_empty_registration_is_not_named -->
<!-- check: tests/acceptance/resource-deps.sh :: the_given_declaration_is_accepted_as_it_is -->

`review` (`{target, expected: {edge id: content identity}}`) is the agent's
declaration that it re-checked the relation against the resource state it was
shown. The environment compares the cited identity with the resource now: a
resource that moved on since, or a short prefix in place of the identity, is
refused (`structure_review_basis_stale`), and a review never clears another
edge, a relation cause or a boundary. A review is not a verification: it records
no check and rebinds none, and the first screen and the report say it as the
agent's declaration, apart from what the environment found. `depends_on_revise`
(`{target, remove?, add?}`) corrects a dependency on the edge: the relation keeps
its id, words, backing and other edges; a removed edge id is never reused.
<!-- check: tests/acceptance/resource-deps.sh :: review_with_other_state_refused -->
<!-- check: tests/acceptance/resource-deps.sh :: short_prefix_does_not_carry_a_review -->
<!-- check: tests/acceptance/resource-deps.sh :: colliding_prefix_state_is_refused -->
<!-- check: tests/acceptance/resource-deps.sh :: review_is_shown_as_the_agents_declaration -->
<!-- check: tests/acceptance/resource-deps.sh :: user_report_separates_declaration_from_finding -->
<!-- check: tests/acceptance/resource-deps.sh :: review_clears_only_the_reviewed_edge -->
<!-- check: tests/acceptance/resource-deps.sh :: review_is_not_a_verification -->
<!-- check: tests/acceptance/resource-deps.sh :: review_after_the_resource_moved_on_is_refused -->
<!-- check: tests/acceptance/resource-deps.sh :: dependency_corrected_requirement_kept -->
<!-- check: tests/acceptance/resource-deps.sh :: new_edge_id_is_not_a_reused_one -->

## Settlement

A requirement in force whose one-time matter is done can be proposed for
settlement by the agent. Proposing takes nothing out of force. A group leaves
force only when the user agrees to it, in the user's own words, after vcord
has shown it for consent (see "Agreeing to a group" below).
<!-- check: tests/acceptance/structure-settle.sh :: a_proposal_marks_its_members_and_nothing_leaves_force -->
<!-- check: tests/acceptance/structure-settle.sh :: a_label_is_not_what_a_group_is_agreed_by -->

`{"op":"settle_propose","reason":"done","members":[{"target","item","basis"?}]}`
proposes one group of 1 to 8 distinct members. A member is a requirement that
is accepted, recorded as applicable (`applicable: true`; a record that does
not say, or says anything else, is not) and has no pending withdrawal; a
boundary, a suggestion, a proposal or a revoked relation is not. `item` (at most 120
characters) says which matter is done and is required for every member; it is
the agent's statement and is never checked. `basis` is optional: `{"kind":
"backing"}` (this requirement's recorded check) or `{"kind":"instruction",
"quote"}` (an authorizing instruction of the user holding the quote; the mark
keeps the record it was found in, its session and line, and an instruction
that cannot be placed is not found). The whole proposal is refused if any member is refused, and a refused change set
leaves no mark (`structure_settle_member_ineligible`, `_member_repeated`,
`_members_invalid`, `_item_missing`, `_basis_invalid`, `_basis_not_found`,
`_reason_unsupported`).
<!-- check: tests/acceptance/structure-settle.sh :: a_boundary_is_not_settled -->
<!-- check: tests/acceptance/structure-settle.sh :: a_proposal_is_not_settled -->
<!-- check: tests/acceptance/structure-settle.sh :: a_member_named_twice_is_refused -->
<!-- check: tests/acceptance/structure-settle.sh :: more_than_eight_members_are_refused -->
<!-- check: tests/acceptance/structure-settle.sh :: a_member_without_its_matter_is_refused -->
<!-- check: tests/acceptance/structure-settle.sh :: a_refused_set_leaves_no_mark -->
<!-- check: tests/acceptance/structure-settle.sh :: an_instruction_basis_is_the_located_record -->
<!-- check: tests/acceptance/structure-settle.sh :: a_requirement_not_recorded_as_applicable_is_not_a_member -->

Each member carries `settle_proposed: {instance, of, reason, item, basis}`.
The instance is `{task, parent, revision, index}`: the task, the digest of
the checkpoint this save continues, the revision the change set produces and
the change's index in it. The runtime writes it; a save that continues no
checkpoint cannot propose (`structure_settle_parent_required`, or
`structure_settle_task_unresolved` where no task exists yet). The instance
does not change with later saves that do not touch the group. A group
withdrawn and proposed again, with the same members and words, is another
instance, also inside one change set.
<!-- check: tests/acceptance/structure-settle.sh :: a_first_save_cannot_propose_a_settlement -->
<!-- check: tests/acceptance/structure-settle.sh :: an_unrelated_save_changes_neither_instance_nor_identity -->
<!-- check: tests/acceptance/structure-settle.sh :: withdrawn_and_proposed_again_is_another_proposal -->
<!-- check: tests/acceptance/structure-settle.sh :: withdrawn_and_proposed_in_one_set_differs_by_its_index -->

A task holds one pending group (`structure_settle_group_pending`).
`{"op":"settle_retract"}` withdraws it whole, whatever state its members or
their basis are in; one member cannot be withdrawn alone. A group is whole
when every member still carries the same instance, the members are as many as
were proposed and each is still eligible. A group that is not whole is never
provided and can only be withdrawn; once withdrawn the next group can be
proposed in the same change set. A relation revoked loses its mark. A mark
born in another task (a fork's parent) is not this task's group: it is not
shown, takes no place, and the child reads none before any save of its own.
<!-- check: tests/acceptance/structure-settle.sh :: one_group_at_a_time -->
<!-- check: tests/acceptance/structure-settle.sh :: one_member_cannot_be_withdrawn_alone -->
<!-- check: tests/acceptance/structure-settle.sh :: the_group_is_withdrawn_whole_and_stays_in_force -->
<!-- check: tests/acceptance/structure-settle.sh :: a_group_that_lost_a_member_is_not_provided -->
<!-- check: tests/acceptance/structure-settle.sh :: a_broken_group_is_withdrawn_and_the_next_proposed_at_once -->
<!-- check: tests/acceptance/structure-settle.sh :: a_group_with_only_some_of_its_marks_is_not_whole -->
<!-- check: tests/acceptance/structure-settle.sh :: a_forked_task_sees_no_pending_group_before_any_save -->

A reply line `Cord settlement: s<revision>.<index>`, alone on its line, is
replaced by the MessageDisplay hook with the block vcord shows for consent:
what agreeing means (the N requirements stop being in force, all together,
and one comes back only by being said again), that vcord has not judged
whether the matters are done, and per member its id and whole text, the matter the agent says is
done marked as not checked, and apart from it the basis that can be looked up
with the state it has now, or that there is none. A recorded check is named
(the check, the run or the path condition); a proposal that names a recorded
check where none can be read is shown as having no basis. The block ends with
the two ways to agree: an approval as the next message, or the exact command
`confirm settlement <task> <identity>` (`确认结清`, the same in Chinese) as a whole message. It is
recorded as `settlement_provided` with `stage: consent` and an
identity under the digest domain `cord-settle/v1` over the instance,
the members' relation identities, their items and each basis: for a recorded
check, which check it is and its state now (another check in the same state
is another identity, and so is the same check in another state); for an
instruction, its digest, session and line. A record with
`stage: preview` under `cord-settle-preview/v1` (written by an earlier
version that only previewed groups) is never reused and is no anchor: nothing
shown or said during a preview counts as agreement; the group is shown whole
again first. The record names the layout its text was written in
(`layout`; a record without one is layout 1, where every line stood directly
under the one before). Layout 2 says the same words with the title, the
effect, the members, the ways to agree and the closing sentence as separate
blocks, so a Markdown host does not draw the closing sentence inside a list
item. A change of layout changes neither the identity nor what is agreed to.
A redisplay of the same message shows the frozen
text and records nothing. A marker that cannot be provided (a label that is
not the pending group, a group that is not whole) provides nothing: it is
recorded as `settlement_not_provided`, with no identity, because it was still
shown. A block over the display budget is not shown
cut: it is recorded as `settlement_incomplete` and nothing is provided.
<!-- check: tests/acceptance/structure-settle.sh :: the_block_shows_each_member_and_what_agreeing_means -->
<!-- check: tests/acceptance/structure-settle.sh :: the_block_shows_both_ways_to_agree -->
<!-- check: tests/acceptance/structure-settle.sh :: the_display_is_recorded_as_shown_for_consent -->
<!-- check: tests/acceptance/structure-settle.sh :: a_redisplay_shows_the_same_text_and_records_nothing -->
<!-- check: tests/acceptance/structure-settle.sh :: a_label_that_is_not_pending_is_not_provided -->
<!-- check: tests/acceptance/structure-settle.sh :: a_refused_marker_shown_again_records_nothing_more -->
<!-- check: tests/acceptance/structure-settle.sh :: a_group_too_large_to_show_is_recorded_incomplete_and_not_provided -->
<!-- check: tests/acceptance/structure-settle.sh :: a_check_that_is_not_on_record_is_not_called_a_basis -->
<!-- check: tests/acceptance/structure-settle.sh :: another_check_in_the_same_state_is_another_identity -->
<!-- check: tests/acceptance/structure-settle.sh :: the_same_check_in_another_state_is_another_identity -->

Task registration verifies each member at the point the group was settled.
The preceding checkpoint supplies the pending proposal. The settled checkpoint
supplies the relation fields after any earlier changes in the same save.
Surviving members keep their settlement records across capacity removals. Registration checks the full block of the qualifying
display in its original language, including each member's own matter and basis.
For members with recorded checks, new consent displays carry
`backing_at_display`, keyed by relation id, with the same normalized values
used to render and hash the group. A missing or inconsistent display witness
refuses registration with `task_registration_observation_missing`.
A display is replayed in the layout its record names; a layout this version
does not know replays nothing. Registration never rewrites a display.
<!-- check: tests/acceptance/structure-settle.sh :: registration_accepts_the_member_as_it_was_settled_in_the_batch -->

One message provides one thing. A settlement marker beside a proposal marker
or another settlement marker, in one callback or across the callbacks of one
message, makes the whole message ambiguous (`settlement_ambiguous`, recorded
once) and neither is provided. What counts is that the marker appeared, not
that it could be provided: a marker that was refused counts the same, before
or after the proposal. Any settlement display record, a refused one included,
closes the natural approval window an earlier proposal display opened, as a
user message or a host notification does; a tool result does not. When the
session's records cannot be read, what the message already showed is unknown:
nothing is provided from it and it opens no window. That display cannot be
recorded either, so it closes none; where the hook still returns display
text, the notice says a proposal shown earlier is still in its own window.
(A session whose event file cannot be opened at all is refused before any
display text: nothing is shown, recorded or closed.)
<!-- check: tests/acceptance/structure-settle.sh :: a_proposal_and_a_settlement_in_one_message_are_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: two_groups_in_one_message_are_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: split_groups_with_one_missing_turn_are_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: split_groups_without_message_ids_are_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_message_shown_in_parts_is_ambiguous_once_both_kinds_arrive -->
<!-- check: tests/acceptance/structure-settle.sh :: a_refused_settlement_marker_then_a_proposal_in_one_message_is_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_proposal_then_a_refused_settlement_marker_in_one_message_is_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_broken_group_then_a_proposal_in_one_message_is_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_refused_settlement_marker_closes_the_window_an_earlier_proposal_opened -->
<!-- check: tests/acceptance/structure-settle.sh :: a_group_shown_closes_the_window_an_earlier_proposal_opened -->
<!-- check: tests/acceptance/structure-settle.sh :: a_notification_closes_the_window -->
<!-- check: tests/acceptance/structure-settle.sh :: a_tool_result_does_not_close_the_window -->

The display and the save decide with one rule whether two displays of a task
may be one message. Two turn ids that are both known and differ are two
messages; a turn id only one of them carries splits nothing. Otherwise two
displays that both carry a `message_id` are one message exactly when the ids
are equal. A display without a `message_id` cannot be told apart from another
display of its stretch, the displays between two instructions or host
notifications: a settlement marker and a proposal there are one ambiguous
message, in whichever order they arrive and when the proposal is shown again.
A record known to be another task's is never this task's message.
<!-- check: tests/acceptance/structure-settle.sh :: a_refused_marker_then_a_proposal_without_message_ids_is_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_proposal_then_a_refused_marker_without_message_ids_is_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_named_marker_and_an_unnamed_proposal_are_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: an_unnamed_marker_and_a_named_proposal_are_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: a_named_proposal_after_a_named_refused_marker_is_approved -->
<!-- check: tests/acceptance/structure-settle.sh :: one_message_id_and_a_turn_id_only_one_callback_carries_is_one_message -->
<!-- check: tests/acceptance/structure-settle.sh :: no_message_id_and_a_turn_id_only_one_callback_carries_is_one_message -->
<!-- check: tests/acceptance/structure-settle.sh :: unnamed_displays_of_two_known_turns_are_two_messages -->
<!-- check: tests/acceptance/structure-settle.sh :: a_notification_ends_the_stretch_for_the_display_too -->
<!-- check: tests/acceptance/structure-settle.sh :: another_tasks_marker_is_not_this_tasks_message -->

A proposal or settlement marker displayed while the binding the session had
is stale or cannot be verified belongs to no task, and the user saw it. When
that display can be recorded it is `display_unbound` (never a provision, with
no identity), nothing is provided for it, and it closes the window this
session had open for the task it was bound to; a window of a task known to be
another is left alone, and a record that cannot name the bound task closes
this session's windows. Once the binding works again the proposal is shown
again before it can be approved. A failed explicit task selection is not this
case and records nothing here.
<!-- check: tests/acceptance/structure-settle.sh :: a_marker_shown_while_the_binding_is_unusable_closes_the_window -->
<!-- check: tests/acceptance/structure-settle.sh :: shown_again_once_the_binding_works_the_proposal_is_approved -->

The structure details (`details: {field: structure}`) carry `settlement` while
a group is pending: its label, instance, members, whether it is whole, what
the agent needs to get it agreed (`show`: the line to display; `identity`:
the group's identity as its bases are now; `agree`: the change to save with
the user's own agreeing message; `withdraw`), and two
things kept apart. `provision` is about the caller's own session: a details
read, by CLI or MCP, has no session the host vouches for, so it is
`{state: no_session, window: closed}`, and a session id the agent supplies is
never taken as one. `recorded_elsewhere` is navigation, derived from the
sessions the task's recorded instructions name and stored nowhere: per session
the latest record of this very proposal (`provided` with its stage,
`incomplete` or `ambiguous`, with the session and line), how many sessions
were read, and `unverifiable` when one could not be. It says where a record
is. An empty list is not "never shown" (a session without a recorded
instruction is not looked in), none of it says the caller was shown anything,
and a host without the display hook shows nothing: where the line `Cord
settlement:` is not replaced, the group cannot be provided.
<!-- check: tests/acceptance/structure-settle.sh :: details_have_no_session_of_their_own -->
<!-- check: tests/acceptance/structure-settle.sh :: details_say_where_a_display_was_recorded_and_not_that_the_caller_saw_it -->
<!-- check: tests/acceptance/structure-settle.sh :: details_tell_the_agent_what_to_show_and_what_to_save -->

### Agreeing to a group

`{"op": "settle", "group": <identity>, "quote": <the user's message>}` puts
the pending group out of force. The whole group or nothing: a group that is
not pending, not whole, proposed in the same change set, or whose identity
now differs from the one named is refused and nothing is published. The
quote is the user's own recorded message and is one of two things.
<!-- check: tests/acceptance/structure-settle.sh :: an_approval_right_after_the_display_settles_the_group -->
<!-- check: tests/acceptance/structure-settle.sh :: another_identity_than_the_groups_settles_nothing -->

- An approval (the same words as for a single proposal) that is the message
  right after the group was shown for consent in that session: the latest
  display before it is this group, unambiguous, with no other display,
  instruction or host notification in between.
- The exact command, as a whole message, naming this task and this identity.
  It needs the group to have been shown for consent, unambiguously, at any
  earlier point of the session; a save or a start is no anchor for a group.

Words that are neither (`structure_settle_not_approval`), or an approval or
command the display does not carry (`structure_settle_not_provided`,
`structure_settle_ambiguous`), settle nothing and the group stays pending.
The user is shown nothing of such a refusal, so the refusal (the MCP text and
`next`, and the CLI's `next`) tells the agent to say it in its reply, and
says each way forward with its condition: on a host that expands the marker,
show the block again alone in a new message and wait for the user's next
message; the exact command holds only if this session already showed this
same group for consent, alone in its message. A host that does not expand
the marker opens no consent in the session, and a block shown in another
session does not count. The refusal does not say to save again: only the
user's new words can agree.

The identity is computed at the save with each basis as the report has it
then, by the function the display used: a basis that changed since the
display gives another identity and the earlier consent does not apply. Words
are used once: a message that confirmed or approved a relation, or settled a
group, settles nothing again, in the snapshot and in the task's history
(`task-history/v2` counts a settled relation's consent as consumed, and only
a settled relation's).
<!-- check: tests/acceptance/structure-settle.sh :: an_approval_right_after_the_display_settles_the_group -->
<!-- check: tests/acceptance/structure-settle.sh :: the_exact_command_settles_a_group_shown_earlier -->
<!-- check: tests/acceptance/structure-settle.sh :: words_that_are_not_an_approval_settle_nothing -->
<!-- check: tests/acceptance/structure-settle.sh :: an_approval_that_does_not_follow_the_display_settles_nothing -->
<!-- check: tests/acceptance/structure-settle.sh :: an_approval_after_another_display_settles_nothing -->
<!-- check: tests/acceptance/structure-settle.sh :: another_identity_than_the_groups_settles_nothing -->
<!-- check: tests/acceptance/structure-settle.sh :: a_command_for_one_group_settles_no_other -->
<!-- check: tests/acceptance/structure-settle.sh :: words_that_settled_a_group_are_not_used_again -->
<!-- check: tests/acceptance/structure-settle.sh :: a_group_shown_for_consent_can_still_be_withdrawn_whole -->

A settled requirement stays in the snapshot and stays `accepted`:
`applicable: false` with `inapplicable_reason: {code: "settled", reason,
group, instance, revision, method, item, basis, source}`. It is told from
"not applicable for now" by the code, never by `applicable` alone. It is not
in force: the first screen, the delivery, the decision view, the report's
counts, the resource review, the dependency reminders and the audit leave it
out, a declaration naming it stays unbound, and it is no target for another
relation. It is not revoked on top of being settled, because revoking would
bar its words from being registered again; the same words register a new
requirement.
<!-- check: tests/acceptance/structure-settle.sh :: a_settled_requirement_is_not_shown_as_in_force -->
<!-- check: tests/acceptance/structure-settle.sh :: a_settled_requirement_is_not_revoked -->
<!-- check: tests/acceptance/structure-settle.sh :: the_same_words_register_a_new_requirement -->

A full set makes room. When an addition finds the 64 current relations
taken, the settled requirement that was settled at the lowest revision (then
the lowest id) leaves the snapshot and the addition is made; the change is
recorded as `settled_left`. Only a requirement settled before that change set
can leave, so a settlement always reaches the task's history first, and never
one that a relation still in the set points at as its target or as a reason
it went stale. With no such requirement the change set is refused as
`structure_overflow` and nothing is published. Nothing in force ever leaves
this way. What left is still in the task's history: `history --relation`
gives its state as `settled`, never `revoked`, with the consent, the matter
and the basis; the words that settled it stay used.
<!-- check: tests/acceptance/structure-settle.sh :: a_full_set_lets_the_oldest_settled_requirement_leave -->
<!-- check: tests/acceptance/structure-settle.sh :: what_left_the_snapshot_is_settled_in_the_history_not_revoked -->
<!-- check: tests/acceptance/structure-settle.sh :: a_full_set_with_nothing_settled_refuses -->

The change set that settles a group moves the structure revision and gives
the structure `format: "settle/v1"`, which then stays with the task and its
later snapshots. A settled requirement is valid only under that format. A
version that does not know settlement validates a structure's top-level keys
and refuses this one whole: it cannot read, save into or verify such a task,
some of its entries name another reason or show nothing, and a check it runs
is recorded outside the task. The format outlives the last settled record
that leaves the snapshot. A task that never settled anything keeps the
earlier shape.
<!-- check: tests/acceptance/structure-settle.sh :: an_approval_right_after_the_display_settles_the_group -->
<!-- check: tests/acceptance/structure-settle.sh :: the_format_stays_after_the_last_settled_record_left -->
<!-- waiver: the refusal by a version without settlement is evidence from the two-generation experiment (binaries of two versions), not a check of this suite -->
<!-- check: tests/acceptance/structure-settle.sh :: details_say_incomplete -->
<!-- check: tests/acceptance/structure-settle.sh :: details_say_ambiguous -->
<!-- check: tests/acceptance/structure-settle.sh :: details_say_unverifiable_when_the_records_cannot_be_read -->
<!-- check: tests/acceptance/structure-settle.sh :: details_say_no_session_when_the_task_has_none -->
