# Timing diagnostic v0

Status: candidate (behind a flag, off by default). It records where a
native call spends its time, by named spans, for engineering and measurement.
It is a diagnostic, not a product feature: nothing a user has to configure, no
resident collector, no second ledger.

## Off by default

The diagnostic is on only when `CORD_PLG_TIMING=1` is in the environment at
process start. While off, opening a span reads no clock, allocates nothing and
formats nothing: one atomic load decides. Its residual cost is reported by
measurement, never promised to be zero.
<!-- check: tests/acceptance/timing-flag.sh :: off_has_no_stderr -->

## On: one line per invocation, on stderr

While on, a native invocation admitted by argument parsing (except the MCP
server and `--version`) attempts one JSON line to stderr when execute returns,
and the MCP server writes one per tool call (the server process itself emits no
summary). Argument parsing and pre-execute exits have no trace; process kill
may leave no completed trace. The line carries `schema` (`cord-plg-timing/v1`), a `context` that
names only the command and mode or the tool name, `complete` (false when a span
was still open or the call failed), `total_us`, the `spans` (id, parent, static
name, start offset and duration in microseconds, and the exclusive time with
children subtracted), and whether the trace was `truncated` at 1,024 spans.
`complete` means the measured span scope closed AND the business call succeeded
(native exit code zero / MCP result neither isError nor a fail/failed receipt); it is not only Rust Result::Ok.
A truncated trace still has explicit `truncated`/`dropped_spans` fields: it must
not be interpreted as complete coverage of the work.
Span names are static strings; no prompt, command text, argument, evidence text
or private path is ever recorded. A trace that could not be completed says so;
it is never guessed.
<!-- check: tests/acceptance/timing-flag.sh :: on_has_exactly_one_line_per_native_call -->
<!-- check: tests/acceptance/timing-flag.sh :: on_lines_are_versioned_json -->
<!-- check: tests/acceptance/timing-flag.sh :: nesting_and_exclusive_time_are_consistent -->
<!-- check: tests/acceptance/timing-flag.sh :: spans_have_no_private_paths_or_text -->
<!-- check: tests/acceptance/timing-flag.sh :: mcp_call_is_one_line_named_by_tool -->

## The product is unchanged either way

With the diagnostic on or off, the same inputs on the same state must produce
the same stdout, the same exit code and the same records: ledger rows, session
events, hook state and saved capsules, compared as structure and content with
clock values and digests set aside (two runs differ in time by nature). The
diagnostic never changes a reply, a save, a receipt or a qualification.
Stderr writes are best effort, never panic or replace the business exit/result.
This does not promise nonblocking stderr: the measurement caller must drain it.
Context formatting is lazy; OFF must not construct diagnostic strings.
<!-- check: tests/acceptance/fixtures/timing-negative.py :: broken_stderr_preserves_ -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: trace_outcome_ -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: mcp_three_tools_and_broken_pipe_ -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: mcp_failure_trace_ -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: mcp_responses_equivalent_ -->

## Subprocess accounting

MCP `mcp.subprocess` covers spawn, execution, pipe draining and wait. Its wall
time already contributes to the parent; child durations must NOT be added to it.
Each tool-call line has `children` entries with the enclosing `wait_span`,
`exit_code`, `status` and a bounded native `trace`. If the wait span itself
was dropped at the span limit, `wait_span` is null, never an ancestor id. Child offsets use the child's
own origin, never the parent's clock. Only known static span/command names and
schema fields are accepted. Diagnostic lines are removed from business stderr,
including invalid/over-budget diagnostics; ordinary stderr remains unchanged.
No nested grandchildren or arbitrary stderr content is copied into the trace.
A child is `present`, `missing` (including kill before emit), `invalid`, or
`over_budget`; absent data is not zero time. Spawn failure records exit 127;
timeout records 124. At most 16 child entries / 256 KiB of serialized child
entries are retained per tool call; `children_dropped` counts omitted entries.
Each native trace still has at most 1,024 spans. Dropped child spans remain in
parent residual, which is unexpanded work, not proof of parent-only work.
<!-- check: tests/acceptance/fixtures/timing-negative.py :: mcp_child_trace_visible_ -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: diagnostics_never_enter_tool_body_ -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: exclusive_arithmetic_across_processes -->
<!-- check: tests/acceptance/fixtures/timing-negative.py :: missing_child_trace_is_not_zero -->
<!-- check: tests/acceptance/timing-flag.sh :: exit_codes_identical -->
<!-- check: tests/acceptance/timing-flag.sh :: stdout_identical_every_call -->
<!-- check: tests/acceptance/timing-flag.sh :: records_identical -->

