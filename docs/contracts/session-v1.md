# Session v1 — the session as a managed object

A session is the record of one host session in one workspace. This contract
covers the session object and its events, the facts derived from it, the saves
made at its state boundaries, and the quality metrics computed from it.
Recording a session does not change what the projection prints.

## File-store incremental updates

New file sessions keep source identity/lifecycle and counted events in the
append-only event log. Metadata, validated-byte cursor, active/pending-session
index and fold snapshots are rebuildable projections, never alternate writable
sources. Existing checkpoint capsules retain manual fields and their evidence;
tool events do not replace those sources. Legacy sessions remain readable.
<!-- check: tests/acceptance/file-session-incremental.py -->

The active-session index is rebuilt from metadata. When the sessions root
changed, only what changed is read: a directory with the same name and inode
keeps its classification, and a new or replaced one is classified from its
metadata as a rebuild would (one whose metadata is missing or unreadable is a
candidate). A copied, restored or moved store, where every directory is a new
one under its old name, therefore costs one pass over the metadata; sessions
that are never candidates by kind (MCP connections, verification sources)
stay out afterwards instead of being read on every lookup. A host session
whose source was replaced is validated again and is a candidate until it is
folded.
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_keeps_connection_sessions_out -->
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_reads_no_more_metadata_than_before -->
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_settles_without_connection_sessions -->
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_does_not_read_connection_metadata_again -->

Fold progress (folding publishes a session's facts as a checkpoint; the
progress is the published prefix of a session and the checkpoint that holds
it) is bound to the source file by a stamp and to its bytes by a content
proof. The stamp is a shortcut; the proof is the claim. When the source is
another file (another device or inode: a copied, restored or moved store) the
progress holds if the proof confirms the covered prefix, the metadata is read
with the current stamp, and a writer that holds the session lock stores it, so
later reads need no hash; storing it is best effort and never fails the save.
A published session is therefore not published again by
the next SessionStart after a copy, and its events are not reread on every
lookup. Rebuilding the active-session index once (removing
`sessions/.active-index/candidates.json`) lets every such session leave the
candidates without waiting for a save in its own workspace. The same file with
another stamp was changed in place: that is not a renewed publication, even
when its bytes match again, and the progress is dropped as before. Either
outcome (confirmed under the current stamp, or dropped) is stored by the next
of these that reads the session under its lock: a declared save's capture, a
SessionStart's sweep of the open sessions, the count of a session's pending
facts, and its publication; best effort, as above. The session's own events
store it as they always did. The sweep looks at every candidate under the
prefix before it looks at the workspace, so a SessionStart may store this for
a session of another workspace: that session's `meta.json` and the
active-session index change, its events do not. From then on the source is
not read whole again for that change, and what was dropped is published once
more, not at every SessionStart. Until then, and for a finished and published
session that none of these reads, a reader without the lock (a report, a
history) settles it for itself each time. A prefix
the proof does not confirm, or a session without a proof, is also handled as
before; so is a file system that gives the copy the same inode.
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_stops_rereading_session_sources -->
<!-- check: tests/acceptance/session-index-copied-store.sh :: next_session_start_publishes_nothing_without_a_copy -->
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_does_not_publish_a_published_session_again -->

The per-task fold progress of an explicit task
(`.file-fold-v1-<work id>/coverage.json`) follows the same rule. It is also
bound to the source's validation generation; a new generation of the same file
drops it as before, and a new generation of another file leaves the decision
to the content proof, after which the progress is stored for that generation.
<!-- check: tests/acceptance/session-index-copied-store.sh :: explicit_task_start_publishes_nothing_without_a_copy -->
<!-- check: tests/acceptance/session-index-copied-store.sh :: copied_store_does_not_publish_an_explicit_tasks_session_again -->

