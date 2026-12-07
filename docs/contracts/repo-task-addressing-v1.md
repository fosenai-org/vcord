# Repository task addressing: compatibility contract

Repository registration, source resolution and recovery share this contract.
Compatibility preflight alone does not qualify publication or host behavior.
Programmed interruption tests do not establish physical power-loss recovery,
and isolated MCP processes do not establish installed-host acceptance.
<!-- waiver: release qualification separates native tests, historical executables and installed hosts. -->

## Identity and publication

Explicit Git tasks may be registered within one verified repository family.
Repository identity uses the canonical common directory and verified repository
fingerprint, not a remote URL or a matching commit. Resource attachment remains
the requested worktree and its observed basis. Default selections remain local
until explicitly registered. Registration preserves canonical task identity,
including a default task's generation and historical authorization consumption.

The existing checkpoint store owns publication and recovery. Repository heads
live outside `selections/v1`, under `repo-selections/v1`; pointers retain the
existing three-field envelope. All publication uses the existing selection
lock and compare-and-swap. No adapter owns another writable task head.

## Source retirement fence

A source fence uses the retired `cord-plg-workspace-fresh-selection/v1` shape
inside an ordinary v1 pointer. Its computable selection scope MUST differ from
the source pointer directory. A same-scope retired record is unsafe: older
ordinary full-field saves replace it with independent work.
<!-- check: tests/acceptance/fixtures/repo_task_retirement.py :: same_scope_full_save_replaces_retirement -->

The mismatching scope is deliberate compatibility data, never a task identity.
New native code MUST validate the complete marker, immutable registration
proof, original source identity and head, exact source pointer, and repository
destination. Scope mismatch alone MUST NOT authorize recovery. Ordinary corrupt
pointers and historical fresh-selection records are not registration markers.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _real_publisher_committed -->

<!-- check: tests/acceptance/fixtures/repo_task_retirement.py -->
Legacy full-field save and start selecting a fenced source MUST refuse without
changing the selected source, fence bytes or repository head. This includes
default tasks: silently starting unrelated work is a failure even if it does
not create two heads for the old task.