## Segments named in this version

Named spans include `native.execute` (the whole command), `git.scope_fast` /
`git.observe_scope`,
`session.ensure_store` / `session.record` / `session.read` /
`session.sessions_for` / `session.read_for_feedback`, `hook_state.load` /
`hook_state.save`, `store.read_selected` / `store.parent_finished` /
`store.recent_selections` / `store.other_work_snapshots`, `ledger.append`,
`verification.resolve`, `experience.session_cost` / `experience.trajectory`,
`start.run`, `render.first_screen` / `render.unverified` /
`render.user_report`, `report.build` / `report.build_value` /
`report.unassigned_scan` / `report.history` / `report.ledger_times` /
`report.lineage` / `report.identity` / `report.wait`,
`hook.session_start` / `hook.user_prompt` / `hook.post_tool` / `hook.stop` /
`hook.pre_compact` / `hook.structure_delivery` / `hook.turn_counts`,
`save.merge` / `save.auto` / `save.hook` / `save.publish`,
`prepare.save_ordinary` / `prepare.save_declared`, `structure.recover_bases`,
`mcp.tools_call`, `mcp.subprocess`. Spans sit at phase and loop level, not per
event: a per-event span floods the 1,024-span cap and hides the phase. Time outside these spans is the parent's
exclusive time only when inside that parent scope (unexpanded work); it is
reported as such, not attributed by elimination. Process creation and the
exec by `cord-plg-bootstrap` (the launcher that verifies and starts the
native binary) and argument parsing happen before `native.execute` and need
an outer clock. MCP response serialization/flush follows `mcp.tools_call`, so
client-visible latency needs the outer request/response timer. Refusal handling
after execute returns is also outside that root; do not call it whole-process time.
<!-- check: tests/acceptance/timing-flag.sh :: start_json_names_the_segments -->
<!-- check: tests/acceptance/timing-flag.sh :: start_agent_renders_through_a_span -->
<!-- check: tests/acceptance/timing-flag.sh :: post_tool_names_its_segments -->

Limits: a single-writer trace shows no lock contention; durations are wall
clock on one thread; stderr must be consumed by the caller (a blocked pipe
would appear as business time). What the numbers mean for caching decisions is
left to separate measurements, not to this diagnostic.
<!-- waiver: measurement conditions (single writer, one thread, stderr consumption), not product behaviour this contract judges -->

## Bench measurement qualification

The bench measurement runner (not part of the public source) consumes this
diagnostic; it does not infer
success from process exit alone. CLI JSON and MCP `structuredContent.result`
are checked, including JSON-RPC errors and `isError`. Successful response with
missing/incomplete/truncated trace is inconclusive; failures never enter the
successful latency distribution. The run exits nonzero if a requested sample
is not qualified. Requests, stdout, stderr, full traces, initialization and
preparation responses are kept locally as private diagnostic evidence,
including for timed-out runs.
<!-- check: tests/acceptance/test_timing_measure.py :: test_business_failure_even_when_process_exits_zero -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_success_response_without_trace_is_inconclusive -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_trace_loss_truncation_and_open_spans_are_not_pass -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_timeout_keeps_partial_stderr_and_does_not_pass -->

