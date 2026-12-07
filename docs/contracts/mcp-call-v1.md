# MCP call entry and connection state — v1

`cord-plg-native … mcp-call` answers one MCP request per process. It is an
internal automation entry: its callers are the thin forwarding layer that
`cord-plg mcp` runs (a long-lived process that keeps the connection
while every call runs the currently installed native binary,
`cord-plg-native`) and the acceptance suite
`tests/acceptance/mcp-call.sh`. It is not a user command and the shell CLI
does not dispatch it.

## One implementation

- `initialize`, `tools/call`, `resources/list` and `resources/read` of the
  stdio server and the `describe`, `tools_call`, `resource_list` and
  `resource_read` kinds of `mcp-call` run the same `dispatch` in `mcp.rs`.
  Neither entry has a second implementation of a tool, a resource or the
  server description; the JSON-RPC framing stays with the stdio server and
  the envelope transport with the call entry. The contract a `describe`
  snapshots must equal what the in-process server returns for `initialize`
  and `tools/list`.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: in_process_server_shares_the_instructions -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: in_process_server_shares_the_tool_catalog -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: resources_are_served_by_the_call_entry -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: a_resource_is_read_by_the_call_entry -->

## Envelope (`cord-mcp-call/v1`)

One JSON object on stdin: `schema`, `call_id` (1–128 bytes, no control
characters), `kind`, `params` (the MCP params of that request), optional
`context.workspace` (the workspace tool calls default to; otherwise the
process cwd) and optional `state` (the connection state below). The reply is
one JSON line on stdout: `schema`, `call_id`, `connection_id`,
`input_state_sha256`, `admission` (`executed` or `refused`), then `result`
or `error` (the JSON-RPC error object) for an executed call, `refusal`
(`reason_class`, `detail`, `executed: false`) for a refused one, `state`
(the connection state afterwards) and `installation` (`started` as the state
named it, `current` as this process verified itself, `changed`).
<!-- check: tests/acceptance/fixtures/mcp_call.py :: describe_is_executed -->
<!-- check: tests/acceptance/fixtures/mcp_call.py :: an_unknown_resource_is_the_rpc_error -->

- A request over 1 MiB, not an object of this schema, with an unknown kind
  or a malformed `call_id`, `params`, `context.workspace` or `state` is
  refused in band as `envelope_invalid` naming the field; the exit status
  stays 0 and nothing runs. The reply limit is 16 MiB; a forwarder reads
  the child's stderr up to 1 MiB.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: unknown_kind_is_an_invalid_envelope -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: oversized_envelope_is_refused_in_band -->

## Connection state (`cord-mcp-connection/v1`)

The package a forwarder keeps between calls and sends with every request:
`connection_id`, `client_info` (`uninitialized`, `frozen_null` or `value`),
`binding` (`unbound`, `bound` with every `TaskContext` field — `work_id`,
`workspace`, `storage_work_id`, `generation`, `identity`, `anchor_digest` —
`invalid` or `unknown_after_publish`), `delivered` (at most 64 first-screen
digests, oldest dropped), `installation_started` (diagnostic only),
`snapshot` (`protocol_version`, `contract_id`, `tools_sha256`,
`instructions_sha256`) and `state_sha256`, the digest of the rest with object
keys sorted at every depth. The binding is a verifiable claim, never a display
value: `import` rebuilds it only when the store still backs every field.
<!-- check: tests/acceptance/fixtures/mcp_call.py :: binding_survives_the_repeat -->
<!-- check: tests/acceptance/fixtures/mcp_call.py :: unbacked_binding_is_refused_and_marked -->

- `describe` negotiates the protocol version, freezes the first client
  identity and returns a sealed state whose `snapshot` is the contract this
  binary serves: the canonical digest of the complete tool catalog and the
  digest of the instructions text. The reply's `connection_id` is the
  state's. A state without a negotiated snapshot admits only `describe`.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: describe_result_is_the_initialize_result -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: state_is_sealed -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: state_snapshot_names_the_contract -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: client_info_is_frozen_as_value -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: call_without_negotiated_contract_is_refused -->
- Admission first uses the existing native installation guard for all four
  kinds; an unverifiable installation refuses before state import or dispatch
  with `installation_unverifiable`, preserving the input state. No tool or
  resource runs. A changed installation likewise refuses before dispatch.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: bad_manifest_refuses_describe_before_dispatch -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: bad_manifest_refuses_resource_list_before_dispatch -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: bad_manifest_refuses_resource_read_before_dispatch -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: bad_manifest_refuses_tools_call_before_dispatch -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: bad_manifest_precedes_bound_state_admission -->
