# vcord Memory Runtime over MCP — v0

`cord-plg mcp` serves work memory as MCP tools on stdio. It is the
product's main entry for agents; hooks and managed blocks remain thin adapters
to the same native runtime.

## Shape

- Transport: MCP stdio (one JSON-RPC 2.0 message per line). Protocol versions
  offered: `2025-06-18`, `2025-03-26`, `2024-11-05`.
- The harness spawns and owns the native server. There is no listening port or
  daemon. Normal start/save dispatch and verification use the shared native
  implementation directly. Two management reads
  still run the installed `cord-plg` CLI: the workspace list behind the
  `cord-memory://workspaces` resource, and the workflow read in the start
  fallback used when native start returns no start bundle for the default
  task. Results are
  returned as `structuredContent`.
  <!-- check: tests/eval/rust_mcp_start.py -->
- Invalid requests and failed start/save calls are errors with their reason.
  A verification command's failed exit is an ordinary tool result containing
  its receipt, so the host can record the failure rather than discard it.
  <!-- check: tests/acceptance/verify-tool.sh -->
- Projections record `trigger=mcp`; full saves record `origin=mcp_save`,
  incremental saves `origin=mcp_save_merge`. Native verification also records
  its execution facts and receipts.

## Upgrade during a connection

> [MCP call entry](mcp-call-v1.md), "Forwarding layer": by default
> `cord-plg mcp` forwards every call to the native installed at that
> moment, so an upgrade does not refuse the connection. This section
> describes the one-process server, kept behind `CORD_PLG_MCP_MODE=inprocess`;
> its refusal and recovery below (fallback B) also apply when the native's contract no
> longer matches the one the connection negotiated.
> <!-- check: tests/acceptance/fixtures/mcp_forward.py :: inprocess_mode_keeps_fallback_b -->


The harness spawns the server once and keeps it. `memory_start` and
`memory_save` run the native binary now on disk again; `verify` runs in this
process; and the server process keeps the adapter code it started with. After
the installation under the prefix changes, the two no longer agree (an older
adapter cannot read what a newer binary wrote, and would say so only after
the save had landed). The server therefore binds itself, when it starts
serving and before it reads its first request, to the generation it *is*,
and compares the manifest's `native_hotpath_sha256` against it before and
after every tool call. A connection that was initialized and sat idle
through an upgrade is bound to the old generation, not to what it finds at
its first tool call.
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: guard_refuses_save_after_upgrade -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: idle_connection_save_refused -->