The snapshot inventories every regular file and directory, with modes and
content hashes (including session metadata/events and capsules). Source before
and after copy must equal the unmodified copy. Links and special files are
rejected before chmod or reference rewriting; output must be disjoint from the
source. This is a quiescent-copy check, not an atomic snapshot or protection
against a hostile concurrent writer. The baseline is readonly and checked
again after the run. Relocated non-content-addressed references have a change
manifest; capsule bytes are never rewritten to bypass validation. A relocated
original task may refuse. `save_success_seeded` and `mcp_save_success_seeded`
prepare a new explicit task via public calls on the copy's historical load;
they do not represent the original task's lineage or evidence. Real workspace
code is observed, not edited. Run with a quiescent source and no concurrent
writer to the measurement copies.
<!-- check: tests/acceptance/test_timing_measure.py :: test_snapshot_tracks_events_capsules_and_empty_dirs -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_copy_corruption_is_not_a_snapshot -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_source_mutation_during_copy_is_rejected -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_symlink_rejected_before_chmod_or_rewrite -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_overlap_rejected -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_relocation_preserves_capsule_bytes_and_source -->

MCP startup-to-initialize, initialized request-to-matching-response, and full
process lifecycle are separate clocks. Save/verify select the task first on
the same connection, outside the target timer. Verify's `true` command only
measures the transport/verification path, not a representative test workload.
Hook post-tool samples first admit a session through SessionStart outside their
timer. Preparation is retained. Repeated spans are summed within each request
before quantiles, never pooled as separate request samples. Inclusive parent,
child and cross-process times overlap and must not be added as savings. Page
cache, memory and IO are uncontrolled; load is descriptive, not isolation.
<!-- check: tests/acceptance/test_timing_measure.py :: test_initialized_timer_excludes_startup_and_keeps_raw -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_per_request_sum_and_failed_samples_not_pooled -->
<!-- check: tests/acceptance/test_timing_measure.py :: test_runner_real_cli_mcp_and_refusal_preserve_sources -->


The synchronous MessageDisplay hook (which replaces a `Cord report:` line with
the report on screen) runs its read-only fact query in a worker with a
separate clock. Its completed trace is attached beneath `report.wait`; do not sum it
with the parent wait. A timeout has no completed child trace, so its residual
is unknown work, never a zero-time successful query.
<!-- check: tests/acceptance/turn-report-display.sh :: report_query_one_scan_and_one_ledger -->

Each measured side of a comparison must specify `--entry-root` (and
`--compare-entry-root` for the side it is compared with), containing the corresponding `bin/` (including `bin/policies/`). The runner
inventories and copies those entry files onto the isolated state copy before
staging that side's native binary and bootstrap; source sessions/capsules are not imported from
the entry root. A binary digest alone does not prove entry/source compatibility.
The per-sample entry inventory is retained with the raw outputs. Supplying a
matching built package remains the caller's responsibility.
<!-- check: tests/acceptance/test_timing_measure.py :: test_full_entry_replaces_old_cli_without_importing_state -->


### Query work counters

The optional bounded `counters` object contains only fixed names and unsigned
counts: `capsule.query_reads`, `capsule.query_bytes`, `capsule.query_hashes`,
`capsule.query_parses`, `capsule.query_hits`, and `capsule.edge_checks`. Query
counts cover the task-history reader, not the prior selection read or all
filesystem activity. A parse count is a stored-node decode invocation (a v2 capsule may
also be parsed in its upgraded representation). Edge checks are counted separately,
not skipped on node reuse. Attempts are not proof of validation success. Counts
reset with each trace and survive the validated child-trace projection; no
digest, filename or user text is accepted as a counter name. OFF collects none.
The `start.earlier_heads` span separates prior-head inspection from start's
exclusive residual. Counts complement, never replace, end-to-end measurements.
<!-- check: tests/acceptance/report-chain.sh :: chain_nodes_read_hashed_and_decoded_once -->