A fresh start (`start --fresh`) without a task id selects the location
default (the workspace's own default task). It MUST refuse when that default
is fenced. Fencing an explicit task T MUST NOT fence the independent
location default: unqualified fresh retains its prior behavior and leaves T's
marker and repository head unchanged. Combining work-id and fresh is an
argument conflict, not evidence that the retirement fence ran.
<!-- check: tests/acceptance/fixtures/repo_task_retirement.py :: explicit_location_default_fresh_preserved -->

<!-- check: tests/acceptance/fixtures/repo_task_retirement.py -->
Legacy start, explicit start and first save in an unrelated workspace MUST
retain their prior behavior. Repository heads must be invisible to old
selection-directory scans; those scans can skip the recognized retired shape.

Only new native code may explicitly create a new location-default generation
after proving repository registration committed. Pending registration cannot
be replaced by fresh. New work cannot inherit the registered task's approval
identity. Legacy fresh selecting the fenced default is intentionally unavailable.
<!-- waiver: native committed/pending fresh unit tests complement the two-generation publication fixture; physical host installation is a separate acceptance layer. -->

## Recovery and release gate

Persist source preservation, registration proof, migration capsule and marker
objects before replacing the source pointer. Persist the fence before publishing
the repository head. The durable repository head is the commit point. A lost
reply or uncertain fsync is an unknown outcome, not permission to replay.
Retries must prove registration or a legitimate descendant, never reset the
current head to the migration capsule.
<!-- waiver: transaction fault points are covered in repo_task/source.rs; genuine power-loss and complete end-to-end qualification are not claimed. -->

Rotation, identity migration, pointer retirement, fresh, and old prepared
writers belong in the two-version matrix (an older release and the current
one run against the same store). Garbage collection, prune and archive must
preserve the registration/source/reference closure. A navigation scan
skipping retired records does not prove collection is safe.
<!-- waiver: old/new management and collection closure remain mandatory release gates, not validated by the legacy navigation preflight. -->

For registration, an old/new-native run must demonstrate both the same-scope
negative control and the mismatching-scope fence, including strict new-native
recognition, invalid marker refusal and interrupted recovery. Running two
historical binaries only checks the legacy side of this requirement.
<!-- waiver: publisher and historical prepared-writer fixtures are required alongside programmed interruption tests; no physical power-loss claim is made. -->

The preflight fixture `repo_task_retirement.py` constructs isolated storage
shapes and exercises the supplied installed package. It does not implement or
simulate the registration publisher and is not proof of the commit protocol.

## Internal codec seam

`checkpoint_store::repo_task::RegistrationClaim` checks exact field sets,
duplicate keys, content digest and a 16 KiB serialized limit. Its record binds
the repository key, canonical work id and generation, registration mode, source
identity and storage selection/scope, source head, independent root, and source
pointer byte digest. The preserved pointer locator is derived from that digest;
an input cannot supply an arbitrary backup path.

The default mode preserves the generation and its existing canonical-id
derivation; the old explicit mode preserves its work id and null generation.
The fence carries the complete registration reference and a deterministic
foreign selection, while the real task identity remains in the registration.

This is structural validation only. A valid claim is not evidence that the
source pointer is current, that the root is an ancestor, that all session
sources belong to the task, or that the repository still matches. The store
must establish those facts from originals and check the compare-and-swap
before using a claim.
The codec neither writes files nor relaxes existing retired-record handling.
<!-- waiver: structural-codec boundary; source/CAS publication checks are separate from parsing tests. -->

## Original-source inspection

`repo_task::source::SourceInspection` is a read-only preparation step, not a
publication permit. It observes the Git workspace itself, resolves the current
old selection with the existing store reader, checks the requested head, and
retains the exact original pointer bytes. It uses the common strict task-chain
reader outside the selection lock; the primary history must reach its task
root, keep its storage selection and fit the report consumer's 8000 nodes.
Registration also follows all provenance parents, including ancestors beyond
fork/adopt roots and join children, within 8192 distinct objects and a shared
512 MiB actual-read budget. Objects are reserved before reading a new parent;
cache eviction does not refund byte charges. Provenance remains separate from
task membership and cannot authorize another task's instructions. These are
inspection limits, not a relaxation of other consumer budgets that complete
registration must also satisfy. Existing archive fallback and parent
edge validation remain in force. Defaults keep their root-derived generation
and canonical id; explicit tasks keep their original id.
<!-- waiver: source inspection limits and archive/corruption cases are unit-tested in repo_task::source::tests; the public publisher is exercised separately. -->

Only registration's private head-capture mode defers parent reads and omits
missing-source locality diagnostics under the lock. Existing normal snapshot
readers still validate parents and report drift as before. Head capture alone
cannot certify ancestry: the complete inspection fails on a broken parent even
when the selected head itself is valid.

The source recheck holds the existing selection lock, verifies the current Git
basis, source pointer path and bytes, and selected capsule against preparation,
and requires an absent repository destination. A newly created scoped pointer
invalidates preparation from the old global fallback even when both point to
the same capsule. Existing, corrupt or symlinked destinations are not absence.
No inspection creates a lock, selection, registration object or derived cache.

Registration reuses its verified primary membership to check the existing
generation-audit latch, including again under the selection lock. A matching
failed or pending audit refuses registration even when the source bytes are
currently intact; an unrelated failure does not stop every task. No audit
marker is cleared, no generation projection is trusted or created, and no
second ancestry walk runs while holding the selection lock.
<!-- waiver: dependency closure and scoped audit admission are covered by query_read/source unit counterexamples; they remain internal preparation, not management-entry acceptance or a complete source closure. -->

The source lock alone does not certify historical bytes against subsequent
external modification. Source and family preparation below also requires a
final coverage recheck; the publisher must preserve every reference and implement the
durable recovery protocol. The explicit register-task preview/apply calls this preparation; ordinary task
entries cannot infer registration from a failed lookup.
<!-- waiver: source qualification and publisher CAS are covered by repo_task::source::tests; old/new recovery and complete consumer qualification remain release gates. -->

Rotation references are captured only at exact `rotated-<digest-prefix>.json`
locators derived from verified primary members and each member's own storage
scope, including older scopes. The full pointer digest and capsule must match
that member; the short filename is not proof of identity. The existing strict
pointer reader supplies format, permission and archive checks. Its additional
pointer and capsule reads share the inspection's 512 MiB cold-read budget.
Foreign provenance does not become source-task membership or a rotation head.
Unrelated selections and similar filenames are not enumerated or adopted.
<!-- waiver: source inspection has unit coverage for original bytes, full digest mismatch, archive reads, shared byte limits and provenance separation. -->

Preparation retains original pointer bytes and absent exact locators. Under
the selection lock it rechecks those bytes and absences, without decoding
ancestry again: adding, removing or rewriting a reference invalidates the
preparation. This is bounded cold management work (at most one candidate per
primary member), not a new constant-time hot path. It does not prove that a
previously checked capsule stayed unchanged, authorize publishing, or protect
objects from collection by itself. The publisher and collector must consume
and preserve this reference set.
<!-- waiver: rotation references are covered by repo_task::source::tests; publication and historical collection are exercised independently by repo_task_publication.py. Physical power-loss recovery is not claimed. -->


## Source and family qualification before publication

Cold registration reads the source workspace's original session journals with
one remaining byte allowance from the 512 MiB inspection budget and bounded
session enumeration. It does not publish session projections, repair sources,
reselect a default generation or import another workspace's instructions.
Source locators retain their original session and physical line; legacy
unpositioned sources require a unique matching original. Missing, ambiguous,
truncated, digest-inconsistent or non-authorizing user originals refuse.
Material retains its existing source class and does not become authorization.
<!-- waiver: session::registration tests cover scoped and legacy locators, original integrity, source classification, shared budget and concurrent source changes. -->

Registration can preserve the setting words of a single ended relation as
history. The preview names it in `ended_history_without_user_authority`.
Its kind, text, scope, target, paths,
creation revision and setting words must match across its uninterrupted life.
Only its user's revoke may fill a missing location with the verified original.
A fork, join, adoption or revival excludes the relation from this exception.
<!-- check: tests/acceptance/registration-ended-history.sh :: kept_history_is_published_whole -->
<!-- check: tests/acceptance/registration-ended-history.sh :: placed_history_is_published_whole -->
<!-- check: tests/acceptance/registration-ended-history.sh :: kept_words_do_not_serve_another_role_of_the_relation -->
<!-- waiver: a relation carried by a fork, join or adopt save, or rewritten between saves, cannot be built through the CLI; session::registration unit tests cover both. -->

- An unpositioned source matching several original records stays ambiguous,
  even if only one precedes the earliest accepted receipt of its first save.
  The receipt identifies a checkpoint and does not bind a prompt occurrence.
  A source recorded with a complete position follows ordinary qualification.
<!-- check: tests/acceptance/registration-ended-history.sh :: the_first_save_receipt_alone_leaves_repeated_words_ambiguous -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_record_in_another_session_stays_ambiguous -->
<!-- check: tests/acceptance/registration-ended-history.sh :: two_records_before_the_receipt_stay_ambiguous -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_receipt_for_a_later_save_places_nothing -->
<!-- check: tests/acceptance/registration-ended-history.sh :: half_a_place_is_invalid_not_recovered -->
- Such a source is kept as ended history without the user's authority, with
  no decision asked of anyone, only when the relation is ended: never
  confirmed, one uninterrupted life as above, and an adjacent save that
  recorded a `revoke` at its own revision whose source is the user's own
  complete message holding the recorded quote, located where the revoke says
  or, when the revoke records no place, the only such record this task holds
  (half a place, a wrong place or several records refuse); and every record
  of the setting words this task holds, at least two, is the user's own
  complete message holding the quote. Nothing has to replace the relation,
  and words that also set another relation do not end it: that relation is
  judged on its own. Registration reads the whole chain and checks the task's
  family first. Any other refusal is reported as itself, with nothing listed
  as kept. More than eight such relations, or a chain without one head, is
  `task_registration_unplaced_history_unavailable` and keeps none of them.
<!-- check: tests/acceptance/registration-history-decision.sh :: an_ended_relation_with_unplaced_words_is_kept_without_the_users_command -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_cancellation_with_nothing_after_it_is_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_message_that_ends_one_item_and_sets_an_unrelated_one_judges_each_alone -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_revoke_without_a_place_found_once_is_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_revoke_without_a_place_said_twice_keeps_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_revoke_with_half_a_place_keeps_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_revoke_with_a_wrong_place_keeps_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_relation_in_force_is_not_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: an_end_that_is_not_a_revoke_is_not_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_relation_that_only_left_the_head_is_not_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_confirmed_relation_is_not_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: words_of_unknown_origin_are_not_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_record_of_the_words_that_is_not_the_users_keeps_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_revoke_from_material_is_not_the_users -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_revoke_whose_quote_its_words_do_not_hold_keeps_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: another_role_resting_on_the_words_is_not_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: another_refusal_comes_first_and_lists_nothing_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_same_words_in_force_elsewhere_stay_ambiguous -->
<!-- check: tests/acceptance/registration-history-decision.sh :: eight_members_are_kept_together -->
<!-- check: tests/acceptance/registration-history-decision.sh :: nine_members_are_refused_whole -->
- The ready receipt lists such relations in
  `ended_history_without_user_authority` and again under `unplaced_history`
  with one sentence saying why, in the CLI's language, and none of the words
  or their places. The plan binds `unplaced_history`: an identity over this
  task, generation and head and over each member's relation, setting digest,
  first save, revoking save and the records its words could mean, and the
  member ids. Another record of the words, a lost one, one that is not the
  user's, or another head changes the plan or refuses it, also at the same
  head between the preview and the locked publication; other words do not.
  The words that set the members are not placed, are not counted as a
  qualified source and serve no other relation or role.
<!-- check: tests/acceptance/registration-history-decision.sh :: the_receipt_says_why_in_one_sentence -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_receipt_says_why_in_the_users_language -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_receipt_carries_none_of_the_words_or_places -->
<!-- check: tests/acceptance/registration-history-decision.sh :: previewing_moves_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_preview_can_be_repeated -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_proof_binds_what_was_kept -->
<!-- check: tests/acceptance/registration-history-decision.sh :: unrelated_words_do_not_change_the_plan -->
<!-- check: tests/acceptance/registration-history-decision.sh :: another_record_of_the_words_at_the_same_head_voids_the_plan -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_record_lost_at_the_same_head_voids_the_plan -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_record_that_is_not_the_users_at_the_same_head_voids_the_plan -->
<!-- check: tests/acceptance/registration-history-decision.sh :: another_head_is_another_plan -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_kept_history_is_published_whole -->
<!-- check: tests/acceptance/registration-history-decision.sh :: publishing_again_makes_no_second_head -->
- Earlier releases asked the user to approve keeping such history with
  `keep registration history <task> <decision>` (or 保留登记历史, "keep registration history"). That
  decision is retired, and the command is ordinary words: in any
  session, with or without other material, it changes nothing, and neither
  does a plain approval. Records that version left in a session (the
  observed decision on a tool record, provided or withheld displays, display
  parts) stay readable and never open a window. A `Cord registration:` line
  is still a vcord marker: it is never expanded, it is replaced by a notice
  that it has no effect, and a withheld record is kept. Beside a proposal or
  settlement marker, in the same part in either order or in another part of
  the same message, the whole message is ambiguous and opens no approval.
  Whether two parts are one message follows the shared rule in
  [task-structure-v0.md](task-structure-v0.md) (Settlement): turn ids, then
  message ids, then the stretch between instructions or host notifications.
  Showing an ambiguous message again closes the window a later display
  opened; shown again with nothing in between, it is recorded once.
<!-- check: tests/acceptance/registration-history-decision.sh :: the_retired_command_in_either_language_changes_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_plain_approval_changes_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_command_carrying_material_changes_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_command_in_another_session_changes_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: old_consent_records_and_the_command_after_them_change_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: an_old_consent_record_opens_no_approval -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_is_replaced_by_a_notice_and_provides_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_notice_is_in_the_users_language -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_split_between_parts_is_not_a_marker -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_proposal_shown_alone_opens_its_approval -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_before_a_proposal_in_one_message_opens_no_approval -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_after_a_proposal_in_one_message_opens_no_approval -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_in_an_earlier_part_voids_a_later_proposal -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_in_a_later_part_voids_an_earlier_proposal -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_second_proposal_in_a_later_part_makes_the_message_ambiguous -->
<!-- check: tests/acceptance/registration-history-decision.sh :: plain_text_before_and_after_a_proposal_keeps_it -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_proposal_marker_split_between_parts_provides_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_and_a_later_proposal_in_unnamed_parts_open_no_approval -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_proposal_and_a_later_retired_marker_in_unnamed_parts_open_no_approval -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_in_another_named_message_leaves_a_proposal_open -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_retired_marker_beside_a_pending_settlement_provides_nothing -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_mixed_message_shown_again_closes_the_window_a_later_settlement_opened -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_mixed_message_shown_twice_in_a_row_records_its_ambiguity_once -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_report_shown_again_after_a_retired_marker_counts_once -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_report_that_failed_after_a_retired_marker_is_recorded -->
<!-- check: tests/acceptance/registration-history-decision.sh :: a_display_that_lost_its_task_closes_the_window -->
<!-- waiver: reading the history of such a relation after registration does not yet say that it was kept; the proof binds the kept member ids, the history reader does not show them. Deferred from the first version. -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_placed_record_of_unknown_origin_is_not_kept_by_a_lift -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_placed_source_is_not_borrowed_in_the_other_order -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_source_added_after_the_preview_is_not_published -->
- An original recorded as the user's and now of unknown origin is kept as
  history when it is this task's only record of those words, complete and
  holding the quote; the relation was never confirmed; and the adjacent save
  that ended it recorded a `revoke` at its own revision whose source is the
  user's whole message naming the relation, located, authorizing and strictly
  after the original: by line in one session, otherwise by two canonical UTC
  recorded times. This is not user authority: the words are not counted as a
  qualified source, and another relation resting on them, the same words set
  again, a confirmed relation and an end that does not qualify all refuse.
<!-- check: tests/acceptance/registration-ended-history.sh :: unknown_origin_lifted_by_the_user_is_kept_as_history -->
<!-- check: tests/acceptance/registration-ended-history.sh :: the_old_words_grant_nothing_after_publication -->
<!-- check: tests/acceptance/registration-ended-history.sh :: shared_words_are_judged_in_either_order -->
<!-- check: tests/acceptance/registration-ended-history.sh :: the_same_words_set_again_are_not_kept -->
<!-- check: tests/acceptance/registration-ended-history.sh :: an_original_said_again_after_the_lift_is_not_kept -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_confirmed_relation_is_not_kept -->
<!-- check: tests/acceptance/registration-ended-history.sh :: an_end_that_is_not_a_revoke_keeps_nothing -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_lift_inside_prose_keeps_nothing -->
<!-- check: tests/acceptance/registration-ended-history.sh :: a_lift_time_with_an_offset_orders_nothing -->

Confirmed relations retain the original canonical task/generation, proposal
identity, exact effect and consumed prompt location. Repeated snapshots of one
consumption are not new consumption; different proposals cannot share it. The
native observation functions that task structure uses verify accepted start/save
receipts or proposal-provided events. SessionStart alone is not an observation
anchor. Natural approval still requires the next user message and cannot enable
path-denial effects. None of this asks the user to reconfirm missing history.
<!-- waiver: exact and natural approval source/anchor counterexamples are exercised in session::registration unit tests. -->

Legacy explicit fork/join relatives are inspected through the common bounded
history reader. An unclosed or unreturned parent/child relation refuses single
task registration and identifies the relative. Independent tasks remain
eligible. Peer reads share the remaining byte allowance and a bounded node
count; no scan is added to ordinary start/save. Preparation captures selection
coverage; final checking refuses changed pointers and rechecks any workflow
completion predicates relied upon. These checks do not migrate a whole family.
<!-- waiver: source/family unit tests cover preparation and rechecking; the two-version publication fixture separately covers collection compatibility. Installed-host acceptance is a distinct layer. -->

Existing local verification journals are retained by immutable submission
identity. Their task, original workspace, request and execution binding must
agree. Preparation neither launches nor cancels a worker, changes its command
or working directory, nor decides its terminal outcome. Journal changes
invalidate preparation. Durable registration still must preserve these
references for query/cancel and garbage collection; retaining a locator alone
does not discharge that publication gate.
<!-- waiver: worker identity qualification has native unit controls; repo_task_hosts.py exercises live original workers and repo_task_publication.py exercises reference retention. Neither establishes installed-host behavior. -->


## Immutable source-pointer preservation

After the complete source check, an internal preparation write holds the same
selection lock and preserves the exact original pointer at the claim-derived
`registration-sources/v1/<pointer-digest>/pointer.json`. Existing different bytes
or unsafe paths refuse; they are never replaced. The file is reread through a
checked descriptor and synced, then its directories are synced bottom-up.
An interrupted or unconfirmed sync is an error; a retry validates and syncs
again even when the bytes already exist. Ordinary checkpoint publication keeps
its existing process-visibility contract; this explicit durability step belongs
only to repository registration.
<!-- waiver: internal source-pointer preservation has fault-injection unit tests at write/file-sync/directory-sync boundaries; physical power-loss and the complete registration transaction remain release gates. -->

This backup creates no source fence, registration proof, migration capsule or
repository head and does not establish commit. The original selection remains
unchanged even after a preparation fault. Source coverage is checked again
before returning; a surviving immutable backup is not permission to recover or
publish a task. Registration also requires proof/reference persistence,
fence-before-head order, pending and descendant recovery, collection
protection and two-version acceptance.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _new_prune_keeps_recovery_usable -->


## Reopening preserved registration inputs

The immutable proof lives at `registration-proofs/v1/<proof-digest>/proof.json`,
outside legacy selection enumeration. Its content-addressed bytes are retained
exactly, not reconstructed by serializing its parsed value. Under the existing
selection lock, preparation persists the original pointer first and the proof
second, using the same file/directory synchronization and exact-byte retry
rules. Faults at either step do not fence the source or create a repository head.
<!-- waiver: proof encoding and preservation failure points have direct unit counterexamples; they do not establish physical power-loss recovery. -->

A restart reads the proof by its full digest, derives the source backup locator,
and uses the existing strict pointer/object reader (including archive fallback)
to check the original pointer digest, source head, source identity and storage
selection. Missing, redirected, modified or oversized proof/source material is
an error, not permission to recreate or overwrite it. This read is bounded and
read-only. A valid backup alone proves neither the independent root nor complete
source/family eligibility, and proves neither a retirement fence nor commit.
The full publisher/recovery caller must recheck these remaining conditions and
the actual source/repository pointers; it must never treat successful reopening
as a published registration or reset a repository head.
<!-- waiver: internal restart/read-only and corruption counterexamples cover preserved inputs; publication faults and historical executable controls independently test the remaining recovery conditions. -->

A registration that keeps ended history without the user's authority includes
`unplaced_history` in its proof: the full `identity` and the member ids, with
no words and no places. What was kept changes the plan digest. Without such
relations the field is absent and the proof bytes and ready receipt retain
their previous encoding. A proof written by an earlier release with the retired
consent decision carries `history_decision` instead (the decision identity and the consent's
session id, positive event line and full prompt digest); it is still read,
validated and carried through rotation unchanged, and a proof never carries
both. That version's interrupted publication is not recovered here: it is
refused before any write with
`task_registration_recovery_requires_previous_version`, so the version that
wrote it can finish it. Readers predating either field refuse such proofs.
<!-- check: tests/acceptance/registration-history-decision.sh :: a_registration_that_keeps_nothing_keeps_the_previous_encoding -->
<!-- check: tests/acceptance/registration-history-decision.sh :: the_proof_binds_what_was_kept -->
<!-- waiver: a proof of the retired decision version and its interrupted publication cannot be built through the current CLI; the proof codec, rotation and publication-fault unit controls (repo_task::source::tests::decision) exercise both encodings and the refusal before any write. -->

Applying a plan prepares it again; a digest that differs from the requested
one is refused with `task_registration_plan_mismatch`. Before fencing the
source, publication of a plan that keeps history reads the session sources
again under the selection lock; a change to the kept identity or members
voids the plan with `task_registration_source_changed`, unless reading a
source is refused first for its own reason. A retry of a published plan
reuses the committed head while its current proof and that recheck still
pass. Repository identity rotation carries `unplaced_history`, or a retired
proof's `history_decision`, into its successor proof unchanged. Previewing a
plan consumes nothing.
<!-- waiver: locked recheck, publication faults and rotation counterexamples run in isolated repository-task unit fixtures. -->

## Registration transaction and collection references

The local management/automation command is:

```
cord-plg --json memory register-task --workspace A --work-id T --expected-capsule H --dry-run
cord-plg --json memory register-task --workspace A --work-id T --expected-capsule H --apply-plan SHA
```

These operations never infer a task from recency. The preview observes the exact
legacy selector and returns the immutable registration digest, without store
writes. Apply re-qualifies the complete sources and checks that digest. A stale
plan refuses without retiring its now-advanced source. An already-published
proof is accepted for recovery only when its task, source head, workspace and
repository agree with the explicit request. Neither a matching hash nor a
backup by itself is proof of a committed repository selection.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _preview_qualified_without_store_writes -->
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _wrong_plan_refused_without_effect -->

A refusal that arises while the task's sources are read, whatever its reason
(a read that ran out of its allowance included), carries beside its
unchanged `reason` a `diagnosis` object saying where the reading stood:
`stage` (`session_records`, `relation_record`, `relation_source`,
`settlement_basis`, `settlement_consent`, `confirmation`,
`settlement_display` or `final_recheck`), and where they apply the
`checkpoint` digest and `relation` id being read, both the requested task's
own, and for a source its `role` (`set`, `revoked`, `revoke_proposed`,
`settled`, `dependency_reviewed`). Only at the stage `relation_source`, a
source that was located and is refused because it is incomplete or, recorded
as the user's, does not authorize adds how the source rule classifies it now
(`source_now`: class, completeness, the rule's fixed basis tag and version)
and what it was `recorded_as` when that is one of `user`, `material` or
`agent`. A source whose digest several records carry adds how many
(`records_with_this_digest`) and whether the relation recorded a place for
it. Every other refusal, the instruction a settlement rests on included,
gives the stage, checkpoint and relation and no classification. A checkpoint
digest or relation id that is not in the form vcord writes is left out, and
the refusal stands. The object never holds the words, a quote, a record's session or line, a
path, or anything of another task; it names the first check that refused, not
every one that would. It changes no decision: the same request is refused or
qualified exactly as without it, and a client may ignore the field. A refusal
that arises elsewhere carries no `diagnosis`.
<!-- waiver: the stage, relation, role, classification and count of a refusal, and the absence of words and places, are exercised in session::registration unit tests. -->

Preview and publication reserve the migration node and proof bytes against the
existing consumer limits before fencing the source. A source at the old ceiling
cannot be registered into an immediately unreadable task.

The migration capsule adds only its canonical work id, task address and primary
resume edge. Its remaining parsed content, including source execution identity,
fields, sources, workflow and closure, equals the original. The optional strict
`task_address` has exactly `rule`, `repo_key`, `work_id`, `generation`, and
`proof_sha256`. The rule is `repo-task-address/v1`. Parsing does not grant a new
identity: each reader verifies the immutable proof at its exact locator, and
each consumed primary edge checks either the exact conserved migration or the
same proof and task identity. A stripped address, different proof, changed
migration payload or unsupported lineage fails. Proof bytes share the query's
input byte budget; repeated proof reads within that query are reused.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _fields_attachment_and_generation_conserved -->

After the source fence may have become visible, a failed sync/publication is an
unconfirmed outcome. Recovery repeats the original-source checks and observes
the destination under the existing selection lock. A valid later descendant
remains selected; recovery never restores the migration head. The global legacy
pointer is left byte-for-byte unchanged. Programmed faults after object writes,
fence replacement/sync and repository-head replacement/sync test these cases;
they do not represent a measured sudden power failure.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _repeat_preserves_head -->

The existing native inventory interprets the exact `registration-sources/v1`,
`registration-proofs/v1`, and `repo-selections/v1` layouts. Source pointer backups
are content-addressed and keep their referenced capsules held, including a
backup left before proof publication. Proofs bind those original bytes and
source identities. Fences retain their source head; repository heads are graph
roots; rotated pointers remain references even though they are not active
selections. Existing archive resolution still applies. Missing/corrupt proofs,
backups, references, lookalike paths and symlinks refuse reclamation inference.
There is no Python layout implementation or separate collection ledger.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _new_inventory_retains_registration_and_sources -->

The legacy inventory's refusal of these unknown directories is a safe stop,
not legacy cleanup compatibility. The two-version matrix must show that
legacy cleanup cannot mutate registered sources; unrelated task start/save must
remain usable even though whole-store cleanup cannot understand the new layout.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _old_collection_refuses_unknown_layout_without_effect -->

## Registered attachment and original sources

An explicit lookup tries the exact repository head first. An invalid head or
proof refuses; it cannot fall back to a legacy location head. Ordinary saves
compare and replace that one head under the existing selection lock. The saved
execution identity is the actual worktree. A connection restored at A retains
A as its resource attachment after another connection saves at B. Registered
default generations retain their original canonical identity and generation.
Inherited field bases also retain their original resource scope; equal commit
and dirty fingerprints in two worktrees do not make old evidence current there.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: _save_same_task_at_peer -->

A query derives member locations and original storage selections from its
strictly verified primary chain and registration proof. Provenance children and
unvisited same-repository locations are not members. The verified current
attachment contributes only events of the explicit canonical task, even before
its first save. An event's different canonical task id, unassigned attribution
or attribution error cannot be repaired by a matching storage selection.
Original session locations, text and physical lines never change. Report
unassigned diagnostics remain scoped to the requested workspace, not every
historical location. Per-location catalog rows only navigate to originals;
complete-report input budgets remain shared by the whole request.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: peer_source_keeps_physical_session_and_line -->

The authorization locator uses the same member locations, reads original rows,
and shares its chain and source byte budget across prompt lookup and historical
consumption. The old-to-canonical selection transition is allowed only by the
registration edge already verified by the common reader. Other selection
changes still refuse. Source audit follows the same original locations and
preserves unknown/read-failure semantics. Neither a catalog nor a member view
supplies authorization or rewrites an original source.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _historical_approval_cannot_activate_new_proposal -->

An ordinary default read of a proven registration fence names the explicit task
and registration; it never silently starts new work. Explicit fresh may replace
a default source fence only after native proof and repository-head checks,
repeated under the existing publication lock with the exact fence digest. The
new local capsule is independent, empty and carries no structure, project,
workflow or task-address inheritance. Pending registration refuses fresh. A
fenced explicit T does not affect this location's separate default. Neither
case rewrites T's repository head.
<!-- check: tests/acceptance/fixtures/repo_task_publication.py :: _new_fresh_keeps_registered_head -->


## New explicit tasks and registered consumers

New explicit Git tasks publish an immutable independent source plus a
`create_explicit` proof, retirement fence and repository head through the same
publisher. The task's location default is unchanged. A fork uses the same
publisher for its child while retaining the original fork lineage and strict
provenance edge. Creation does not insert a resume node: removing only the new
address from its complete root must reproduce the canonical source digest in
its proof. This check runs on complete parsed objects before lineage walkers
retain bounded headers; edge comparisons cannot substitute for that check.
Join keeps its ordinary resource and closure checks. Repository peers come only
from the exact repository namespace. Closed or unjoined children cannot disappear
from closure checks just because their last save used another worktree.
<!-- waiver: creation, interruption/recovery and fork/join publication are covered by native store and fork/join tests. -->

A binding made while a task was the location default is validated across its
registration edge but MUST explicitly reselect its canonical id with
`memory_start` before ordinary calls resume. It cannot follow a new default.
A connection retains its resource attachment; use another connection to select
the same task at another worktree. Failed selections leave connection state
unchanged. A successfully recorded start receipt may establish a registered
hook binding only after native task, original capsule membership, id and actual
location checks. Generic named events, failed starts and unrelated receipts do
not select a task. This does not add an unsupported host hook capability.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: old_default_connection_requires_explicit_reselection -->
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: bound_connection_keeps_attachment_even_with_same_id -->
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: stop_after_verified_start_saves_selected_task -->

A registered request's namespace uses the immutable source location from its
verified registration proof; its execution payload still names the actual cwd.
Before allocating a verification request, a bounded strict read of the proven
origin's verification journals finds legacy requests (including subdirectory
cwd). Multiple matching identities or a changed command/cwd refuse. The existing
journal and worker claim still own exactly-once execution; no alias or terminal
ledger is added. Query/cancel retain the original handle and workspace. A lost
result does not permit a second execution at another attachment.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: worker_is_running_before_registration -->
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: running_worker_survives_registration_once -->
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: _old_request_cannot_reexecute_at_peer -->

A retrieved report retains its original text, digest and provision scope. The
current registered task must prove the original location/selection and frozen
capsule's primary-chain membership. Task process counts use the shared factual
event predicate: lifecycle metadata alone cannot assign another task's source.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: original_report_retrieved_verbatim_from_peer -->
<!-- check: tests/acceptance/explicit-task-selection.py :: mixed_source_not_default -->

Exact registered selection never enumerates unrelated repositories. Optional
peer discovery enumerates only the task's own repository; this is distinct from
bounded cold registration and explicit whole-store inventory. Diagnostic counts
report exact lookups, repository peer entries and legacy selection enumeration;
they do not establish end-to-end constant latency for source-history consumers.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: exact_lookup_count_independent_of_unrelated_repositories -->

Task experience export uses each proven session's original workspace when
resolving its verification receipts; the current export attachment cannot
replace an execution's original resource identity. Repeated observations still
resolve to one native execution. A pre-registration default observation may
match its canonical native receipt only within the proven original default
location. An independent default at another attachment or another generation
does not acquire that execution.
<!-- check: tests/acceptance/fixtures/repo_task_hosts.py :: experience_resolves_original_receipt_at_source_location -->

Original explicit `work_id` attribution retains precedence over a host
session's `task_id` annotation, as before registration. For default-selection
rows, `task_id` still distinguishes generations. Unassigned or conflicting
events remain excluded; registering a task does not rewrite source rows.
<!-- check: tests/acceptance/task-attribution-feedback.py :: explicit_tasks_and_legacy_prompt_partition -->

Existing outside-workspace recent-task navigation includes repository heads as
well as legacy selections. This explicit discovery shares one bounded item and
byte budget, verifies each head against its immutable proof, and marks unreadable
or truncated results partial. It never writes a selection or enters exact
in-workspace start/save lookup. An absent store remains an empty complete scan.
<!-- check: tests/acceptance/task-selection-display.py :: recent_list_names_the_workspace_and_both_tasks -->
<!-- check: tests/acceptance/task-selection-display.py :: bound_process_outside_starts_its_task -->

## Registered root-fingerprint rotation

`migrate-identity` preserves a registered task's work id, independent root and
nullable default generation. Its `rotate_registered` proof has the 11 fields of
every registration proof plus `target_identity`. Source identity/head/pointer bytes refer to
the exact old repository head; the target identity differs only in repository
fingerprint. Changing a common directory, workspace, execution basis or content
is not a rotation. The new repository key is derived from the target identity.
The parent proof must independently match the source node and conserve work id,
root and generation. Only this verified primary resume edge may compare content
without the address and repository fingerprint. Ordinary resume remains strict.
<!-- check: tests/acceptance/repo-identity.sh :: apply_publishes_both -->
<!-- check: tests/acceptance/repo-identity.sh :: report_walks_the_rotated_chain -->

Rotation uses the existing selection lock and immutable source preservation.
It persists the source retirement fence before publishing the destination head.
After an uncertain rename or sync, retry reopens those exact originals and
compares both pointers. A legitimately advanced destination is never rewound.
Returning to a retired key requires its own verified proof and backup, and the
current source chain must include that previous migration and original head;
a matching task name or a lone ancestor digest does not grant replacement.
<!-- check: tests/acceptance/repo-identity.sh :: old_pointers_retired_not_deleted -->
<!-- waiver: durable rename/sync and advanced-target recovery are covered by native rotation unit controls; physical power-loss and real-host validation remain separate. -->

Historical membership follows verified registration segments, retaining the
original default selector where applicable. Request identity follows immutable
rotation proofs to the original non-rotation registration, not the latest
execution worktree. Inventory retains both proofs, source backups, fences and
capsule ancestry; a retired repository slot cannot be treated as an absent
selection or revived by an old writer.
<!-- waiver: registered rotation's proof, durable cut and ABA unit controls do not establish physical power-loss or real-host validation. -->


### Explicit relocation of registered selections

A user-applied cross-location identity migration retains the work id, root,
generation and history decisions of each registered member. Its proof names
the exact source pointer, destination identity and relocation plan. A moved
linked worktree with the same repository slot reuses the existing selection.
The source session binding continues to identify the original location.

<!-- check: tests/acceptance/repo-identity.sh :: relocation_publishes_default_then_named_at_the_new_location -->
