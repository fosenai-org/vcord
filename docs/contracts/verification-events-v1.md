# Native verification observations — candidate v1

MCP `verify` records its own execution in the existing file-session journal
before returning, including when the host does not send a PostToolUse hook.
The session journal remains the only fact owner. This additive candidate is
not a task-attribution protocol or proof that every host action is mediated.

## World

A *world* is the directory a fact is recorded under: for a Git workspace, the
top level of its worktree (a command run in a subdirectory belongs to the same
world); for a dataset, its root; otherwise the directory itself, with links
resolved. Two clones, or two worktrees of one repository, are different worlds.
Verification observations and unassigned facts are kept per world, and a fact
recorded in one world is not moved into another.

## Identity and result

Each invocation receives a native `cord_mcp` source with a random observation
identity and closes with the `stopped` lifecycle kind. A fresh execution's execution
identity equals its observation identity; reuse has a new observation
identity and references the earlier execution. A legacy cache with
no original identity remains unknown rather than inventing an execution.
Actual command, exit, output digest, tier, time, timeout and duration are retained.

`receipt.recording` contains schema `cord-verification/v1`, source `cord_mcp`,
status `recorded|failed`, observation_id, execution_id and event_ref. A reference
identifies the existing session, observation and SHA-256 of its public event.
Writing failure preserves the actual execution result and reports a separate
recording failure. The response's output tail may be shortened; it is not the
authority for the output digest. This is local provenance, not a signature
against arbitrary writers to the vcord prefix.

Git sources use the repository world; `execution_cwd` retains the actual working
directory. Non-Git sources retain their canonical world. Native sources without
an explicit task ID remain unassigned. Explicit task selection (`explicit-task-selection-v1.md`) may attribute
an observation to a registered task; workspace/time coincidence must never do so.
Native sources remain excluded from automatic task publication.
Acceptance covers Git roots and subdirectories. History/report still
require an existing observable workspace basis; recording a non-Git source alone
does not add arbitrary-directory history support.
<!-- check: tests/acceptance/verify-events.py :: subdirectory_uses_shared_world -->
<!-- check: tests/acceptance/verify-events.py :: real_host_start_cannot_sweep_native_into_task -->
<!-- check: tests/acceptance/explicit-task-selection.py :: attributed_verifications_do_not_leak_into_default -->

## Reference and cache rules

A host observation of a versioned receipt is a `verification_observation`, not
a second tool execution. The runtime checks source, world, identities, event digest
and receipt facts against the original event. Reuse additionally checks the
original execution. Missing, altered, failed or unsupported references remain
`inconclusive`; they never fall back to a legacy pass classifier.
<!-- check: tests/acceptance/verify-events.py :: _cannot_bless -->
<!-- check: tests/acceptance/verify-events.py :: late_hooks_resolve_without_second_execution -->

A new cache receipt with a recording marker must resolve before reuse. A
missing or conflicting original makes it a cache miss, causing actual execution.
The cache remains deletable and does not own history. Old receipts without a
recording marker keep the previous legacy path; observing their reuse cannot
backfill verified native provenance.
<!-- check: tests/acceptance/verify-events.py :: altered_versioned_cache_reruns_real_failure -->
<!-- check: tests/acceptance/verify-events.py :: legacy_cache_reuse_does_not_invent_execution -->

## Projections and cost

History and report expose a separate `unassigned` world block, including when
there is no saved task. Only actual execution contributes verification runs
and execution milliseconds. Reuse and host references are observations; a
repeated host delivery can remain visible without increasing execution cost.
The block does not change selected-task entries, cost or result.

Experience stays `cord-experience/v1`: native sources are independent trajectories
identified by `source.host=cord_mcp`; export has no task/capsule identity to infer.
A fresh execution is a verification step. Reuse is an observation/read step with
zero verification cost; host reference events add no tool step. This preserves
the v1 schema; export alone does not prove model benefit or training completion.

## Acceptance

`tests/acceptance/verify-events.sh` exercises actual MCP and CLI processes with
owned synthetic prefixes: missing hooks, restarts, fresh/reuse, late/duplicate
hooks, forged references, subdirectories, cache deletion/corruption, recording
failure, task publication isolation and experience/v1 compatibility. The verify,
hook, history, report and export suites cover the earlier behavior.

This contract does not turn on verification tiers.