What the process is comes from the launch chain, never from the manifest it
reads at start: the bootstrap (`cord-plg-bootstrap`, the launcher that starts the
native binary), having verified the native against its sidecar (the `.sha256`
digest file beside it) and the manifest, hands the digest to the process it execs
(`CORD_PLG_BOOT_NATIVE_SHA256`, set by the bootstrap over any value the
caller's environment carried), and the server binds to that. Between the
bootstrap's check and `serve` an installer may replace native and manifest;
the loaded code is still the old generation, so the server names itself the
old one, says so on stderr, and refuses every tool call as
`installation_upgraded` with both generations. A native started without the
bootstrap binds to the digest of its own executable; a handoff that is not a
digest, or a native that can establish neither, is `installation_unverifiable`
and the manifest does not stand in. The started generation reports its
`source` (`bootstrap` or `self_digest`). The race between the bootstrap's
check and its exec is not closed by this: the digest it hands over is the one
it verified, not a lock on the file.
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: loaded_old_generation_is_refused_after_swap -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: loaded_old_generation_names_itself_from_the_bootstrap -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: loaded_old_generation_says_so_at_start -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: direct_start_binds_to_its_own_bytes -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: invalid_handoff_is_unverifiable -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: bootstrap_handoff_overrides_the_environment -->

- A different native digest refuses the call before anything runs or is
  written (`installation_upgraded`, `isError`), naming the generation it
  started under and the one on disk, with structured recovery instructions. Reads are
  not exempt: an older adapter must not claim to have understood a newer
  continuation.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: guard_refuses_start_after_upgrade -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: idle_connection_start_refused -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: idle_connection_verify_refused -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: refusal_names_both_generations -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: nothing_written_by_refused_calls -->
- Connection diagnostics retain only the first initialize's `clientInfo.name`
  and `version`: nonempty strings of at most 128 bytes each, with no control
  characters. Other client fields are not retained; missing or invalid identity
  is null. A repeated initialize cannot replace the first identity; a tool call
  before initialize freezes an unknown identity. The fields are self-reported
  compatibility metadata, not authentication or an authorization source.
  Before-call refusals include `installation.client_info`; a change during a
  call includes `installation_changed_during_call.client_info`. Full, compact,
  and text preserve the same metadata. They add no events or persistent store.
  The recovery policy uses an exact compatibility table, currently only
  `claude-code` / `2.1.309`. That pair is listed because, with that
  client's desktop entry over stdio, a tool call after the server exited was
  observed to recreate the connection and resume the same task before saving. This is not immediate/background reconnection, an uptime
  guarantee, or evidence for terminal/other UIs sharing those wire strings.
  The selector sees only the self-reported pair, not the surrounding UI; it
  cannot distinguish two entries using that pair. If that behaviour is
  contradicted, the pair is removed rather than the rule widened. Names alone,
  other versions and malformed/missing identities remain unverified. No host
  identity can bypass installation or task validation.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: initialize_client_identity_is_bounded_and_first -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: malformed_client_identity_is_unknown -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: missing_client_identity_is_unknown -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_keeps_client_identity -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: race_keeps_client_identity -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: refusal_text_keeps_client_identity -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: identity_diagnostic_preserves_start_text -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: identity_diagnostic_preserves_repair_text -->
- For a verified compatibility pair, an unbound connection exits after emitting and flushing the upgrade
  refusal (`connection: closing`, exit status 0). Its stderr diagnostic is
  best effort: a closed stderr pipe does not change the exit status.
  A bound connection must not discard an implicit task identity and invite a
  blind save/verify replay. It stays `open`, refuses all work, and returns
  `next: memory_start` with `recovery.next_call.name` and exact `recovery.next_call.arguments`
  (workspace and canonical work_id). Only that exact memory_start request,
  without history/details/new-task options, acknowledges the selection and
  closes the old process after a refusal; it does not execute the request.
  Repeat that same memory_start on the new connection. Task context resolution
  ([task context](task-context-v1.md)) validates its task/resource/default generation; only after it
  succeeds may the refused save or verify be retried. Missing tasks or changed
  default generations refuse instead of selecting another task. No binding is
  persisted or inferred across connections, and unrelated unbound calls keep
  their existing semantics. Manual reconnects still require explicit selection.
  Both full and compact carry the complete recovery object,
  `host_recovery: observed_restart_on_next_call` and explicit
  `human_action_required: false`. A host that restarts the process can continue
  without manual intervention; the fallback explicitly requests reconnection
  and task selection if tools remain unavailable. Unverifiable installations
  keep the connection open and ask for repair.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_bound_blind_replay_refused -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_recovery_complete -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_selection_ack_closes_without_write -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_restored_explicit_save -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_restored_verify_event -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_changed_default_recovery_refused -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_missing_resource_recovery_refused -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_stderr_pipe_closes_cleanly -->
  For an unverified compatibility pair (including an unknown Codex version),
  both bound and unbound connections stay `open`, with
  `host_recovery: manual_reconnect`, `human_action_required: true` and
  `next: reconnect_mcp`. Every tool continues to be refused without source
  writes. An exact selection acknowledgement does not close this connection.
  The installed update does not replace already loaded server code: the
  upgrade that installs this policy still uses the old connection behavior.
  This policy applies after the host has loaded the new server.
  The receipt explains that repeated retries here cannot recover; use the
  host's reconnect/reload facility and, when bound, issue the exact supplied
  memory_start as the first task call on the new connection. No new persistent
  binding is introduced, and no particular host UI command is invented.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_codex_manual_guarded -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_codex_selection_and_writes_preserved -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_name_only_manual_guarded -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_new_version_manual_guarded -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_other_name_manual_guarded -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_malformed_manual_guarded -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_missing_manual_guarded -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_codex_manual_restored_same_task -->
  An upgrade during an already executed call preserves its native result and
  withdraws the in-process report; it does not replay the operation.
  A claimed asynchronous verification retains its original execution handle
  across recovery: query/cancel it on the newly selected connection, never
  submit the command again just because the transport changed.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: full_pending_query_preserves_request -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_worker_survives_reconnect_once -->
  For a default task the canonical work_id is its stable (generation) id. A
  host session whose hook binding is that default task records the repeated
  memory_start as the same default task — not an explicit selection of an
  unregistered id — so its attribution and automatic saves are unchanged. An
  id that is not the bound default stays an explicit request (unassigned when
  unknown); a session without a binding keeps the earlier attribution.
  <!-- check: tests/acceptance/hook-task-binding.sh :: recovery_start_naming_the_bound_default_stays_the_tasks -->
  <!-- check: tests/acceptance/hook-task-binding.sh :: recovery_start_does_not_block_the_automatic_save -->
  <!-- check: tests/acceptance/hook-task-binding.sh :: an_unknown_task_id_is_still_unassigned -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: refused_upgrade_closes_connection -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: refused_upgrade_asks_no_human -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: closing_server_says_why -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: every_refused_tool_closes -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_refusal_says_closing -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: race_then_refusal_closes -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: unverifiable_keeps_connection_and_asks_human -->
- The identity must be verifiable, not merely present. A manifest that is
  unreadable or not JSON, one that parses but has no `native_hotpath_sha256`
  that is a lowercase 64-hex digest (missing, wrong type, wrong format), and
  an installed prefix (one with the installer's `owner` marker) whose
  manifest is gone are all `installation_unverifiable` and refused the same
  way; nothing is written. A connection whose identity could not be read when
  it started stays unverifiable for its life: repairing the manifest later
  does not turn an unknown start into a known one.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: unreadable_manifest_is_unverifiable -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: manifest_empty_object_is_unverifiable -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: manifest_digest_wrong_type_is_unverifiable -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: manifest_digest_bad_format_is_unverifiable -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: owned_prefix_without_manifest_is_unverifiable -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: nothing_written_by_unverifiable_calls -->
- The same digest under a new install id (the same pack installed again) and
  a rollback to the same bytes stay compatible: compatibility is the bytes,
  not the install event. Only a prefix that is not an installation at all (no
  manifest and no `owner` marker: a source checkout) is unguarded.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: reinstall_same_pack_is_compatible -->
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: rollback_to_same_bytes_is_compatible -->
- A new connection on the upgraded installation works.
  <!-- check: tests/acceptance/mcp-upgrade-guard.sh :: new_connection_on_upgraded_install_saves -->

A change that lands while a call runs cannot be refused in advance. The
post-call check detects and names it; it is not an atomic generation lock for
the whole call (a change undone before the check is not seen, and nothing
prevents two different binaries from serving two calls in a row). What the
binary that ran returned stands (`capsule_sha256` and the saved state, or the
verification result and its recording); the report derived in this process is
withdrawn (`user_report.status: unavailable`, reason
`installation_upgraded_during_call`, with the saved `capsule_sha256`); the
result carries `installation_changed_during_call` with both generations, its
top-level `next` is `reconnect_mcp` for every consumer (the ordinary next of
a save or start does not stand in front of it); and the next call is refused. For `verify` the change
is observed around the in-process run of the command.
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: raced_save_keeps_the_native_result -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: raced_save_withdraws_in_process_report -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: raced_save_next_is_the_reconnect -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: raced_verify_keeps_the_check -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: raced_verify_names_the_change -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: call_after_race_is_refused -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: call_after_verify_race_is_refused -->

The compact projection the installer registers for hosts (`CORD_PLG_MCP_DETAIL=compact`)
carries both states on all three tools, in `structuredContent` and in the
text: the refusal with both generations and `next: reconnect_mcp`; the
change during a call with its object, the withdrawn report, the saved
`capsule_sha256`, and `next: reconnect_mcp` in place of the ordinary next.
Nothing else about the compact form changes.
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_refusal_names_both_generations -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_refusal_text_carries_both_generations -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_raced_start_names_the_change -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_raced_save_withdraws_report_and_reconnects -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_raced_save_text_carries_the_change -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_raced_verify_names_the_change -->
<!-- check: tests/acceptance/mcp-upgrade-guard.sh :: compact_call_after_race_is_refused_with_both_generations -->

A refused call is not recorded as a host tool observation. Cost: two manifest
reads per tool call (before and after), unmeasured. The installer still tells
the user to load a new session after an upgrade; this guard is what makes an
old connection safe until they do, and the exit after the refusal is what lets
a restarting host move on by itself.
<!-- waiver: the host-observation skip and the per-call cost are not observed by a check; a two-host new-window run measures the reconnect path and the cost on real hosts -->

## Tools

The only tool surface is `memory_start`, `memory_save`, `verify` (default
`CORD_PLG_MCP_TOOLS=core`). `full` is retired and refused at startup; the old
`memory_ls`, `memory_show`, `memory_revoke`, `memory_rollback` and
`workflow_show` tool names are not callable.
<!-- check: tests/acceptance/p3-mcp-server.sh :: core_surface_three_tools -->
<!-- check: tests/eval/rust_mcp_start.py :: retired_full_mcp_installed_entry_refuses_checkpoint_bytes_unchanged -->

| tool | principal arguments | behavior |
|---|---|---|
| `memory_start` | `workspace?`, `work_id?`, `new_task?`, `fresh?`, `history?` | Native selection and verified continuation; text is the agent projection |
| `memory_save` | `workspace?`, `work_id?`, changed fields, `phase?`, `carry_over?` | Native save/merge and workflow decision; existing `task_operation` supports [fork/join](task-fork-join-v1.md) |
| `verify` | `workspace?`, `work_id?`, `command` or declared `id`, `fresh?`, `timeout_s?`, `request_id?`, `operation?`, `execution_id?` | Native verification receipt, or an unconfirmed local continuation with an exact query locator |

Omitting `operation` selects the blocking `wait` behavior. For a
[local verification](local-verification-v1.md), submit with a stable
`request_id`. To query, pass the returned `continuation.next_call` to
`verify`: it contains `operation="query"`, `execution_id`, `workspace`
and `work_id`. To request cancellation, change only `operation` to `cancel`.

On the configured isolated verification route, submit returns before execution
ends. Query or cancel with the same `request_id`, task, basis, command, timeout
and `fresh` value as the submission. The environment that provides this
route (`cord-environment`) runs at most two verification workers at once and
allows a fixed number of new verifications per work opportunity (one, or two
when so configured); a further request is refused, and repeating an earlier
request ID retrieves that request's result.
Pending transport results have `execution_complete=false` and `cost=null`; they supply no execution or task-completion proof. Query from a fresh connection after response loss; never replace the request ID to recover an unknown outcome.
Task reports and `--with-text` exports include `managed_execution`: registered attempts, actual process starts, terminal references and monotonic intervals. Missing terminal, cleanup or matching clock-domain facts remain unknown and stay in the coverage denominator. These intervals sum managed command time, including owned group cleanup; they are not whole-task wall time. Explicit-task `cost.wall_s` remains null. Independent readers need the original events (`--with-text` or the existing owned environment export).
Linux managed interval clock domains bind the kernel boot identity and canonical monotonic namespace offset. Missing offsets, a different current/child namespace, or a changed domain keep the interval unknown; a namespace inode alone does not establish or disprove comparability.
A test controller can turn off only the new interval collection for one verification by mounting a read-only `/cord-qualification.json` that names that exact task, command, basis and request ID. A writable or mismatched file refuses the verification before any command runs. Tool arguments cannot turn it off; the intervals of such runs stay unknown, and the other verification facts are still recorded.
The bench consumer (`tests/bench/consume.py`) accepts `--window`, a
monotonic qualification window owned by the external runner and pinned to the
exact task export. It reports time within that window separately from managed
command time and from attempts of unknown duration; it does not replace native
whole-task `wall_s`.
<!-- check: tests/acceptance/managed_execution.py -->

`workspace` is an absolute path; omission uses the server process's cwd.
All three tools accept `work_id`; omission uses `CORD_PLG_WORK_ID` when bound,
otherwise the legacy default. An explicit ID must match the process binding.
`new_task` allocates a separate ID; it cannot combine with an ID, binding,
`fresh` or history. `fresh` is for independent default work, not an explicit ID.
<!-- check: tests/acceptance/explicit-task-selection.py -->
<!-- check: tests/acceptance/process-task-binding.py -->

`memory_save` accepts `stage_note`, `unresolved_add`, `unresolved_done` with
closure evidence, `constraints_add`, `next`, or a subset of `fields`.
The six field keys are `objective`, `constraints`, `stage`, `unresolved`,
`evidenceRefs`, `next`. Omitted fields are inherited in a merge; all six
without incremental operations use a full save. Empty saves and extra field
keys are rejected. A phase request accompanies changed fields; it is not a
claim of completion. Read both the save result and `workflow.refused`.
<!-- check: tests/acceptance/p3-mcp-server.sh :: core_incremental_save -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: core_empty_save_rejected -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: extra_field_rejected -->
<!-- check: tests/acceptance/workflow-close.sh :: mcp_finish_saves_refusal_not_success_of_goal -->

## Decision frame

An agent that gets each step right can still lose its place against the goal
over several turns: polishing after the suite is green, chasing prerequisites,
reporting completion with obligations open. vcord does not judge whether that
is happening — that needs the goal's meaning — it states the facts the agent
needs to judge for itself. The agent's own `memory_start` carries a
`## Decision frame` section (policy order key `decision`, right after the
continuation): the recorded objective (or that none is recorded, with the
history pointer), the obligation account (closed, with/without evidence, open
with the first items verbatim), the instruction account (prompts received;
those whose **ended** session registered no obligation and changed no file;
active sessions are excluded), the tool
calls since the last obligation closure, and the last verification with the
number of edits after it. "With evidence" means the ledger recorded a
verification reference at closure; whether that evidence covers the
requirement is the evidence-basis question (see Requirement backing and Evidence basis), not stated here. A
session with no registered obligation and no file change is an event
diagnostic: a read-only task can finish correctly without one. An empty account
with no recorded closures says `none registered (coverage unknown)`: absence of
recorded obligations is not proof that the task has none.
<!-- check: tests/acceptance/e16-from-ledger.sh :: mcp_replay_and_lifecycle -->

Every successful `memory_save` result carries
`decision_frame` with `open`, `closed`, `steps_since_last_closure` and
`edits_after_last_verification`. When the once-per-turn Stop save reminder
fires (see [session-v1.md](session-v1.md)), it also names the obligations still open, verbatim
from the capsule; a turn that already saved stays silent. The host runs
Stop after the reply text exists, so this is one correction turn after the
wording, not a block before it; whether the host re-requests the model is the
host's documented behaviour, not checked here. Hook starts do not
compute the frame (latency budget).
<!-- check: tests/acceptance/p3-mcp-server.sh :: start_has_decision_frame -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: save_states_decision_frame -->

## Obligation sources

An obligation is a bounded statement (`unresolved` items stay strings within
the existing 500-character, 32-item limits); the instruction it comes from is
not restated but named. `memory_save` accepts `unresolved_add` items of the
form `{text, source: {kind: "prompt", session, sha256}}` and an
`unresolved_source` list attaching a source to an open item by text. vcord checks
only that the source exists: a recorded prompt (that `sha256`) of a session of
this workspace; otherwise `unresolved_source_unknown` and nothing is saved. The
agent declares the relation; vcord never infers it from timing, and a source is
not evidence: closing still needs `unresolved_done` evidence. Two identical open
statements cannot carry a source by text (`unresolved_source_ambiguous`). The
association is recorded beside the save as a ledger row (`kind:
obligation_source`, keyed by the whitespace-normalised statement's sha256 and
the capsule digest); it is not a capsule field, so every reader of `unresolved`
is unchanged, a reworded statement simply has no source, and a capsule restored
without its prefix ledger shows none. The agent's own `memory_start` appends
`← instruction sha256:<8> (memory_start history:{kind:prompt})` to such an
item; the text is read with `history:{kind:prompt, grep:<sha256>}`. A
`field_too_long:unresolved` or `unresolved_source_unknown` refusal lists the
newest recorded instructions as `source_candidates` (session, sha256, first
line) — candidates, not a claim of origin. Hook starts do not compute sources.
<!-- check: tests/acceptance/p3-mcp-server.sh :: obligation_sources_declared_verified_and_pointed -->

## Requirement backing

An agent that reports completion while a requirement has no check behind it is
the case to catch. vcord does not decide whether a check covers a requirement; it
records which check the agent names and states what the recorded runs say.
`memory_save` accepts `backed_by` items `{text, check}` (a declared id from the
committed `.cord/verify.json`) or `{text, run}` (the `recording.execution_id` of
a vcord verification run of this workspace); `text` must match exactly one
requirement — a constraint or an open obligation. Runs count only when they are
attributed to the work (an explicit `work_id`, as bound hosts pass); a default
work's verifications are unassigned and leave a backing at `no_run` or
`unknown_run`. Unknown checks or runs refuse
(`backed_by_unknown_check`, `backed_by_unknown_run`); the association is a ledger
row (`kind: requirement_backing`), not a capsule field. The task report's
`requirements_backing` then classifies every accepted requirement or boundary relation of the structure
(no other kind of relation is counted), every constraint and every open obligation:
`current` (a passing run of that check or that run after the last edit), `stale`
(passed, but edited since), `failed`, `no_run`, `unknown_run`, or `none`; the
agent's `memory_start` decision frame ends with `requirements without current
backing: N of M (relations in force + constraints + open obligations) — …`, and every successful
`memory_save` carries `unbacked_requirements {count, total, items}` (compact
detail keeps `count` and `total`; the names are on the `memory_start` view). A
run vcord executed sits in its own MCP session; the host's observation of the
`verify` reply (its post-tool hook) places that run in the host's own step
order, so an edit after the run makes its backing `stale` wherever the sessions
started. The frame
also says `constraints: none recorded` when the work has no constraints, since
rules and boundaries live there. A backing never closes an obligation and never
raises a check's status; coverage sufficiency is the reader's judgement.
<!-- check: tests/acceptance/p3-mcp-server.sh :: requirement_backing_declared_classified_and_shown -->

## Requirement interpretations, criteria and the completion report

A criterion states *how* a requirement is observed to hold, between the
requirement and the check that backs it. `backed_by` items may carry
`criterion` (at most 2,000 characters, stored whole): `{text, criterion, check}`
or `{text, criterion, run}`; a criterion alone (`{text, criterion}`) is a
declaration without a check yet and leaves the requirement unbacked. The agent
turns a criterion into an actual check itself — a declared check, an existing
test subset, or a script of its own anywhere outside the judged tests — and runs
it through `verify`, so a gap it finds returns through the ordinary verify
result and a later `backed_by {text, criterion, run}` records the passing run
(a structure relation is named by `relation` in place of `text`; the first
screen's hint reads `backed_by {relation|text, criterion, check|run}`).
`memory_save` also accepts `interpretations` — `{text, reading, unspecified:
[{point, choice}]}` — the agent's reading of a requirement and the points the
instruction left open with the choice made (reading ≤2,000 characters, at most 10
points of ≤400 characters; claims are stored whole, displays shorten them). Each item must name exactly one requirement to count: a task-structure
relation by `relation` (its id, or the stable reference of its text), a
constraint or an open obligation by `text` (its complete text, or its stable
reference `sha256:<12 to 64 hex>`); a `text` that names no constraint and no
open obligation is then looked for among the relations
(`task-structure-v0.md`). Otherwise it is kept as an unbound claim (see flow
relief below) and the reply lists what can be named (`requirement_candidates`:
each entry carries `relation` for a relation or `ref` for the others; its
`text` is a preview of at most 60 characters). The list is the task as its
report read it when the list was made:
`requirement_candidates_source` gives that capsule and whether it is the one
this save published (`same_as_saved`, null for a refusal, which published
nothing). A report that cannot be read, or that names no capsule, gives no
list: `requirement_candidates_unavailable` says how to refresh, and the
save's own answer is unchanged. The same
holds for `backed_by`; a later
declaration for the same requirement supersedes the earlier one, which stays in
the ledger (`kind: requirement_interpretation`). All of this is **claim**, never
fact: vcord checks existence and bounds, not meaning.
<!-- check: tests/acceptance/p3-mcp-server.sh :: c1_criteria_interpretations_and_completion_report -->

Every successful save carries `requirements_without_criterion {count, total,
items}` beside `unbacked_requirements` (full detail only; compact detail
keeps the save at most half its full size and the count is on the first
screen). The first screen adds `requirements without a criterion: N of M` and,
when any recorded instruction of the work has no obligation source pointing at
it, `instructions with no source link: N of T (sessions …)` — a missing link
only; an instruction with five requirements and one registered still counts as
linked. A request for the workflow's terminal phase is the formal completion entry;
without a workflow, so is a `carry_over` save or the save that closes the
last open obligation. Refused or accepted, that save carries `completion_report` (schema `cord-completion-report/v0`), in
which every line is tagged `fact` (what vcord recorded: statuses, runs, counts,
cost) or `claim` (what the agent declared: criterion, reading, unspecified
choices); `associated checks passing` is not "requirement satisfied". An
ordinary save never carries a completion report. Compact detail keeps the
report's accounts and per-requirement statuses and drops the claim texts. The
Stop hook's existing block reason names up to three requirements without current
backing; it adds no block condition of its own.
<!-- check: tests/acceptance/p3-mcp-server.sh :: c1_criteria_interpretations_and_completion_report -->

**Flow relief.** vcord's bookkeeping must not become extra work the
agent repeats. A `backed_by` or `interpretations` item whose `text` names no
single requirement does not refuse the save: the save goes through, the item
is kept as an unbound claim (ledger `kind: requirement_claim_unbound`), never
counted as backing, and the reply carries `requirement_claims_unbound`,
`next_claims` and `requirement_candidates` (in both details). More than 10
unbound claims in one save refuse (`requirement_claims_unbound_too_many`);
unknown checks or runs, malformed items and a conflicting `work_id` still
refuse before anything is written. An `unspecified` point may carry `kind`:
`conflict` (the requirement conflicts with an existing test or constraint, and
the choice says how it was resolved) or `unchecked` (a risk the agent saw and
did not check); both, and the unbound-claim count, reach the completion report
in both details. A refused save's `next` is the refusal's own way out, so
compact hosts keep it. A process bound to the task (`CORD_PLG_WORK_ID`) is told
to omit `work_id`. Hooks speak on events, not on every call: a quick (<10 s)
ordinary command, successful or failed, is recorded but not echoed; the first edit after a
verification names the requirements whose passing backing it made stale, once
per verification→edit cycle. **Report delivery:** a
Stop carries no full report. It never blocks for a missing `Cord report:`
line; the save reminder for unsaved changes is a separate condition and stays.
A Stop says something to the user (`systemMessage`, never model context) only
as a short notice, two lines at most, for a save refused in this turn, a
binding that went stale, an installation that changed, or a matter that needs
the user's decision; a notice is recorded in the session as `notice`
(`notice_id`, `instance`, `status`, `channel`), named after the existing
error, refusal or execution event, and is said once per (`notice_id`,
`instance`) in a scope — a recurrence after recovery is a new instance. A
notice is not a report and never moves the report range.
<!-- check: tests/acceptance/p3-mcp-server.sh :: requirement_backing_declared_classified_and_shown -->
<!-- check: tests/acceptance/write-trigger.sh :: stop_saved_without_report -->
<!-- check: tests/acceptance/turn-report-display.sh :: missing_marker_does_not_block_stop -->
<!-- check: tests/acceptance/turn-report-display.sh :: missing_marker_does_not_bypass_required_save -->
<!-- check: tests/acceptance/turn-report-display.sh :: ordinary_saves_stop_without_full_report -->
<!-- check: tests/acceptance/write-trigger.sh :: refused_save_stop_gives_short_notice -->
<!-- check: tests/acceptance/turn-report-display.sh :: refusal_reason_found_before_trailing_output -->
<!-- check: tests/acceptance/turn-report-display.sh :: mcp_refusal_reason_named_from_tool_response -->
<!-- check: tests/acceptance/turn-report-display.sh :: mcp_refusal_reason_named_from_error -->
<!-- check: tests/acceptance/turn-report-display.sh :: notice_identity_handles_interleaving_and_recurrence -->

**Unbound claims and unchanged starts.** A claim whose text names no
constraint or open obligation stays unbound with its own text: it is never
rebound by adjacency. The latest recorded instruction is kept beside it as
context only (`nearest_instruction`, `relation: nearest_in_time_unconfirmed`),
and two unbound claims in one save stay two claims; their declared conflicts and
unchecked risks reach the report marked unbound. A malformed or overlong claim
item is left out and named in `claims_rejected`; the rest of the save is
published, and a save with nothing else to publish is refused. A
`memory_start` whose first screen is unchanged since this connection returned
it gets a short unchanged view (`view_unchanged`); `full: true`, history,
details, a changed view or another task get the whole text.
<!-- check: tests/acceptance/p3-mcp-server.sh :: c1_criteria_interpretations_and_completion_report -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: requirement_backing_declared_classified_and_shown -->

**Delivery points and the report line.** A full report is given once, at a
delivery point — a code or design handoff open for review (pushed, not
merged, not installed: said so), the settlement of an agreed experiment batch
(an inconclusive one included), a merged or installed change, or the user's
explicit request — never for ordinary progress, and never asked for by vcord.
At a delivery point, where vcord's MessageDisplay hook (a host hook that can
replace a reply's displayed text) is registered, the agent
ends the reply with a line that says only `Cord report:` and that line is
replaced on screen (display only; the transcript and the model keep the line)
with the task's user-facing report, not a generic vcord product goal. The
report's first paragraph states its range (what it covers since the last
provision, what it does not), that display is unconfirmed, and how to retrieve
this very report again. The objective and agent statements keep their whole
meaning, including trailing conditions, and are escaped as text. A new
progress statement requires an attributed, observed successful save in this
session since the previous provision; an inherited stage is labelled as
previous progress, not this update. Normal `stage_note` and `next` are
sufficient: write them in the user's language as outcomes and remaining work,
not a command journal. No additional model request or mandatory form is
introduced.
<!-- check: tests/acceptance/turn-report-display.sh :: observed_save_progress_and_condition_not_cut -->
<!-- check: tests/acceptance/turn-report-display.sh :: marker_expands_with_scope_and_unconfirmed_note -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_lists_every_declared_save_in_range -->
<!-- check: tests/acceptance/turn-report-display.sh :: display_scope_binds_verified_capsule -->
<!-- check: tests/acceptance/turn-report-display.sh :: explicit_task_retrieve_command_is_executable -->

Whether a save states new progress is read from the saved capsule, not from
how the save was called: its stage must be `declared` by that save and known.
A save made through Bash (the stage in stdin) therefore counts like an MCP
save; an `inherited` or `derived` stage, a refused save and another task's
save never count as this update.
<!-- check: tests/acceptance/turn-report-display.sh :: bash_save_declared_stage_is_progress -->
<!-- check: tests/acceptance/turn-report-display.sh :: bash_save_inherited_stage_not_new_progress -->
<!-- check: tests/acceptance/turn-report-display.sh :: bash_refused_or_foreign_save_not_progress -->

An accepted save's capsule must belong to the report's frozen selected task
chain before it contributes progress or opened/closed obligations. A matching
optional work_id alone is insufficient: defaults in different workspaces or
in different generations are distinct. Both Bash and MCP observations use
this check. Membership follows the selected primary resume/join chain; a
fork/adopt boundary does not turn source-task saves into this update, and
joined children remain provenance. No current-pointer reread may move the
report to another generation while its range is being rendered.
<!-- check: tests/acceptance/turn-report-display.sh :: successful_foreign_workspace_bash_excludes_progress_and_obligations -->
<!-- check: tests/acceptance/turn-report-display.sh :: successful_foreign_workspace_mcp_excludes_progress_and_obligations -->
<!-- check: tests/acceptance/turn-report-display.sh :: successful_foreign_explicit_task_is_not_current_progress -->
<!-- check: tests/acceptance/turn-report-display.sh :: local_save_still_counts_progress_and_obligations_after_foreign -->
<!-- check: tests/acceptance/turn-report-display.sh :: old_default_generation_save_is_not_current_progress -->
<!-- check: tests/acceptance/turn-report-display.sh :: new_default_generation_save_positive_control -->
<!-- check: tests/acceptance/turn-report-display.sh :: bash_whole_field_declared_progress -->



**Observation levels and the provided range.** A report is *requested* (the
agent's `Cord report:` line, `memory_save{report: true}`, or `cord-plg memory
report`), *generated* (a snapshot of the task's capsule and session events is
frozen — task, participating sessions with their start and end positions,
capsule digest — then the text is rendered and its sha256 computed), and
*provided* (handed to a channel: `display` through MessageDisplay, `tool_receipt`
in an MCP save reply, `assistant` when the final reply is observed to contain
the whole text). No channel confirms that the user saw it:
vcord records a provision (`report_delivered` with `level: provided`, `scope`,
`report_sha256`, `channel`, and for display the host's `turn_id`/`message_id`)
before it returns the text, and never claims display. The next report covers
everything since the last **provision** in the same consumer scope — the host
session for hooks, the MCP connection (`connection_id`, generated at
initialize) for a pure MCP host — and says so; a reconnect starts a new scope
and says that other connections' provisions are not counted. Only a provision
moves the range; read-only queries (`memory report`, retrieval by id, history)
never do. Events after the snapshot belong to the next report; a report of
task A never consumes task B's range; two windows on one task keep their own
ranges. Earlier `report_delivered` records without `scope` keep their meaning
and give no range: a report after one says its start is imprecise. The
hook-state marker is a projection: when it is missing or disagrees with the
session log, the range is rebuilt from the log or starts at this session's
beginning, and the report says so; nothing is assumed delivered.
<!-- check: tests/acceptance/turn-report-display.sh :: scope_covers_all_progress_since_last_provided -->
<!-- check: tests/acceptance/turn-report-display.sh :: query_does_not_advance_provided_cursor -->
<!-- check: tests/acceptance/turn-report-display.sh :: task_a_delivery_leaves_task_b_cursor -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_scope_isolated_between_sessions -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_body_and_event_range_share_snapshot -->
<!-- check: tests/acceptance/turn-report-display.sh :: legacy_report_events_do_not_gain_new_scope -->
<!-- check: tests/acceptance/turn-report-display.sh :: corrupt_report_state_does_not_skip_progress -->
<!-- check: tests/acceptance/turn-report-display.sh :: display_record_before_output_is_not_confirmation -->

**Retrieval.** `cord-plg --json memory report --report-id sha256:<64 hex>
[--session <id>]` returns a provided report verbatim from this task's session
log (the named session only, when given): `report_id`, `text`, `scope`,
`provided_at`, `channel`, `session`. It refuses an unknown id
(`report_not_found`), a report of another task (`report_task_mismatch`) and a
stored text whose digest differs from the id (`report_digest_mismatch`); a
record without `scope` is returned with `scope: legacy_unknown`. Retrieval
uses read-only task selection. If the selected identity cannot be verified, it
returns the selection error. Retrieval generates nothing, writes nothing and
moves no range. The reply that provides
a report names this command in its metadata, outside the text whose digest is
the id.
<!-- check: tests/acceptance/turn-report-display.sh :: retrieve_command_from_receipt_returns_verbatim_text -->
<!-- check: tests/acceptance/turn-report-display.sh :: retrieve_wrong_id_refused -->
<!-- check: tests/acceptance/turn-report-display.sh :: retrieve_other_task_refused -->
<!-- check: tests/acceptance/turn-report-display.sh :: retrieve_legacy_event_marks_scope_unknown -->

Cumulative progress lists named recorded closures from the task chain, excluding
subsequently reopened items; it never treats the closure count as completion or
proof of the overall goal. Small open lists are shown intact. For a larger list,
newly registered items observed in this update are shown; other responsibilities
remain recorded and their relation to this update is explicitly unknown. This is
not automatic relevance classification or permission to discard old goals.
Failures, stale backing and declared unchecked risks remain visible without a
fixed first-N cutoff. Unknown coverage is not failure. A successful command is
not overall validation; the default view omits command fragments and internal
bookkeeping totals. Declared conflicts are agent-reported tradeoffs, not an
authorization request; absence of conflict never implies no decision is needed.
<!-- check: tests/acceptance/turn-report-display.sh :: missing_decision_not_inferred_from_no_conflict -->

Facts about executions still come only from this task and session, after the
latest instruction and previous report. Resolved non-reuse executions count once;
unresolved and other-task receipts are explicitly excluded. The latest command
result is task-wide and cannot be represented as this update's test or as proof
of goal achievement. The complete technical report and source history remain
available through the existing management reads.

The rendered text is recorded as `report_delivered` with `channel: display`.
Repeated placeholders in one display batch expand once; an already expanded
body is not appended again. An unfinished streaming marker is not a delivery;
a complete line or final batch is required. This is protocol-level behavior,
not proof that every desktop host renders or replaces batches correctly. Reuse never
crosses a task: a redisplay of a message (same task, turn and message id) shows
the report delivered for that message, wherever it is in the session; another
message or another task gets its own report. Without a message identity, the
last report for this task is shown again only when nothing was recorded since.
Reuse records no new delivery: rendering never moves the counting window. Without the
line the hook returns before any state. Stop asks for the line once per
instruction (never on a continued stop) only where the hook is registered, asks
for a save on the same block only when the plain reminder would (the workspace
changed since the agent's save), and does not repeat a report the reply already
showed as a notice. A background-task notification the host submits as a
prompt (it starts with `<task-notification>`) is kept as `host_notification`,
not as an instruction: it does not ask for the line again and does not decide
the report's language.
<!-- check: tests/acceptance/p3-mcp-server.sh :: c1_criteria_interpretations_and_completion_report -->


<!-- check: tests/acceptance/turn-report-display.sh :: line_replaced_with_report -->
<!-- check: tests/acceptance/turn-report-display.sh :: no_line_no_state -->
<!-- check: tests/acceptance/turn-report-display.sh :: missing_marker_does_not_bypass_required_save -->
<!-- check: tests/acceptance/turn-report-display.sh :: unregistered_never_asks_for_line -->
<!-- check: tests/acceptance/turn-report-display.sh :: shown_report_not_repeated_as_notice -->
<!-- check: tests/acceptance/turn-report-display.sh :: new_session_first_report_counts_only_this_session -->
<!-- check: tests/acceptance/turn-report-display.sh :: missing_marker_does_not_block_stop -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_has_progress_next_and_recorded_result -->
<!-- check: tests/acceptance/turn-report-display.sh :: unresolved_receipt_not_counted_as_verification -->
<!-- check: tests/acceptance/turn-report-display.sh :: redisplay_same_message_same_facts -->
<!-- check: tests/acceptance/turn-report-display.sh :: other_task_receipt_not_counted_as_verification -->
<!-- check: tests/acceptance/turn-report-display.sh :: redisplay_old_message_shows_its_own_report -->
<!-- check: tests/acceptance/turn-report-display.sh :: task_switch_shows_that_tasks_report -->
<!-- check: tests/acceptance/turn-report-display.sh :: task_b_events_not_counted_for_task_a -->
<!-- check: tests/acceptance/turn-report-display.sh :: notification_does_not_ask_for_line_again -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_keeps_user_language_after_notification -->

**Process constraints.** Some requirements are not something a
test run can show (do not modify tests/, change only named modules). A backing
may name paths instead of a check: `{text, paths: {unchanged: [globs]}}` (1–10
relative globs, `**` any depth, `*`/`?` within a segment, a bare directory
covers everything under it). The agent's judgement is only which paths the
requirement is about; whether any changed is read from Git at report time —
every path that differs from the work's first checkpoint head now (committed,
staged, unstaged, deleted, untracked and not ignored), whoever changed it. This
is the net change at report time, not the whole history: a change undone
before the report and ignored files are not seen, so `current` means "no net
change in these paths", not "never touched". Status
is `current` (none changed) or `failed` (with up to three changed paths and the
total), `unknown_paths` when no basis can be read; never `stale`. At most one of
check/run/paths per backing. The export consumer checks such a status against
the declaration and against itself; the reading itself stays the exporter's.
<!-- check: tests/acceptance/p3-mcp-server.sh :: requirement_backing_declared_classified_and_shown -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: c1_gap_found_by_own_check_fixed_and_reverified -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: reuse_is_evidence_not_a_run -->
<!-- check: tests/acceptance/write-trigger.sh :: stop_names_requirements_without_backing -->

## Evidence basis

A requirement the user stated but no check backs is the one an agent silently
satisfies by its own reading and then reports as verified. vcord does not judge
the reading; it states the fact. Every successful `memory_save` result carries
`evidence_basis` — the work's recorded verification runs (`recorded_runs`,
`pass`, `fail`), how many were agent-chosen commands versus runs against
project-declared checks (`agent_chosen_runs`, `declared_runs`), and how many
checks the project declares at all (`declared_checks`, from `.cord/verify.json`).
The start and save paths each read one task report and derive both the evidence
basis and decision frame from that value. No cross-request cache is introduced.
The existing count fields are nullable: confirmed absence from both the Git
commit and working tree, or a valid empty declaration, means zero; a declaration
that cannot be read as committed and unmodified means `declared_checks: null`.
When recorded verifications are available but the declaration is not, the view
is partial. If the report itself is unavailable, its run counts are null and
the decision frame is omitted. Text states the read failure reason (save preserves it in the existing `next`
text, including compact mode); these
supplementary failures do not block start or undo a successful save. This does
not assert completeness of historical projection-ledger records.
<!-- check: tests/acceptance/p3-mcp-server.sh :: view_faults_keep_unknown_and_nonblocking -->
The agent's own `memory_start` appends the same facts as two lines at the end of
the Evidence section, including "declared checks: none in this workspace" when
nothing is declared. Hook starts do not compute it (latency budget); a fresh
start has nothing saved to back. The compact projection keeps the field.
<!-- check: tests/acceptance/p3-mcp-server.sh :: save_states_evidence_basis -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: start_names_absent_declared_checks -->

## Model-facing detail

Hosts hand `structuredContent` to the model, so every field of a result is
carried in each later request. A host registration therefore sets
`CORD_PLG_MCP_DETAIL=compact` (the installer writes it into the MCP entry's
environment; hook commands do not get it). With it, `memory_start`,
`memory_save` and `verify` return one projection of the same native result,
computed by copying or dropping fields, never by re-deriving them:
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_start_view_and_state -->

- `memory_start`: `result`, `mode`, `work_id`, `workspace`, the bounded first
  screen as `view`, and `workflow` with phase,
  next phase, blocking reasons and current completion eligibility. Audit copies
  (`agent_view` metadata, `continuation`, `binding`, `receipt`) are dropped.
- `memory_save`: `result`, `work_id`, `capsule_sha256` (hooks read it to
  recognise a save), `next`, refusal reasons and the same short `workflow`.
- `verify`: kind, command, result, exit code, tier, the last 1,000 characters
  of output, `facts_sha256` (the digest of the receipt's facts) and the
  `recording` identity (schema, source, status, work id, observation and
  execution ids, event references). By these the host hook resolves its
  observation of the reply to the native event — a projected receipt resolves
  through its facts digest, an altered one does not — and the agent names the
  run (`memory_save` `backed_by` `run`). The full output, basis, interval and
  route details stay in the native receipt.

`content[0].text` is the same JSON as `structuredContent`, so a host that
passes either one gives the model the same projection. Any field that explains a refusal (`reason*`, `refus*`, `next*`, `error`) is
kept wherever it appears, and an error result stays an error. Bounded history
pages are returned unchanged. Without the variable, every client (the
environment runtime, acceptance tests) receives the full result.
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_default_is_full -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_start_view_and_state -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_save_keeps_hook_receipt -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_verify_keeps_outcome -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: compact_is_smaller -->

## Resources

### Same-start continuation view

Ordinary `memory_start` returns `structuredContent.agent_view.text` with exactly
the bytes of its bounded `content[0].text`. Both come from one native start
bundle, including its `capsule_sha256`, observed `basis`, `renderer`, `policy`,
`validity`, `unknown_fields`, `sections_given`, `sections_omitted`, `bytes`,
`budget` and `text_sha256`. The adapter transports these values; it does not
read the capsule again or derive workflow eligibility. The v0 text budget is
8,192 UTF-8 bytes. Unknown, known-empty, stale and omitted fields keep their
existing meanings; omitted text can be read through the same capsule locator.
<!-- check: tests/eval/rust_mcp_start.py :: structured_agent_view_same_start -->

Consumers that prefer structured results should use this bounded view for
continuation. It is navigation, not permission to finish. Native work identity,
verification and current completion remain authoritative. Evidence entries are
locators, not expanded document bodies. No full view is added to projection
ledger records or to every tool response.

A presentation failure leaves native status/workflow readable and returns
`agent_view.text=null` with `reason_class`; it never implies a fresh complete
view. An older no-bundle response retains its compatibility text but declares
`start_bundle_unavailable`. A bundle without renderer metadata declares
`projection_record_unavailable`. Explicit fresh/new-task allocation and history
queries retain their own JSON response shapes, without claiming a resume view.
<!-- check: tests/eval/rust_mcp_start.py :: invalid_policy_preserves_observation_without_projection_retry -->

### Whole-item first screen

The bundled pack declares `selection: whole_items` and an 8192-byte budget.
The current renderer is `agent-projection/13` (MCP
`agent-projection/mcp-14`); every projection row records it. A view that
fits is shown whole, with no `Omitted` notice and
`agent_view.view_incomplete: null`. A view that does not fit shows, in this
order: the navigation shell (the header with task and capsule and the
worktree line, the continuation with validity and closure facts, and the
`previous` section), the `## Omitted (over budget)` notice, the chosen
sections in the pack's display order, and the tail (the basis observation and
the instruction). The shell, the notice and a linked project goal, whole, are
reserved before anything is chosen. Sections are then chosen in this order:
objective, next, the task structure, the decision summary, open obligations,
constraints, then the other sections in the pack's order, whole item by whole
item; a section takes items until the next one does not fit. No item is cut.
Within the structure, boundaries in force, pending relaxations and pending
withdrawals of a user's-words path proposal share the highest priority; a pending
relaxation leaves its boundary in force. A relation listed in two groups (a
boundary in force that also has a pending relaxation) is one item: it is
shown in both groups, or named once in the notice and counted once there. A
path proposal set by the user's words is listed in its own group. An item section
shown in part ends with a line saying how many more items or obligations the
notice lists.
<!-- check: tests/acceptance/first-screen-items.sh :: complete_view_has_no_notice -->
<!-- check: tests/acceptance/first-screen-items.sh :: crowded_view_whole_items -->
<!-- check: tests/acceptance/first-screen-items.sh :: boundary_whole_or_named -->
<!-- check: tests/acceptance/first-screen-items.sh :: pending_relaxation_not_lifted -->

The notice names what was left out by reference: positions as ranges with
`(k of total; from:F)`, structure relation ids, and whole sections by name.
It says that what is not shown still holds, then gives a first read without a
cursor, `memory_start(details:{field:<field>,capsule_sha256:SHA})` or
`cord-plg --json memory details --field <field> --capsule SHA` (with
`--work-id` for an explicit task; `field=context` for sections without a
field), and a continue form: items by `from:<next_from>` (a chunked item by
`offset` with the same `from`), byte fields and context by
`offset:<next_offset>`, context with its `observation_sha256` (CLI
`--observation`). Each named item field carries its first missing position as
`from`; it is a start, not the whole undelivered set. A named reference is not
a delivered item. `agent_view.view_incomplete` carries the same set
(`undelivered`, `sections_omitted`, `read`, `budget`).
<!-- check: tests/acceptance/first-screen-3a.sh :: first_read_has_no_cursor_placeholder -->
<!-- check: tests/acceptance/first-screen-3a.sh :: cli_context_first_and_continue_verbatim -->

The command-line and hook screens of one start show the same items. The MCP
screen takes the plan the agent shape would choose for its own input, and
chooses its own only when that plan does not fit (`plan_basis: shared` or
`own`). The command-line input also carries the capsule locator, so the MCP
screen of a saved point may show different obligations from its command-line
screen. Every screen shows each obligation or names it in its notice, and the
named read returns it: to see all obligations, read what the current entry's
notice names. The MCP screen (full and compact results alike) never carries
the free-text summary, which it reads with details in every view.
<!-- check: tests/acceptance/first-screen-items.sh :: every_obligation_shown_or_named -->
<!-- check: tests/acceptance/first-screen-items.sh :: entry_shapes_share_their_set -->
<!-- check: tests/acceptance/first-screen-items.sh :: cli_details_reads_named_items -->

The header leaves out `call_id: not_run` (the record and JSON keep it) and the
next line's short capsule digest when the same version is shown in full
below. The worktree line, `- worktree: N behind upstream|<default ref> (local
refs, not fetched)` or `distance unknown`, is a header line, so a screen that
leaves out the workspace facts still shows it; a repository with no upstream
and no remote has none.
<!-- check: tests/acceptance/first-screen-3a.sh :: call_id_not_run_hidden_four_shapes -->
<!-- check: tests/acceptance/first-screen-3a.sh :: short_digest_once_four_shapes -->

The structure hint of UserPromptSubmit names the details structure read
instead of `structuredContent`. Its start and details instructions retain the
caller's explicit storage task selection in both languages and both MCP and
CLI forms; they are read in that task's workspace. A shell is not assumed to
inherit an MCP connection's binding, and a missing/wrong task cannot
cross-read a capsule.
<!-- check: tests/acceptance/first-screen-3a.sh :: structure_hint_names_details_read -->

The initial MCP details command omits its cursor: item fields continue with
`next_from` as `from`, while stage/summary/evidenceRefs continue with
`next_offset` as `offset`. CLI `--from` denotes the corresponding position or
byte offset. No universal `from` argument is sent to a byte-field MCP read.
<!-- check: tests/acceptance/first-screen-items.sh :: advertised_mcp_byte_reads_full_compact -->

Derived sections omitted from the screen (decision, workspace facts,
experience, workflow and navigation) map to `details.field=context`, not to
an unscoped raw start. Context is the JSON object of full sections built by
that same projection before budget selection. It is transient, never a new
store or authority, and uses the existing byte-page budget and task/capsule
validation. Its `basis_validity` is `current_observation`, not saved evidence.
The first page returns `observation_sha256`; a nonzero context offset must
carry it, and any different observation rejects the continuation even if the
capsule is unchanged. Reassemble and check the returned digest before treating
the content as complete. A refresh observes current facts, not a historical
snapshot. CLI and both MCP shapes use this same reader; cross-task and changed
capsule reads remain refused. The advertised CLI read includes explicit task
selection. No raw `start` is described as a full-state substitute.
<!-- check: tests/acceptance/first-screen-items.sh :: context_pages_complete_and_bound -->
<!-- check: tests/acceptance/first-screen-items.sh :: omitted_derived_sections_really_read -->
<!-- check: tests/acceptance/first-screen-items.sh :: advertised_cli_context_keeps_explicit_task -->
<!-- check: tests/acceptance/first-screen-items.sh :: context_full_compact_equal -->
<!-- check: tests/acceptance/first-screen-items.sh :: context_other_task_refused -->
<!-- check: tests/acceptance/first-screen-items.sh :: context_continuation_requires_observation -->
<!-- check: tests/acceptance/first-screen-items.sh :: context_changed_observation_refused -->
<!-- check: tests/acceptance/first-screen-items.sh :: context_refresh_reads_current_facts -->
<!-- check: tests/acceptance/first-screen-items.sh :: context_changed_capsule_refused -->

An incomplete view returns `isError: false`: leaving items out within the
budget is not a refusal, and its tail does not say "continue" — it says to
read what is listed before a related decision. Argument, identity, conflict,
installation-generation and corruption refusals are unchanged. A pack without
`selection` keeps its earlier reading (whole sections dropped, then
`projection_budget_exceeded`). When even the shell and notice do not fit, the
start returns `agent_view.text=null` with `projection_budget_exceeded` and the
capsule resource, never an empty ready view. An unchanged repeat of an
incomplete view keeps `view_incomplete` and says the missing part still holds.
<!-- check: tests/acceptance/first-screen-items.sh :: degraded_is_not_error -->
<!-- check: tests/acceptance/first-screen-items.sh :: unchanged_repeat_keeps_incompleteness -->
<!-- check: tests/acceptance/first-screen-items.sh :: v0_pack_keeps_refusal -->

The decision summary is chosen after the structure and before obligations;
obligations keep their own order. It is built field by field from the same
frame facts: counts with their scope, `not recorded` and unknown states,
closure without evidence, the last check's outcome and the edits after it,
and what "no source link" does not mean. "Relations in force" on its count
lines means the accepted requirement and boundary relations, not every
relation of the structure. Samples, id lists, command text and how-to hints
stay in the complete frame, which `memory_start(details:{field:context})`
(and the CLI `memory details --field context`) returns; the summary heading
names that read. The summary is shown whole or named as omitted, never cut. A
recorded command is shown on one line (control characters escaped); the
record is unchanged. A pack without `selection` keeps the complete frame in
its place.
<!-- check: tests/acceptance/first-screen-3b.sh :: summary_on_first_screen -->
<!-- check: tests/acceptance/first-screen-3b.sh :: summary_keeps_states -->
<!-- check: tests/acceptance/first-screen-3b.sh :: context_returns_complete_frame -->
<!-- check: tests/acceptance/first-screen-3b.sh :: multiline_command_one_line -->
<!-- check: tests/acceptance/first-screen-3b.sh :: summary_from_same_facts -->
<!-- check: tests/acceptance/first-screen-3b.sh :: lean_budgets_decision_whole_or_named -->
<!-- check: tests/acceptance/first-screen-3b.sh :: v0_pack_keeps_complete_frame -->

A replay compares a recorded row byte for byte only under the renderer that
recorded it; a row whose renderer differs from today's is counted as an older
renderer, never compared.
<!-- check: tests/acceptance/first-screen-worktree.sh :: same_renderer_replay_is_exact -->
<!-- check: tests/acceptance/first-screen-worktree.sh :: older_renderer_row_counted_not_compared -->

The decision summary lines are stored inputs of a row, so a recorded input
gives its recorded body under today's renderer. The eight fixtures kept from
`agent-projection/11` and `mcp-12` (none of them carries a path proposal from
the user's words or a pending withdrawal) give their recorded bodies today,
two of them with the older count wording `(constraints + open obligations)`,
and differ in the renderer version alone. That holds for these eight only: a
recorded input that carries such a proposal is grouped anew by today's
renderer, and in general a row of an older renderer is counted, never
compared, as above. Earlier versions of this screen are in Git history.
<!-- check: tests/acceptance/e16-from-ledger.sh :: prior_renderer_input_reproduces_its_body -->

Doctor records the first screen apart from the tool call: `first_screen` is
`view_complete`, `view_degraded` or `view_unfit`, while `tools` stays
`mcp_tool_returned` or `mcp_tool_refused`. A degraded view is a returned
call; it is never task readiness or doctor health.
<!-- check: tests/acceptance/first-screen-items.sh :: doctor_records_view_apart -->

### Whole-item reads and snapshot references

`memory_start` `details` reads `unresolved`, `constraints`, `objective`, `next`
and `structure` of the capsule named by `capsule_sha256`, which must be the one
the current start selects; another capsule is refused and asks for a refresh.
Items are read from `from` until `next_from` is null, and a page holds whole
items only. `complete` says this field of this capsule has no item left; it
never says the task is complete. A field whose state is unknown returns
`state: unknown` with its reason and `total: null`, never an empty list.
`structure` returns each relation of the snapshot whole, with its source and
the resource review of the same start; it is never rebuilt from `constraints`.
`dependencies_undeclared` uses the same relation-basis decision as the first
screen: a normal save cannot clear unknown impact. Revoked relations remain
marked revoked, not newly effective requirements.
<!-- check: tests/acceptance/checkpoint-items.sh :: undeclared_change_matches_start -->
<!-- check: tests/acceptance/checkpoint-items.sh :: ordinary_save_does_not_clear_unknown -->
<!-- check: tests/acceptance/checkpoint-items.sh :: no_false_unknown_for_boundary_or_empty_dependencies -->
<!-- check: tests/acceptance/checkpoint-items.sh :: items_read_whole -->
<!-- check: tests/acceptance/checkpoint-items.sh :: unknown_stays_unknown -->
<!-- check: tests/acceptance/checkpoint-items.sh :: structure_read_whole -->
<!-- check: tests/acceptance/checkpoint-items.sh :: old_capsule_read_refused -->

`max_bytes` (2,048–32,768 for these five fields; 2,048–16,384 for `context`,
`stage`, `summary`, `evidenceRefs` and `structure_audit`) is a hard limit on
the complete tool result, text and `structuredContent` together: the result
carries the page twice, so a budget of 32,768 delivers about 16 KiB of items
to the model. An item that does not fit the page is named in `blocked` with
the budget it needs, and the page does not move past it. An item whose
complete result needs more than 16,384 bytes can also be read in chunks with
`offset`, and `blocked.how` says so, so a client that cannot ask for more than
16,384 still has a next step; one that needs more than 32,768 is read only in chunks. A chunk is
transport, and the item counts as obtained only when the joined chunks match
the chunk's `item_sha256`, then parse its `encoding: json_item` JSON. This is
the complete item, including source and current review, not just its text.
The nested item's `text_sha256` is the existing normalized source lookup key
(for relations, the raw relation JSON digest); it is not a fragment checksum.
Every page/chunk names `observation_sha256`. Carry it in later details calls;
a changed observation refuses continuation and requires restarting the field.
Only `unresolved` observes the sources of open items. A page sequence of
objective, constraints, next or structure begun on a version that also hashed
those sources restarts from 0 after an upgrade when the task has such items.
Even without that request guard, consumers must not join differing observations
or item digests. No new state is stored. The first-screen budget (8,192 bytes of view text)
is a separate limit and is reported separately.
<!-- check: tests/acceptance/checkpoint-items.sh :: oversize_item_blocks_page -->
<!-- check: tests/acceptance/checkpoint-items.sh :: retry_with_needed_budget_reads_whole -->
<!-- check: tests/acceptance/checkpoint-items.sh :: chunks_reassemble_exactly -->
<!-- check: tests/acceptance/checkpoint-items.sh :: large_chunks_preserve_review_and_source -->
<!-- check: tests/acceptance/checkpoint-items.sh :: large_chunk_digest_and_budget -->
<!-- check: tests/acceptance/checkpoint-items.sh :: changed_observation_refuses_chunk_continuation -->
<!-- check: tests/acceptance/checkpoint-items.sh :: changed_observation_refuses_page_continuation -->

Each item carries `ref` = `{task, capsule_sha256, field, position}` (plus
`relation_id` for structure). It names a place in that one capsule only; it is
not a lifetime identity across versions. `memory_save` `unresolved_done` may
name an obligation by `ref` instead of `index`. The reference is resolved
against the exact parent the save composes from, in the same atomic save: a
reference to another capsule is refused as `checkpoint_ref_stale` (refresh,
never re-mapped onto a newer list), to another task as
`checkpoint_ref_task_mismatch`, and a `text_sha256` or `index` that does not
match the item as `checkpoint_ref_mismatch`. A refusal writes nothing.
Evidence is still required. Duplicate texts keep distinct references. The
model-facing schema declares the reference, including a nullable default task.
<!-- check: tests/acceptance/checkpoint-items.sh :: ref_exposed_in_tool_schema -->
<!-- check: tests/acceptance/checkpoint-items.sh :: ref_closes_exact_item -->
<!-- check: tests/acceptance/checkpoint-items.sh :: stale_ref_refused -->
<!-- check: tests/acceptance/checkpoint-items.sh :: foreign_task_ref_refused -->
<!-- check: tests/acceptance/checkpoint-items.sh :: mismatched_ref_refused -->
<!-- check: tests/acceptance/checkpoint-items.sh :: ref_close_needs_evidence -->

The compact projection (see Model-facing detail) passes field details and item pages unchanged; it
never compacts them as a first screen.
<!-- check: tests/acceptance/checkpoint-items.sh :: compact_host_gets_items -->
<!-- check: tests/acceptance/checkpoint-items.sh :: compact_host_gets_stage_detail -->

- `cord-memory://workspaces` — `memory ls` JSON
- `cord-memory://workspace<abs-path>/projection` — the session-start Markdown
- `cord-memory://workspace<abs-path>/capsule` — verified current capsule bytes

The projection URI takes no query. The capsule URI accepts an optional
`?work_id=<id>&capsule_sha256=<digest>` (the digest is required whenever a
query is given), as the over-budget start reply supplies. Otherwise use the tools with `work_id` for a selected
explicit task.

## Not in v0

HTTP transport, prompts, subscriptions and sampling. Protected actions
(`effect write`, `workspace setup`) and their CLI entrypoints are not provided.
<!-- check: tests/eval/standalone_pack.py -->

## Test

`tests/acceptance/p3-mcp-server.sh`: three-tool surface, save/merge, workflow
feedback, resources and argument/protocol errors. Explicit selection and
process binding have the separate acceptance anchors above.

## `memory_start` history query

`memory_start` takes an optional `history` object `{kind?, grep?, last?, max_bytes?, cursor?}`
(`kind` ∈ prompt | verification | save | refusal; `grep` case-insensitive
text; `last` default 20). With it, the call returns this work's earlier
record verbatim instead of starting — the same result as
`cord-plg --json memory history`. No fourth tool. An unknown kind is a tool
error. <!-- check: tests/acceptance/f4-history.sh :: mcp_history_returns_prompts -->

History is paged within a default 4,096-byte complete tool-result budget. The
budget counts both text and `structuredContent`; explicit `max_bytes` is
2,048–16,384. Continue `page.next_cursor` with the same selection. Whole records
retain their original fields; oversized records use lossless JSON fragments.
See [history reading](../history.md) for reconstruction, snapshot validity and
the distinction between stored truncation and page boundaries.

`unlinked: true` (with `kind: prompt` only; CLI `--unlinked`) keeps the prompts
the decision frame counts as having no source link — the same
`(session, sha256)` classification over the same task window, so its `matched`
equals the frame's count. It is still bounded by `last` (default 20) and paged
by the cursor; the frame line names `last` equal to its count. The decision
frame line keeps the prompt count, the total and its limitation (a link says
nothing about registration) and names this read rather than listing every
prompt's session (an unbounded list). Stored truncation
of a prompt's text stays marked. The history window collects the source claims
needed by this filter in its existing ledger read, without turning ordinary
history into report generation. Changed membership invalidates an in-progress
page snapshot. `relation` and `unlinked` are mutually exclusive (CLI and MCP);
the relation route must not silently discard the filter.
<!-- check: tests/acceptance/first-screen-3a.sh :: prompt_count_is_per_prompt -->
<!-- check: tests/acceptance/first-screen-3a.sh :: history_unlinked_recovers_exact_set -->
<!-- check: tests/acceptance/first-screen-3a.sh :: default_last_is_not_the_whole_set -->
<!-- check: tests/acceptance/first-screen-3a.sh :: unlinked_requires_prompt -->
<!-- check: tests/acceptance/first-screen-3a.sh :: linking_one_moves_only_that_identity -->
<!-- check: tests/acceptance/first-screen-3a.sh :: frame_line_bounded_with_read -->
<!-- check: tests/acceptance/first-screen-3a.sh :: unlinked_cursor_rejects_other_filter -->
<!-- check: tests/acceptance/first-screen-3a.sh :: mcp_unlinked_pages_keep_exact_multiset -->
<!-- check: tests/acceptance/first-screen-3a.sh :: relation_alone_keeps_history -->
<!-- check: tests/acceptance/first-screen-3a.sh :: explicit_unlinked_task_isolation_and_duplicates -->
<!-- check: tests/acceptance/first-screen-3a.sh :: default_unlinked_excludes_explicit_prompts -->


### Portable user report delivery

MCP initialization selects the report instruction for the **current host**.
Only `CORD_PLG_HOST=claude-code` with vcord's MessageDisplay registration may
promise marker expansion; that host is told to end the reply with the
`Cord report:` line at delivery points. A Claude settings file does not grant
that capability to Codex or an unspecified host; every other host is told to
call `memory_save{report: true}` at a delivery point and append the returned
`text` verbatim, unfolded. Both instructions say that ordinary turns carry no
report. `report` is an optional save parameter (default false), the same in
the tool schema, the full and the compact reply; no new tool or additional
model request is introduced; fork/join operation receipts are not report
delivery.

An ordinary successful `memory_save` reply carries `user_report` with
`report_status: not_requested`, the saved capsule digest, `last_provided`
(the previous provision's report id, time and channel in this connection, or
null) and `query` (how to request a report); it carries no text and **no
digest of a text that was not generated**. All other structured facts of the
reply — result, attribution, refusal reasons, `installation`, reconnect
requirements — are unchanged. With `report: true` the save is also a request:
the reply carries `schema: cord-user-report/v1`, workspace, work_id (null for
default work), saved capsule digest, the whole `text`, `text_sha256` (the
report id), `scope`, `display: unconfirmed`, `delivery: provided_to_agent`,
`connection_id` and `retrieve` (the retrieval command); full and compact
return the same whole text, measured in UTF-8 bytes and not cut to any
history-page budget. A refused save never claims provision. If the report
cannot be generated, or the selected snapshot changed after the save,
`user_report.report_status` is `unavailable` with the reason; the successful
save is not undone. Reports and evidence/decision views reuse one task report
read, and a save that requests no report does not render the user report;
decision checks (workflow, completion, requirement backing) run as before.
<!-- check: tests/acceptance/turn-report-display.sh :: refused_save_does_not_claim_report_delivery -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: default_save_has_no_current_report_digest -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: mcp_save_default_keeps_facts -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: save_with_report_advances_provided_range -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: explicit_report_compact_preserves_large_body -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: report_build_failure_preserves_saved_receipt -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: completion_checks_survive_report_suppression -->
<!-- check: tests/acceptance/turn-report-display.sh :: mcp_instructions_no_longer_demand_marker -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: reconnect_starts_new_provided_range_and_says_so -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: mcp_range_retains_progress_from_earlier_save -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: mcp_connection_keeps_default_tasks_separate -->

The MCP connection journal stores references to successful saves, including
ordinary saves that did not request a report. Its consumer scope includes the
canonical task identity, so default tasks in different workspaces or generations
do not consume each other's range. The requested report uses those frozen save
references for progress and obligation changes. Connection-range execution
coverage remains unknown; the separately labelled latest check is task-wide
state, not a count invented from the connection's save journal.
The report scope journal is not an execution session: it contributes no session
count, wall time, killed-session recovery or automatic checkpoint folding. It
remains readable for exact report retrieval.
<!-- check: tests/acceptance/explicit-task-selection.py :: native_source_counts_are_task_scoped -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: report_scope_is_not_recovered_as_host_session -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: mcp_range_retains_progress_from_earlier_save -->


Display and MCP use the same user-report renderer. Explicit progress in this connection's
successful saves within the frozen provided range can be labelled current;
without a host-session execution observation MCP does not invent per-turn counts. Compact keeps a requested
report's text intact. The check that compact replies are smaller than full
ones leaves out this report, as it leaves out the first-screen text. This is additional model-visible text on hosts without marker
expansion (the `memory_save{report: true}` route) only when
requested, not a claim of free delivery or lower task costs.

Where Stop receives final reply text that contains a whole current-task report
whose digest matches a provision, that is recorded as channel `assistant`
(an observation of the reply, still not a display confirmation). A heading
alone is not evidence. MessageDisplay's configured timeout is 30 seconds; a
display that did not happen is not reported again by Stop. Neither report
path grants completion or weakens workflow checks.
<!-- check: tests/acceptance/turn-report-display.sh :: unknown_host_with_claude_settings_uses_body -->
<!-- check: tests/acceptance/turn-report-display.sh :: copied_body_is_not_notified_again -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: portable_report_bytes_bounded_for_small_task -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_generation_trace_positive_control -->

<!-- check: tests/acceptance/turn-report-display.sh :: notice_instances_do_not_oscillate -->
<!-- check: tests/acceptance/turn-report-display.sh :: recovered_save_not_reported_as_unsaved -->

<!-- check: tests/acceptance/turn-report-display.sh :: record_failure_does_not_advance_cursor -->
<!-- check: tests/acceptance/turn-report-display.sh :: record_failure_retry_uses_previous_provision -->


### Report query reuse and bounded display reads

A report query reads the workspace session list once and derives attributed
execution and unassigned observations from the same strict source reads. Its
ledger pass supplies checkpoints, obligation sources, interpretations and
backings together. All task, freshness and evidence decisions remain active
when the user did not request report text. No persistent cache or new state
owner is introduced. Source failures must not become an empty report.
<!-- check: tests/acceptance/turn-report-display.sh :: report_query_one_scan_and_one_ledger -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_query_error_visible_no_provision -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_query_recovers_same_message -->

MessageDisplay waits at most 15 seconds for its fact-query worker. That worker
can read and rebuild existing derived caches but cannot record a provision,
render user output or advance report scope. Only a successful result received
by the callback can be provided. Failure or timeout replaces the marker with
an unavailable/retry explanation, with no new report id or provided range.
The native hook process exits after its reply; this is not a background-job
protocol. Admission/binding before the query and recording after it are outside
this bound. It is not a guarantee of whole-hook latency or host display.
<!-- check: tests/acceptance/turn-report-display.sh :: report_query_timeout_visible_no_provision -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_timeout_no_late_provision -->

Query failures append a `notice` with notice_id `report_generation_failed`,
the reason, task attribution, turn/message identity and channel `display`.
They never contain a report id, retrieval command or provision scope. One
task/turn/message counts once, even if retries change the error. Without a
message id, deduplication is limited to the observed turn/index/content.
The existing session journal owns deduplication; no second notification state
is introduced. Failure recording occurs after the query wait; it is outside
the 15-second read budget. An append error leaves the unavailable explanation
visible, adds a recording-unavailable note, and does not fail the hook.
A later successful report counts failed messages in this session's covered
range, including those subsequently recovered; this is neither a global
failure total nor a claim that all those messages are still failing. A notice
does not consume report scope or prevent the same message from later providing
a report. Ordinary saves and replies do not generate these notices.
<!-- check: tests/acceptance/turn-report-display.sh :: report_failure_notice_names_source_and_message -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_failure_redisplay_records_once -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_failure_record_error_stays_visible -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_failure_count_survives_recovery -->
<!-- check: tests/acceptance/turn-report-display.sh :: ordinary_save_has_no_report_failure_notice -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_timeout_notice_no_scope -->
<!-- check: tests/acceptance/turn-report-display.sh :: report_timeout_retry_provides_with_failure_count -->

<!-- check: tests/acceptance/turn-report-display.sh :: report_redisplay_keeps_original_language -->

Experience export uses the same complete fact window as a report, including
backing declarations. History-only queries retain their separate read contract
and must not supply an incomplete report window.
<!-- check: tests/acceptance/p3-mcp-server.sh :: export_and_report_keep_same_backing_facts -->

A recovery `memory_start` that names the session's bound default task (see
Upgrade during a connection) remains an explicit task choice after storage
normalization. It must conflict with a different CLI selection or tool task;
normalization cannot produce an attributed event with one task's canonical ID
and another task's storage selection. Ended or replaced generations remain refused.
<!-- check: tests/acceptance/hook-task-binding.sh :: tool_alias_conflicts_with_cli_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: event_alias_conflicts_with_cli_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: default_alias_conflicts_with_tool_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: matching_explicit_selections_still_belong_to_the_explicit_task -->
<!-- check: tests/acceptance/hook-task-binding.sh :: conflicting_recovery_does_not_rebind_the_session -->
<!-- check: tests/acceptance/hook-task-binding.sh :: recovery_alias_cannot_follow_a_replaced_default -->
<!-- check: tests/acceptance/hook-task-binding.sh :: recovery_alias_cannot_reopen_a_closed_default -->

## Local long-running verification

Local `submit/query/cancel` follows [local-verification-v1](local-verification-v1.md).
Submission requires a stable request id and a stored task; query/cancel use the
returned execution id, canonical task and workspace. They never run a command
or switch the connection's selected task. A control receipt without a terminal
native observation is not verification evidence. Full and compact retain the
same continuation locator. The ordinary wait operation remains synchronous.
<!-- check: tests/acceptance/local-verification.sh -->

## One-time report language

A request for the current report alone uses `memory_save` with `report: true` and optional task, workspace and language selectors. It returns the current capsule digest and records provision in the connection's session. Task history and workflow phase stay unchanged. Omit `report_language` unless the user explicitly requests a report language in this turn.

When the user asks for one report in a specific language, the agent requests `memory_save` with `report: true` and `report_language: "en"` or `"zh"`, then returns `user_report.text` directly, including on hosts with MessageDisplay. A bare `Cord report:` line uses the stored report-language setting or the conversation signal. A one-time choice leaves the setting unchanged. An unsupported language or an override without `report: true` is rejected before saving.