- State admission runs before business side effects, in this order: the state digest
  (`state_invalid`), the connection id (`connection_id_invalid`: `conn-` and
  16 hex digits, adopted by this process so saves, report scope and retrieval
  stay one connection across processes), the client identity, the binding
  against the store (`task_context_binding_invalid`), the delivered cache,
  then the contract (`contract_mismatch` naming `contract_id`,
  `tools_sha256`, `instructions_sha256` or `snapshot_missing`). A refused
  call executes nothing and writes nothing; an added optional input field is
  a catalog change and refuses like any other.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: tampered_state_is_refused -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: tampered_state_wrote_nothing -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: foreign_connection_id_is_refused -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: changed_contract_is_refused_before_execution -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: changed_contract_wrote_nothing -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: report_scope_is_the_connection_not_the_process -->
- A `memory_start` binds the process as the stdio server binds a connection;
  the next process imports that binding verified and runs `memory_save` on
  it with the same task context. The delivered cache crosses too: an
  unchanged first screen is not sent again by a later process.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: start_is_executed_and_binds -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: save_runs_on_the_carried_binding -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: next_process_knows_what_this_connection_delivered -->
- A bound state the store no longer backs (anchor unreadable or of another
  task or scope, ids that disagree, a generation that moved on) is refused as
  `task_context_binding_invalid` and comes back marked `invalid` with the
  previous binding kept; it is never repaired and never falls back to the
  default task. A marked state (`invalid` or `unknown_after_publish`) admits
  only a normal `memory_start` naming the retained previous identity's
  `work_id`. Recovery independently selects that same scope, storage task and
  generation; history/details/fresh/new_task cannot recover a binding. A
  marker without a retained identity stays unknown. Only a successful ready
  result clears the marker; failure preserves it.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_recovery_rejects_other_task -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_recovery_rejects_other_workspace -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_recovery_rejects_history -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_recovery_rejects_details -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_recovery_rejects_fresh -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_recovery_rejects_new_task -->
  A verify `query` or `cancel` names an execution, not a task: under a
  marked binding it is admitted unbound, the retained identity serving only
  as the claim checked against the frozen submit record, and it never clears
  the marker; a result launched under the old default keeps its task after
  a `start --fresh`.
  <!-- check: tests/acceptance/local-verification.py :: old_result_keeps_launch_task_after_fresh -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: unknown_identity_does_not_adopt_requested_task -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: known_identity_can_recover_without_workspace_argument -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: failed_recovery_keeps_marker_and_sources -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: unbacked_binding_is_refused_and_marked -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: unbacked_binding_wrote_nothing -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_state_refuses_a_start_without_a_task -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: marked_state_rebinds_through_an_explicit_start -->
- Import compares the locator with the verified capsule's workspace, resolves
  the anchor's default generation independently of the package, and checks
  primary-chain membership in the selected task. A correctly sealed package
  cannot establish those facts by itself. The generation reader can use its
  existing hot projection; missing facts use its strict bounded source walk,
  without publishing derived state during admission. Audit failures remain
  sticky. The task-chain reader stops when it reaches the anchor; import does
  not add a second store or unbounded history traversal.
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: import_rejects_workspace_identity_mismatch -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: import_rejects_self_consistent_invented_generation -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: import_rejects_other_task_anchor -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: invalid_imports_preserve_authoritative_bytes -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: import_accepts_old_anchor_after_same_task_save -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: explicit_task_binding_survives_save_and_import -->
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: replaced_default_refuses_old_binding -->
- The process verifies its own generation at start (bootstrap handoff, else
  its own bytes) exactly as the stdio server does; `installation_started` in
  the state is reported against it, never substituted for it. A panic inside
  the call is the JSON-RPC internal error and the state goes back as it was
  admitted: the call's effect is unconfirmed, not undone (unit:
  `a_panic_in_the_call_keeps_the_admitted_state` in `rust/src/mcp_call.rs`).
  <!-- check: tests/acceptance/fixtures/mcp_call.py :: installation_is_reported_per_call -->

## Forwarding layer

`cord-plg mcp` is a thin forwarding layer: the long-lived process the host
spawns keeps the stdio framing and the connection state; every `initialize`,
`tools/list`, `tools/call`, `resources/list` and `resources/read` runs the
currently installed native binary once, as `mcp-call`, launched through
the verified bootstrap of the prefix (`CORD_PLG_MCP_NATIVE` stands in for it only in a
test prefix). The layer never selects a task, writes a ledger or reads a tool
result's fields; it replaces its state only from a complete, valid reply
(schema, call id, input state digest, connection id and sealed state all
checked). A forwarded result is the native's byte for byte (its byte budgets and its
compact text equality hold); only a refusal this layer authors names itself
(`forwarded`) and the generation that answered. `CORD_PLG_MCP_MODE=inprocess`
keeps the one-process server for diagnosis. Its upgrade behavior (fallback B,
see [MCP server](mcp-server-v0.md)) is judged by
`tests/acceptance/mcp-upgrade-guard.sh`.
<!-- check: tests/acceptance/fixtures/mcp_forward.py :: forward_initialize -->
<!-- check: tests/acceptance/fixtures/mcp_forward.py :: forward_tools_list -->
<!-- check: tests/acceptance/fixtures/mcp_forward.py :: forwarded_result_is_the_natives_byte_for_byte -->
<!-- check: tests/acceptance/fixtures/mcp_forward.py :: inprocess_mode_keeps_fallback_b -->