Writers share the per-session lock. A writer that finds
the lock held waits a bounded 200 ms for the holder (hosts fire the hooks of
parallel tool calls at once, and a sibling hook's append takes milliseconds);
past that it refuses with `cannot lock session`, never writing as a second
writer. <!-- check: tests/acceptance/write-trigger.sh :: parallel_hooks_all_recorded -->
Writes complete to
the operating system before publishing projections with atomic replacement.
The native ordinary-Git file hook/save path does **not** force file or directory flushes: its
contract covers process interruption/restart, **not** machine power loss or
hardware failure. Python checkpoint management commands keep their own
synchronization policy. Skipping these flushes does not remove locks,
write-error handling, identity validation, nofollow checks or checkpoint
compare-and-swap.

A host retry of an accepted tool call is recorded once: post-tool events that
carry the host's `tool_use_id` get a request id and a digest of the source
request; the same id with the same request is accepted without a new event, the
same id with a different request is refused as a conflict, and events without
an id stay distinct executions. Retries follow at once, so only the last 1 MiB
of the session log is searched; an older duplicate is not looked for.
<!-- check: tests/acceptance/session-turns.sh :: retry_recorded_once -->

Normal admission reuses validation only while the source identity, size and
mtime/ctime stamp match; unexplained changes force complete revalidation.
Explicit `memory audit --session <id>` checks the complete source. This does not
claim to detect silent corruption with unchanged metadata without reading old
bytes. Fold progress is bound to source generation and reducer/rules versions;
invalid caches rebuild without deleting raw history. Active and unpublished
sessions stay discoverable; cold closed history is not scanned on every hook.
Directory stamps captured inside the conservative two-second timestamp-race
window are untrusted: the next lookup audits the directory/members even if the
stamp compares equal. The settled fast path resumes after an audit outside the
window. Frequent directory mutations can therefore keep triggering audits;
O(1) describes the settled index, not arbitrary filesystem churn.

Published coverage is not invalidated merely by lifecycle bytes. Discovery
advances coverage without publishing when the uncovered suffix has no tool
facts. The first inferred `killed` transition of a nonempty session is retained
as a publish-once notification, not repeatedly replayed.
Failed publication does not acknowledge coverage. `killed_noticed` describes
killed sessions; stopped sessions with pending facts use `ended_pending`.
Declared saves capture the pre-save source boundary only when one live session
is unambiguous. A successful checkpoint acknowledges that boundary, not events
that arrive during publication. A subsequent save-tool receipt can cover only
itself when its digest matches this locally published checkpoint and there is
no intervening source tail. A host label or success-shaped digest alone cannot
acknowledge source facts. Ambiguous multiple live sessions remain pending.

A declared save is never refused because another window holds a session.
Before taking a lock it reads each candidate without one and
passes over only what cannot become the save's own: a session of another
workspace, a report scope, an unassigned source, and a session whose log
already holds a fact of another task. An ended session, or one without task
facts yet, can still become it (a reopen, a first event written under its
lock), so it is locked as before, as is one it cannot read. When a session
that may be the save's own stays held past the bounded wait, which session
made the save is unknown: the save still publishes, acknowledges no session,
and its reply carries `session_coverage: {result: inconclusive, reason}`,
kept in the compact MCP reply. Those facts stay pending for a later fold,
which may publish one more checkpoint for them.
Known limitation: for an ended session that fold comes only from a hook start
that selects the session's task, through the event's `work_id`,
`CORD_PLG_WORK_ID`, or the workspace's default task. Hosts open windows
without a `work_id`, so for a task created through MCP and never registered,
reopening a window does not fold them, and neither do `memory_start`,
`start --work-id` or later saves. Nothing reports them as waiting. To fold
them, start the host with `CORD_PLG_WORK_ID=<work_id>` and open a window.
<!-- check: tests/acceptance/save-coverage-lock.sh :: other_task_sessions_held_save_passes -->
<!-- check: tests/acceptance/save-coverage-lock.sh :: own_task_ended_session_held_save_publishes_unconfirmed -->
<!-- check: tests/acceptance/save-coverage-lock.sh :: own_window_facts_still_counted -->
<!-- check: tests/acceptance/save-coverage-lock.sh :: own_session_held_save_publishes -->
<!-- check: tests/acceptance/save-coverage-lock.sh :: compact_reply_says_coverage_unconfirmed -->
<!-- check: tests/acceptance/save-coverage-lock.sh :: held_window_facts_left_pending -->

## Shape

`<prefix>` is the install prefix, which also holds the stored records.

- `<prefix>/sessions/<session_id>/meta.json`: `{schema: cord-plg-session/v1,
  session_id, host, workspace, started, source, events, ended?, end_kind?}`;
  `end_kind ∈ stopped | killed | compacted` (`compacted` reserved: a compact
  keeps the session alive and re-entry is a `start` event on the same object).
- `<prefix>/sessions/<session_id>/events.jsonl`, one JSON object per line,
  `{ts, kind, …}`:
  - `start {source, workspace}` — from the host's SessionStart payload, read on
    stdin by `cord-plg start --hook` (a terminal start with no payload opens
    nothing);
  - `tool {name, files[]?, command?, output_tail?, output_sha256?, interrupted?,
    save?, capsule_sha256?, duration_ms?}` — from PostToolUse; `files` for
    Edit/Write/MultiEdit/NotebookEdit (workspace-relative), `command` +
    the last 512 bytes of stdout/stderr + its digest for Bash; `save: true`
    for `memory_save`/`loop_*` MCP tools and shell `cord-plg memory save |
    checkpoint create | memory close | loop …`;
  - `stop_requested {second}` — from Stop; `ended {end_kind}` when the stop
    passes;
  - `prompt {chars, sha256, text, truncated?}` — from the host's prompt hook
    (Claude Code `UserPromptSubmit`; installed only where the adapter declares
    the event), the user's instruction verbatim up to 16 KB; local only, and
    the experience export carries the text only in environment mode. <!-- check: tests/acceptance/f4-history.sh :: prompts_verbatim_across_sessions -->
  - `compact {trigger}` — from PreCompact (installed alongside PostToolUse
    and Stop on json-hooks hosts; the hook also auto-saves and returns one
    line of context);
  - `ended {end_kind: killed, noticed_by}` — written by the **next**
    `start --hook` in the same workspace for every earlier session there
    that never ended (the sweep), within that start's recovery limit (see
    Recovery is bounded, below); a session the start does not reach is swept
    by a later one. Sessions of
    other workspaces are untouched.
- Session id and event names come from the host; `session_id` is sanitised
  to `[A-Za-z0-9_.-]{1,80}`. A host session that works in more than one
  workspace has one log per workspace: its own id where it started, and
  `<id>.w<first 12 hex of sha256(workspace path)>` for each other workspace
  (deterministic, so later events there find the same log). <!-- check: tests/acceptance/session-s1.sh :: moved_session_recorded_in_its_workspace_log -->

## Rules

1. **Pointers and digests only.** Paths, commands, 512-byte output tails and
   their sha256; never file contents or tool inputs beyond a path/command.
2. **Not memory.** Capsules remain the only memory; the session is the
   production record memory is derived from.