Ledger-view diagnostics add `ledger.source_lock` and `ledger.view_lock` (nonblocking flock attempts),
`ledger.coverage_read`, `ledger.coverage_update` and fixed counters
`ledger.source_bytes`, `ledger.source_rows`, `ledger.view_buckets`,
`ledger.view_bucket_writes`, `ledger.view_publish_failures`,
`ledger.view_publish_skipped`, `ledger.coverage_skipped`,
`ledger.view_busy_fallbacks`. They contain no
source text or paths. A warm ledger fold does not imply the complete report
avoided other source reads.
<!-- check: tests/acceptance/report-ledger-projection.sh :: managed_save_tail_does_not_reparse_full_source -->

`capsule.query_rotation_hashes` counts content-comparison digests inside the
query reader, separate from original capsule-byte hashes. A zero is emitted
when that reader is entered but no rotation comparison is needed. This does not
count eager header digests in the prior selection read and does not imply zero
hashing, no filesystem reads, or any latency guarantee.
<!-- check: tests/acceptance/report-chain.sh :: ordinary_chain_has_no_rotation_content_hashes -->
<!-- check: tests/acceptance/report-chain.sh :: rotation_hashes_only_its_two_nodes -->

Session diagnostics separate original bytes (`session.events_bytes`,
`session.validation_bytes`) from derived bytes (`session.contribution_bytes`),
and count enumerated directories, metadata reads, workspace catalog rows/buckets,
source-stat checks, task-event classification-cache misses, cache hits/rebuilds
and publication failures. `session.events_classified` counts only the report
classification-cache path; it does not claim all `derive.classify` calls elsewhere
are absent (for example, detailed unassigned-entry construction).
Counts are work performed, not successful audit claims; failed calls retain them.
Scale tests cover 1,000/2,000 closed sessions concentrated in one workspace
and spread across workspaces. They gate operation counts rather than wall time.
<!-- check: tests/acceptance/session-contributions.sh -->


### Session query work counters

With timing enabled, `session.cache_read_calls` counts attempted derived-cache
reads (including absent or refused files), `session.cache_bytes` counts bytes
returned by completed cache reads, and `session.cache_decodes` counts JSON
decode attempts. Failed partial reads are not included in `cache_bytes`; this
is not total filesystem I/O. These differ from the conservative input-budget
reservations (`session.query_reserved_bytes`). `session.validation_calls` counts validation attempts of session
event journals (the append-only event files);
`session.validation_hits` counts reuse of matching journal stamps. A validation
hit is not a new bytewise audit.
<!-- check: tests/acceptance/fixtures/session_query_trace.py :: cache_io_and_decoding_are_separate_counts -->

`session.catalog_query_calls`, `session.catalog_load_calls`,
`session.catalog_scan_calls`, `session.report_input_calls` and
`session.contribution_read_calls` expose the corresponding reader invocations,
including nested retries. `catalog_query_calls` counts entries into the
per-mode session query; a standalone first-screen summary may call `load` directly and is
counted by `catalog_load_calls`, not `catalog_query_calls`. Existing row,
source-stat, byte and rebuild counters
expose the work inside them. Counts do not deduplicate retries, authorize
results, or establish latency. All names are fixed; no path or user content is
added. Timing remains default-off and does not change query output or source
validation. A damaged member session of the workspace still forces strict recovery or an
explicit incomplete result.
<!-- check: tests/acceptance/fixtures/session_query_trace.py :: timing_does_not_change_report -->
<!-- check: tests/acceptance/fixtures/session_query_trace.py :: damaged_member_is_not_cached_success -->

The query-trace fixture defaults to a small concentrated workspace. Its optional
1000/2000-session and distributed variants use the same assertions and retain
per-call stdout, stderr and observations when `CORD_QUERY_TRACE_RETAIN=1`. These
are shell-CLI observations, not MCP or host-hook latency evidence, and they do
not vary capsule-chain length. Missing measurements remain unmeasured.