- An upgrade of the installation under a connection does not end it: the
  next call runs the new generation on the same task binding, the delivered
  first screens and the report provision cursor continue, and two
  connections on one task never consume each other's delivered screens.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c06_upgrade_keeps_the_connection -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c06_next_call_runs_the_new_generation -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: g4_report_scope_continues_across_upgrade -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: g4_delivered_screen_survives_upgrade -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: g4_independent_connections_do_not_consume_each_other -->
- A binding the new generation no longer backs (the default task replaced)
  is refused as `task_context_binding_invalid` and never replaced by another
  task; a failed recovery keeps the marker.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c06b_replaced_default_refuses_the_old_binding -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c06b_failed_recovery_keeps_the_marker -->
- A contract the connection did not negotiate (tool catalog or instructions
  changed) is fallback B, the one-process server's refusal and recovery: a
  connection from the one verified client (`claude-code` / `2.1.309`, see
  [MCP server](mcp-server-v0.md)) closes (a bound connection first names the
  exact `memory_start` that acknowledges it), every other client stays open
  with `next: reconnect_mcp`; the refusal names the mismatch and nothing ran.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c07_contract_change_is_fallback_b -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c07_bound_connection_names_its_recovery -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c07_exact_pair_closes -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c07_unknown_client_stays_open -->
- A bootstrap rejection prevents that bootstrap from executing the native,
  but its raw JSON is not an admission proof for the forwarder. Without a
  complete successful `mcp-call` reply it reports `call_result_unconfirmed`,
  keeps the connection and state, and never claims nothing ran. The next
  independently requested call rechecks the installation.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c07b_unverifiable_bootstrap_result_is_unconfirmed -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c07b_next_call_recovers_without_reconnect -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: bootstrap_shaped_failure_did_execute -->
- A reply the layer cannot trust (timeout, no reply, not JSON, wrong call or
  state identity, over 16 MiB) is `call_result_unconfirmed`: whether the
  call ran is unknown, the state stays as it was, nothing is resent. A
  deadline follows what the child may run (120 s for requests without a
  business command, the verify `timeout_s` plus grace for verify, 600 s for
  start and save); on a deadline the child's process group is terminated,
  detached verification workers are not in it. The host's TERM or INT is
  handed once to the child's group, so the native running the call cancels
  and records exactly as the one-process server did, with a bounded time to
  reply before the group is terminated. A lost reply after a start that may
  have published a selection (`fresh`, `new_task`) marks the binding
  `unknown_after_publish`; side-effect calls are then refused until an
  explicit recovery or a new connection.
  <!-- check: tests/acceptance/runner-cancellation.py :: durable_cancel_facts -->
  <!-- check: tests/acceptance/requirements-sync.py :: transport timeout retains cancellation output and reaps verifier -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: c15_timeout_is_unconfirmed_and_not_resent -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: lost_reply_is_unconfirmed_and_not_resent -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: state_is_unchanged_after_unconfirmed_calls -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: lost_reply_after_publish_marks_binding_unknown -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: unknown_binding_pauses_side_effects -->

- Pipe input, output and error all share the deadline even after the direct
  child exits. Overflow or pipe failure ends collection, closes descriptors
  and reaps the request group; there are no detached pipe readers/writers.
  A signal can shorten the remaining deadline, never extend it.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_stdout_held -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_stderr_held -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_stdin_blocked -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_overflow -->
- A successful exit and one complete reply (exactly result or RPC error for
  executed admission) are required before state adoption. Prefix output,
  missing/ambiguous payloads and unsuccessful exits remain unconfirmed.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_missing_result -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_both -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_prefix -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: transport_nonzero -->
- Under an invalid binding, verify query/cancel must name the retained task
  (or omit the id). Explicit foreign/null ids and missing retained identities
  are refused. The frozen submit record still validates ownership; new submits
  remain blocked and controlling an old execution never clears the marker.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: marked_binding_refuses_foreign_query -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: marked_binding_refuses_foreign_cancel -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: foreign_cancel_did_not_change_intent -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: marked_binding_can_query_own_result -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: marked_binding_cannot_submit -->
- Forwarder diagnostic spans are request-local: successful native traces pass
  through; a failed call cannot include previous requests or idle time.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: failure_trace_contains_only_this_request -->
- Two successive upgrades and interleaved report provision preserve each
  connection's own coverage independently.
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: g4_two_upgrades_keep_report_scope -->
  <!-- check: tests/acceptance/fixtures/mcp_forward.py :: g4_two_upgrades_keep_connections_independent -->

## Known limits

`memory_start` and `memory_save` inside `mcp-call` still run the native once
more as a subprocess, as the one-process server does, so a forwarded call
costs one process spawn more than the one-process server. A grandchild that keeps the
child's pipe open after the group is terminated ends the reader at EOF or at
the bound, not before.