3. **Never fatal, never silent.** A hook, `start --hook` or a save must never
   break on a session record; a hook call that fails still leaves one ledger
   row `{kind: hook_error, sub, stages[], errors, ts}` (stage names only, never
   the messages, which can carry paths), and `memory stats` reports the failed
   calls. <!-- check: tests/acceptance/session-s1.sh :: hook_failure_leaves_ledger_row -->
   When a session operation fails because its writer lock remained busy for the full wait,
   the same row lists its distinct stages under `reasons.session_lock_timeout`. Count
   rows to count affected calls. Older rows have no timeout classification.
   A failed automatic save is also said to the agent, in that post-tool
   reply, once per reason: the work state was not saved, the reason, and the
   next step (the runtime's own, else what `start` says for that reason). The
   same reason is not repeated; a later successful save clears it. A ledger
   row alone is not telling: the agent never reads the ledger.
   <!-- check: tests/acceptance/basis-continuity.sh :: refusal_said -->
   <!-- check: tests/acceptance/basis-continuity.sh :: refusal_said_once -->
4. **Outside a workspace, nothing.** No Git worktree and no dataset manifest
   → no session, no state.
5. **Killed is inferred, never declared.** A session ends `stopped` only through
   a Stop that passed; anything else still open at the next start here is
   `killed`.
6. **Record first, attribute later.** An event is never refused
   because its host session was first seen in another workspace: it is
   recorded in that session's log for the event's workspace (Shape), and
   derivation reads each workspace's own logs. The original log is never
   changed by events elsewhere. <!-- check: tests/acceptance/session-s1.sh :: moved_session_not_refused -->

## Verification

`tests/acceptance/session-s1.sh`: open via `start --hook`, no
object without a payload; tool events (Write files, Bash tail+digest, no
content); save events (MCP and shell); stop → `stop_requested`, second stop →
`ended stopped`; pre-compact → auto-save + `compact` + context, re-entry on
the same object; killed sweep marks only this workspace's unended sessions,
not the stopped one, not the current one, not another workspace's; garbage
stdin exit 0; projection bytes unchanged; a session moved to another
workspace is recorded there and its original log is untouched; a failing hook
leaves a path-free ledger row and `memory stats` counts it. `beta1-install-loading-points.sh`
covers the PreCompact entry install/uninstall.

## Facts derived, knowledge declared

- **Verifier rules are data** — `bin/verifiers/v1.json` (see the verification section below):
  `rules[]{id, report, summary}`, regexes on the 512-byte output tail only.
  Adding a verifier is adding a rule; the core does not change. Installed
  and packed under `bin/verifiers/`.
- **`derive(session)`** (native): from the session's tool events —
  files touched, verifications (rule, command, outcome `pass|fail`, exit_code,
  summary, output digest, ts), the last verification, files changed after it,
  agent saves.
- **`memory save --auto [--session <id>]`** derives: `stage` = `tool saw:
  verified \`<cmd>\` → <outcome> (<summary>); since then N file(s) changed: …`
  (or `no verification run in this session; …`), always ending `the agent has
  not summarised this stretch`; `evidenceRefs` gains one ref per verification
  run (`locator: session:<id>#<hh:mm:ss> <cmd>`, `sha256` = output digest,
  `note: derived: <outcome> — <summary>`), de-duplicated by (locator, sha256);
  `objective / constraints / unresolved / next` are inherited verbatim (or
  `unknown{auto_save_no_agent_summary}` when nothing was ever declared). The
  session is `$CORD_PLG_SESSION_ID` (hooks pass it), `--session`, or the
  latest open session of the workspace.
- **capsule v3.1 `provenance`**: optional top-level `{field: derived |
  declared | inherited}` over the five fields; validated fail-closed on save
  (`fields_json_invalid`) and on read (`capsule_schema`). An agent save writes
  none (declared by default); an auto save writes `stage/evidenceRefs:
  derived`, the rest `inherited` (or `derived` when unknown). Absent key =
  everything declared (older capsules), so **declared capsules render
  byte-identical**.
- **Projection words**: section titles gain ` (tool saw)` for derived and
  ` (inherited)` for inherited fields; nothing for declared.
- **Killed sessions are folded**: `start --hook`, after the sweep, runs one
  auto save per killed session that had tool events, from its record alone
  (`stage` ends `session <id> was killed; facts folded at the next start`);
  a killed session with no tool events folds nothing.
- Verification: `tests/acceptance/session-s2.sh`.

- **Recovery is bounded.** Hosts cancel a start hook at 30 s and
  one fold costs seconds on a large repository, so a start first records the
  window's opening basis, then sweeps other sessions within half of its
  recovery limit and folds them until the limit (8 s); the one fold already
  begun finishes, and no fold begins after the limit, even for a session
  already checked (it is counted as left with facts). It enters the
  candidate order at a place derived from its own session id, so no session
  at the front blocks the rest. It never waits for a session another process
  holds: that session is left, as is everything past the limit, with its
  events intact, for a later start. Under the session lock a fold publishes
  only while the session still has facts its coverage does not include, so
  two starts that both counted a session publish it once. When a start leaves
  something for later, its first screen ends with a `Not folded yet` section:
  a count only of sessions it found with facts and did not fold, and a line
  without a count when it stopped before checking a session of this
  workspace (the limit ran out, or another process held it). It does not
  scan further to produce a number. Facts from those sessions may be missing
  above it.
  A publication that succeeds just before a crash, ahead of its coverage
  write, can still be published again by a later start (unchanged): one more
  checkpoint, built from the same events, so no fact is counted twice.
  Known limitation: a start whose task or workspace snapshot changes while it
  reads (another start's fold published meanwhile) does not show its first
  screen. It returns the snapshot-changed retry hint naming its task; reading
  again once publishing stops returns that task's current continuation. The
  start does not retry by itself.
  Verification: `tests/acceptance/start-recovery-budget.sh`.
<!-- check: tests/acceptance/start-recovery-budget.sh :: opening_basis_recorded -->
<!-- check: tests/acceptance/start-recovery-budget.sh :: busy_session_not_waited_for -->
<!-- check: tests/acceptance/start-recovery-budget.sh :: unchecked_said_without_count -->
<!-- check: tests/acceptance/start-recovery-budget.sh :: each_pending_folded_once -->
<!-- check: tests/acceptance/start-recovery-budget.sh :: control_hint_recovers_the_task -->
<!-- check: tests/acceptance/start-recovery-budget.sh :: replayed_fact_counted_once -->

## Saves at state boundaries; incremental agent saves; core tool surface

- **Saves happen at state boundaries, for facts that cannot be re-derived
  later.** `hook post-tool`
  appends the event, then saves (`memory save --auto`) only when the call was a
  **verification** (its output is gone once the call returns). Files touched
  never save: the session log has the event and the worktree has the content,
  and the next start folds both. Reads, listings and other shell commands
  never save. Stop and pre-compact save as before; a kill is folded at the next
  start. There is no cadence, no coalescing window and no save-frequency
  setting; `CORD_PLG_AUTO_SAVE_EVERY`, `CORD_PLG_AUTO_SAVE_MIN_CALLS` and
  `CORD_PLG_NUDGE_AFTER` from older installs have no effect. Hook state keeps
  `calls`, `since_agent_save`, `verifications_since_agent_save`, `auto_saves`,
  `boundaries{verification}` and the advisory `save_reminder_said` marker.
  <!-- check: tests/acceptance/cost-echo.sh :: five_auto_saves_preserved -->
- **The nudge is derived too**: one line of `additionalContext` after a
  successful verification-boundary auto-save when a previous boundary already
  passed without an agent save and this interval has not yet been reminded.
  Serial hooks with readable/writable state remind once until an observed
  successful agent save resets the marker; automatic saves and refused agent
  saves do not reset it. Stop still refuses once, asking for an incremental
  save. Scope, degraded-state limits and cost feedback are in
  [cost-echo-v0.md](cost-echo-v0.md).
  <!-- check: tests/acceptance/cost-echo.sh :: five_verifications_one_reminder -->
  <!-- check: tests/acceptance/cost-echo.sh :: failed_save_does_not_reset_reminder -->
- **Stop attempts a fact save before asking the agent to save.** On the first
  Stop after tool activity since the last agent save, the hook attempts
  `memory save --auto`. A failed attempt is reported as an error. Stop lets the
  turn end if the workspace HEAD and dirty fingerprint match the agent's last
  verified save in this session. In a window with no agent save, the hook must
  have verified a read of the bound task, observed no disqualifying action
  (such as a save or verification attempt, a new task or a read of another
  task), and confirm that HEAD and the dirty fingerprint still match the values
  recorded when the window opened. A missing basis cannot qualify the
  window for this read-only exception. Otherwise the hook asks once for
  `memory_save`, naming the open obligations and up to three requirements
  without current backing. With `stop_hook_active` or a refusal already
  recorded, Stop passes without another save. When the agent saved last,
  Stop issues no save reminder.
  <!-- check: tests/acceptance/write-trigger.sh :: stop_refuses_once -->
  <!-- check: tests/acceptance/write-trigger.sh :: stop_auto_saved_first -->
  <!-- check: tests/acceptance/write-trigger.sh :: stop_second_time_passes -->
  <!-- check: tests/acceptance/write-trigger.sh :: stop_saved_without_report -->
  <!-- check: tests/acceptance/stop-read-only-window.sh :: read_only_window_is_not_held -->
- **An automatic save records what the tools observed.** With no prior
  checkpoint to resume, it starts an `independent` lineage with no parent.
  Its stage records the observed facts and undeclared durable fields are
  unknown (`auto_save_no_agent_summary`). When it continues an active
  checkpoint, its lineage is `resume` and it inherits the durable fields,
  including every open obligation. The next start can resume either capsule.
  <!-- check: tests/acceptance/write-trigger.sh :: auto_never_drops_obligations -->
  <!-- check: tests/acceptance/write-trigger.sh :: auto_lineage_resume -->
  <!-- check: tests/acceptance/write-trigger.sh :: auto_resumable -->
- **`memory save --merge`** — an incremental agent save. stdin is a partial
  JSON: any of the five fields and/or ops `stage_note` (string),
  `unresolved_add[]`, `unresolved_done[]` (`{index | text, evidence{locator,
  sha256?, note?}}` — closing without evidence is `evidence_required`; an
  unknown item is `unresolved_item_not_found`), `constraints_add[]`, `next`,
  plus `phase` / `carry_over`. Fields not named are inherited from the current
  continuation; `provenance` marks named fields `declared`, the rest
  `inherited`. Unknown keys are `fields_unknown_key:<k>`. Ledger origin
  `memory_save_merge` (`mcp_save_merge` via MCP).
- **MCP surface**: the server exposes `memory_start`, `memory_save` and
  `verify`; every other tool is refused (`unknown tool`).
  `CORD_PLG_MCP_TOOLS=full` is retired: the server refuses to start with it.
  `memory_save` takes the ops above or `fields` (a subset is fine); all five fields with no ops is the classic full save,
  anything else runs `--merge`; an empty call is `invalid_arguments`.
- Cost effect: a six-call session with one verification and a few edits
  saves exactly twice, at the verification and at the stop.
- Verification: `tests/acceptance/session-s3.sh`;
  `p3-mcp-server.sh` (core surface, partial save, inherit);
  `write-trigger.sh` covers the post-tool hook: silent and no save on edits, a
  save at a verification.

- **Closing items**: every
  `unresolved_done` selector names an item of the list as it was before the
  save, so several indices in one save do not shift each other; the agent
  projection shows open items as `- [N] text` with those indices. Text
  matches whitespace-collapsed and ignoring ASCII case, else the one item it
  is a prefix of (or that is a prefix of it), at least 24 characters; two
  candidates are refused as `unresolved_item_not_found`, and the MCP refusal
  lists the open items with their indices.
  <!-- check: tests/acceptance/save-refusal.py :: test_closing_names_the_list_before_the_save_and_refusals_list_open_items -->

- **Evidence limit**: inherited evidence that completions push past 32 keeps
  the newest 32 (older refs stay in the checkpoint history; the MCP reply says
  how many); a declared `evidenceRefs` list over 32 is refused as
  `field_overflow:evidenceRefs`.
  <!-- check: tests/acceptance/save-refusal.py :: test_inherited_evidence_past_the_limit_keeps_the_newest -->

- New `unresolved_done` evidence is validated in full before taking that
  inherited-history window: oversized locator/note text or more than 32 new
  references is refused. A new reference cannot be dropped under the claim
  that it is preserved in an older capsule. Valid rolling of inherited
  evidence retains the existing `evidence_trimmed` reply.
  <!-- check: tests/acceptance/checkpoint-lossless-fields.py :: completion_new_33 -->

- **Nothing declared**: a field vcord filled as unknown (`not_provided`,
  `auto_save_no_agent_summary`) shows as `(not recorded yet)`, not as a list
  item; an unknown reason an agent gave stays `- unknown (<reason>)`.
  <!-- check: tests/acceptance/beta1-start-agent-projection.sh :: v3_unknown_reason_verbatim -->

## Quality metrics computed from the product

Metrics are defined on the product — capsule lineage + provenance, session
events, the projection ledger — so they compute the same way in any scene,
with no judge. `memory stats [--json]` gains `qc` (prefix-wide) and `qc_here`
(the current workspace):

- **resume pair**: a `ready` projection of capsule C0 in workspace W with
  `mode: resume`, followed by the first agent-declared save in W
  (`memory_save | mcp_save | *_merge | checkpoint_create | ui_* | memory_revoke
  | memory_close`) whose lineage descends from C0; a save that does not
  descend (new work) ends the search for that projection.
- **`drift_rate`** — over all resume pairs, declared items (each constraint,
  each obligation, the objective) present in C0 and lost or changed in the
  next agent save, ÷ all such items. Leaving with evidence is not drift (an
  obligation may close when the evidence count grew); a revoke is not drift;
  an objective change into a closed or independent capsule is not drift.
  `obligations_dropped_without_evidence` counts the obligation share.
- **`survival`** — the same items still present, ÷ all.
- **resume cost** — `resume_bytes_avg` (first-screen bytes of resume
  projections) and `resume_calls_to_first_action_avg` (tool calls before the
  first edit or verification in the session that started within 120 s of the
  resume, matched by workspace); `resume_sessions_matched` says how many
  resumes had a session to read.
- The numbers are `null` (text: `n/a`) when there is nothing to measure —
  never zero by default.
- Gate: the maintainers' private evaluation, which they run (pair counted;
  honest save → drift 0, survival 1; a silent drop → drift), and a budget
  check on `resume_bytes_avg`. The offline report
  does not call a model to grade the continuation's prose; missing execution evidence is
  inconclusive, not pass. Task success there is judged by each benchmark
  task's own tests, which cover only part of correct behaviour.
- `hook post-tool` / `start --hook` read stdin with a bounded wait
  (`CORD_PLG_HOOK_STDIN_WAIT`, default 0.5 s): an open stdin nobody writes to
  never hangs the host.
- Verification: `tests/acceptance/session-s4.sh` (exact counts on a
  constructed history).

## A verification is what the world answered

Two facts measured on Claude Code:

1. A Bash call that exits **0** arrives as `PostToolUse` with `tool_response
   {stdout, stderr, interrupted}` — no exit code field.
2. A Bash call that exits **non-zero** arrives as **`PostToolUseFailure`** with
   `error: "Exit code N\n<output>"` — and never as `PostToolUse`.

A hook on `PostToolUse` alone therefore sees only passing runs: every failing
test run goes to an event nobody listens to, and the fail → pass trajectory
the experience export is built on is invisible. So:

- **The exit code is the outcome.** `tool_event` records `exit_code` (0 from a
  `PostToolUse` with a response; N parsed from `error` on
  `PostToolUseFailure`). `classify_verification` returns `pass` iff
  `exit_code == 0`, else `fail`; there is no `unknown` outcome. The text never
  decides.
- **A rule is a result-report grammar, never a command name.** `v1.json`
  `rules[]{id, report, summary}`: `report` matches the output of a test
  report (TAP `ok N`/`not ok N`, unittest `Ran N tests`, pytest `=== N passed
  ===`, cargo `test result:`, go `ok pkg 0.01s` / `PASS` / `FAIL`, jest
  `Tests: N passed`, our `summary pass=N failed=M`); `summary` lends the one
  line shown. A command that merely mentions `tests/acceptance/x.sh` (a `sed`,
  a `grep`) is not a verification; a runner nobody wrote a rule for is one
  the moment it prints TAP.
- **Installed on `PostToolUseFailure`** as well: the same `cord-plg hook
  post-tool` command; uninstall removes it, doctor reports
  `hook_entry_missing:PostToolUseFailure`.

Verification: `session-s2.sh` (a failing run sent as
`PostToolUseFailure` derives `→ fail`; a path mention is not a verification;
an unknown runner's TAP with exit 2 is `fail`), `session-s3.sh`,
`session-s4.sh`, `write-trigger.sh` and `beta1-install-loading-points.sh`.

## Verify: vcord runs the verification

Recognising verifications in arbitrary Bash output is guessing after the fact:
formats are unbounded (`pytest -q`, project scripts), pipes replace the exit
code with `tail`'s, and the tail may miss the summary.
Instead, the MCP tool `verify` runs the command itself.

- **Input**: `command` (the agent's choice, tier `agent`) or `id` of a command in
  `.cord/verify.json` (`{"commands": {"unit": "pytest -q"}}`), usable only when
  that file is tracked and unmodified against `HEAD` (tier `declared`: the
  project, not this session, chose it). `timeout_s` 1–3600, default 900.
- **Execution**: `/bin/bash -c` with `pipefail` (a POSIX `sh` only when bash is
  absent, with `pipefail` if it supports it — the receipt says which), in the
  workspace, own process group; stdout+stderr hashed in full, last 64 KiB kept; on exit or timeout the
  whole group is killed (exit 124 on timeout).
- **Result**: a failing verification is a result, not a tool error. The text
  content's first line is the receipt (`kind: cord-plg-verify`, tier, command,
  exit_code, full-output `output_sha256`, 512-byte `output_tail`); the rest is
  the tail for the agent. `structuredContent` carries the same receipt.
- **Recording**: the PostToolUse hook for a tool named `…__verify` reads the
  receipt from any host shape (object, `structuredContent`, content list, text
  first line) and records `verified_by: cord` + tier. A claimed receipt that is
  malformed is an error, never a verification.
- **Verdict**: exit code alone (`rule: cord-verify:<tier>`), summary = last
  non-empty output line. No report grammar is involved; the grammar path stays
  as the lowest tier for plain Bash.
- **Surface**: the MCP core surface is three tools: `memory_start`,
  `memory_save` and `verify`.

Verification: kernel unit tests (receipt shapes, malformed refusal, exit-code
verdict); `verify-tool.sh` (real MCP server + installed hooks — failure as result,
pipefail, full-output digest, timeout kills the group, declared tier only when
committed, hook records and auto-saves); `p3-mcp-server.sh` (three tools).

## Observed save refusals

The existing `ledger/projections.jsonl` additionally records
`{kind:"refusal", save_outcome_version:1, origin, reason, ts}` at recognized
ordinary save refusal exits. `reason` and refusal `origin` are fixed allowlisted
categories; unknown exceptions are `other`, never raw field names or paths.
Full/merge/auto handlers own their outcomes. A failed merge is recorded once,
under its merge origin, whether it failed in validation or at publication.
MCP records validation failures before CLI dispatch, but does not re-record
CLI failures. These are observations, not publication/recovery authority.
Only fixed, known pre-publication refusal categories use `kind:refusal`.
Other errors use `kind:save_error`: publication may already have happened or
rollback may be uncertain. They are counted separately as
`indeterminate_errors_excluded`, not added to the refusal numerator/denominator.
Failure telemetry requires a canonical installer-owned prefix; it does not
create a prefix or follow an aliased/owner-symlink path to record its rejection.
The unit is a handler execution (retries are separate), not a unique user
intention. `attempts` names observed determinate outcomes, not all requests.
An indeterminate error may coexist with an already-published checkpoint and
must not be added to attempts. New or reused refusal categories need review
of their publication boundary before inclusion in the certainty allowlist.

Successful checkpoint records add `save_outcome_version:1`. A refused workflow
phase that still saved the capsule is a **success** here and continues to appear
in the separate `phase_refusals` count.

These counts are prefix-wide, not per-workspace. `memory stats` exposes
`saves.refusals`, `saves.refusal_rate` and
`saves.refusal_observation`. The rate is refusals / (successes + refusals) for
version-1 records in the requested time window and the same explicit-save
population: `memory_save`, `memory_save_merge`, `mcp_save`, `mcp_save_merge`,
`checkpoint_create`, `agent`. Auto and close/revoke paths are excluded from
both sides. Legacy successes are counted separately; empty denominators are
null / n/a, never a historical zero-refusal claim.

Coverage is best-effort: pre-handler parsing/bootstrap failures, missing
runtime, crashes and unavailable ledger cannot be reliably observed. Append
failure must not change original stdout/stderr, return code or saved state.
Tests: `save-refusal.py` plus the two refusal checks in `session-s3.sh`.


## Workspace discovery and report contributions

The session event log remains the source. `sessions/.active-index/catalog`
is a disposable workspace navigation and unassigned-count projection;
`<session>/.report-inputs` contains disposable strict presentation inputs and
rule-versioned classifications. Neither is an authorization source. Project
confirmation, managed verification continuation and structure source locators
still read the original records, including their existing strictness rules.
The source schema and capsule format do not change. Management inventory
recognizes only these two exact private derived directories and excludes cached
copies from source reachability; unknown sibling names and symlink roots refuse.
<!-- check: tests/acceptance/fixtures/session_contributions.py :: inventory_recognizes_disposable_session_views -->

Managed appends extend only the changed session's input chunk (128 events),
its classification suffix on demand, and its workspace hash bucket/counts.
Discovery is published by the existing active-index writer, not a second event
writer. Coverage binds directory identity, existing writer/legacy markers,
source stamps, source validation generation, and reducer version. Observed
legacy-writer marker or directory changes rebuild; a later managed append cannot bless an
already invalid coverage stamp. Lifecycle changes and folding update the same
navigation entry. Pending source writes prevent a cached snapshot from being
used. Invalid derived files fall back to source reads, never empty success.
<!-- check: tests/acceptance/fixtures/session_contributions.py :: legacy_writer_stamp_forces_discovery -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: corrupt_contribution_rebuilds_from_original -->

A hot first-screen unassigned summary checks each requested-workspace member's
source/meta stamps before using the covered cumulative facts. A changed member
is re-derived from its originals on that query, without waiting for a complete
report: a still-damaged source returns inconclusive with an unknown count on
every query; a repaired or legitimately appended source becomes countable again
on the next query. It does not re-read every old byte to claim a new audit. This is
not a filesystem watcher: an unannounced offline edit outside the requested
workspace is discovered by a subsequent source scan/audit, not by every hot
query. Supported writers publish the existing dirty/legacy signals. Complete
report discovery checks member source/meta stamps; unknown or changed sources
use the strict reader. A report reuses the metadata already checked during
discovery instead of validating stale fold hints a second time. Silent old-byte changes with unchanged file metadata
require an explicit source audit. `memory audit --session <id>` invalidates the
cumulative display generation before its existing full-source audit; this does
not upgrade that command's documented tolerant-JSON scope into a strict report
or cryptographic archive audit. Authorization never acquires this relaxation.
<!-- check: tests/acceptance/fixtures/session_contributions.py :: explicit_source_audit_invalidates_cumulative_generation -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: legacy_fold_metadata_reuses_validated_report_inputs -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: hot_summary_rejects_changed_member_before_report -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: hot_summary_rejects_changed_meta_before_report -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: hot_summary_recovers_after_source_repair_without_report -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: hot_summary_counts_valid_external_append_without_report -->

Cold discovery/contribution parsing runs outside the source/index writer lock.
A cold reader stages its data and uses nonblocking publication with a coverage
comparison. Concurrent changes may discard staging; source writers do not wait
for the reader to parse old logs. Source success does not depend on publication
of derived data. A cold query may stage only under an already existing native
writer index; it must not create `.active-index` in a legacy/read-only prefix.
Without that index, discovery returns the source scan without publishing it.
The unassigned summary then uses the original strict source reader: an empty
workspace stays empty and silent, valid facts remain countable, and a damaged
source remains inconclusive.
Report query failures still provide no report/cursor.
<!-- check: tests/acceptance/fixtures/session_contributions.py :: read_only_start_does_not_create_writer_index -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: source_append_completes_while_cold_reader_paused -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: save_completes_while_cold_reader_paused -->

Source validation and original-event parsing share a descriptor-length boundary
captured before reading. Buffer read-ahead is bounded by that same length;
concurrent appended bytes are not included in that read. Before returning a
complete result, both the descriptor and the named source are checked against
the captured identity/size/time stamp. Observed append, truncation or replacement
refuses the read, without publishing a new validated/contribution result. This
does not make the filesystem transactional or detect edits that leave all of
those stamps unchanged. It bounds pursuit of a growing source, not the size of
an already large source, total query memory, or wall-clock I/O time. Retry uses
a new source boundary; no automatic retry or new source-writer lock is added.
The historical unterminated-tail policy for reports, strict duplicate-key
rejection, physical source line numbers and complete authorization reads remain
unchanged.
<!-- check: tests/acceptance/fixtures/session_source_boundary.py :: does_not_read_concurrent_tail -->
<!-- check: tests/acceptance/fixtures/session_source_boundary.py :: refuses_partial_success -->
<!-- check: tests/acceptance/fixtures/session_source_boundary.py :: no_contribution_publication -->
<!-- check: tests/acceptance/fixtures/session_source_boundary.py :: stable_unterminated_report_tail_keeps_legacy_policy -->
<!-- check: tests/acceptance/fixtures/session_source_boundary.py :: duplicate_keys_still_refuse_report -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: start_completes_while_cold_reader_paused -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: catalog_publication_failure_keeps_source_append -->

Complexity is stated by operation, not as an unconditional constant-time report:
settled discovery does not enumerate all session directories or parse unrelated
metadata. Its result buckets and member-stamp checks scale with sessions of the
requested workspace; explicit-task report membership excludes covered sources
that contain neither that task nor world-unassigned facts. Known appends and
warm reports do not parse old event-log bytes; task-event classification is
reused by source generation and rule digest. Reports still decode selected
derived chunks, construct detailed unassigned entries and assemble ordered facts; output size,
task-history traversal and consumers requiring raw sources remain separate
costs. The first-screen count uses one cumulative workspace record. New or
unexplained sources and rule-version changes can require cold work. Directory
churn can also trigger the pre-existing conservative active-index audit window.
<!-- check: tests/acceptance/fixtures/session_contributions.py :: hot_report_reads_no_old_source_bytes -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: hot_report_reclassifies_no_old_events -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: managed_append_only_classifies_tail -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: cross_process_report_exact_facts -->
<!-- check: tests/acceptance/fixtures/session_contributions.py :: initialized_mcp_returns_new_progress -->

An explicitly requested MCP report uses the latest recorded instruction from
the same complete fact window for language selection. It does not run a second
raw history/ledger query for that presentation choice. Missing instructions
retain the existing objective/stage language fallback; no new source text is
stored.
<!-- check: tests/acceptance/fixtures/session_contributions.py :: mcp_report_language_reuses_one_fact_window -->

### Cold catalog construction

Cold catalog construction groups scanned members by workspace and bucket.
Each nonempty bucket is written once, and each workspace index and aggregate
once, into an unselected generation. Row facts and unknown counts use the same
rules as incremental publication; incremental writers still update only their
affected bucket. Member source checks, query budgets and the final nonblocking
coverage compare-and-swap (CAS) remain in force. A failed or superseded stage cannot select partial
facts or overwrite a concurrent writer's coverage. This reduces staging I/O,
not the number of source members checked by a hot query, and is not a latency
guarantee. Diagnostic `session.catalog_stage_rows`,
`session.catalog_stage_bucket_writes`, and `session.catalog_stage_scope_writes`
count staged rows and successful file writes, not successful publication.
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: bulk_one_write_per_workspace_bucket -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: bulk_one_index_and_summary_per_workspace -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: bulk_bad_source_stays_unknown_not_zero -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: bulk_external_append_visible_in_next_start -->

Concurrent cold readers use a nonblocking advisory `catalog/rebuild.lock`:
only its holder stages a generation. This lock never participates in source
writes or authorizes publication; the existing short coverage CAS still does.
A busy or unusable lock falls back to strict originals, including the first
screen when no manifest exists. It does not wait, publish partial facts or hide
damaged sources. Process exit releases ownership; an idle lock file does not
mean a build is running. Unsafe lock paths are not followed. This bounds
concurrent staging, not concurrent strict scans or total query latency.
`session.catalog_build_acquired`, `session.catalog_build_busy` and
`session.catalog_build_unavailable` count lock outcomes, not successful builds.
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: busy_builder_parallel_starts_never_stage -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: busy_builder_parallel_starts_keep_complete_facts -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: busy_builder_bad_source_stays_unknown -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: busy_builder_does_not_block_native_session_writer -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: released_builder_rebuilds_without_deleting_lock_file -->
<!-- check: tests/acceptance/fixtures/session_catalog_bulk.py :: unsafe_builder_lock_falls_back_without_following_link -->

### Presentation query input budgets

A complete report's session-input phase and the first-screen unassigned summary
share one budget across their nested session readers, cache hits, cold discovery,
and strict fallback: 256 MiB reserved input bytes and 65,536 visited directory
entries/catalog members. Each source/cache opening reserves its frozen size
before reading; repeated reads spend again, failed reads do not refund. A JSONL
line is limited to 8 MiB, including its newline, while this query is active.
A nested retry does not reset the budget. Exhaustion remains sticky even when a
cache reader catches the error. A subsequent independent request starts fresh.

`session_query_incomplete:byte_limit`, `:entry_limit`, or `:line_limit` refuses
a complete report (no report provision or cursor advancement). The first screen
keeps the existing inconclusive/null count and reason instead of presenting a
partial count or zero. Originals and accepted saves are not rolled back or
rewritten. Repairing the source lets a subsequent request recover.
<!-- check: tests/acceptance/fixtures/session_query_budget.py :: oversized_source_refused_before_read -->
<!-- check: tests/acceptance/fixtures/session_query_budget.py :: failed_mcp_report_never_advances_provision -->

This is a per-query session-input work bound, not a whole-process memory limit
or a wall-clock deadline. It excludes the separately bounded capsule/ledger
readers, explicit source audits, task-structure authorization lookup, and other execution
consumers. Display's existing timeout still applies. Queries run synchronously
inside their owning thread (including the display worker); no budget is shared
between concurrent independent requests. The timing counters
`session.query_reserved_bytes`, `session.query_entries`, and
`session.query_budget_failures` expose reservations/work, not actual bytes read
or a latency claim. Cold staging is coordinated as described above; coalescing
concurrent strict source scans remains separate.
<!-- check: tests/acceptance/fixtures/session_query_budget.py :: ordinary_query_succeeds -->
<!-- check: tests/acceptance/fixtures/session_query_budget.py :: oversized_source_refused_before_read -->


## One report observation for MCP start

When a saved task's MCP start already reads a complete report for its decision
frame, its world-unassigned summary is a projection of that same successful
report. Counts, costs and unknown semantics are unchanged; detailed entries
are omitted and `shown` is zero. No second session catalog read is required.
The report's existing source checks and the start's final basis/selection
checks remain in force. This is a request-local value, not a persistent cache
or authorization source. Later requests read current sources normally.
If the report cannot be read, start still attempts the independent summary
reader: a ledger failure must not erase readable [world](verification-events-v1.md#world) facts; a failed source
must not become an empty successful summary. Raw, hook and unsaved starts
retain their summary-only route.
<!-- check: tests/acceptance/fixtures/start_report_summary.py :: mcp_full_reuses_one_catalog_load -->
<!-- check: tests/acceptance/fixtures/start_report_summary.py :: mcp_compact_reuses_one_catalog_load -->
<!-- check: tests/acceptance/fixtures/start_report_summary.py :: report_failure_preserves_independent_summary -->
<!-- check: tests/acceptance/fixtures/start_report_summary.py :: changed_source_is_visible_on_next_request -->
<!-- check: tests/acceptance/fixtures/start_report_summary.py :: damaged_source_stays_inconclusive -->
