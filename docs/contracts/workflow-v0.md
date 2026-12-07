# Workflow v0 — native phase decisions

A workflow spec names the phases of a kind of work and, as data, what must
hold to leave one phase and enter the next. The native runtime adjudicates
requested transitions during save; the caller supplies changed fields and a
phase request. A workspace that never selects a workflow keeps its ordinary
save behavior. <!-- check: tests/acceptance/p3c-workflow-v0.sh -->

## Shape

- Spec: `bin/workflows/<id>.json` with each `/` in the id written as `-` (e.g.
  `coding-v0.json`), `kind: cord-workflow-spec`,
  `phases: [{name, exit?, enter?, terminal?}]`. Exit keywords: `known[]`,
  `known_nonempty[]`, `evidence_min`, `touched_min`,
  `closed_with_evidence: true | {"since": "<phase>"}`. Enter keyword:
  `unresolved_empty_or_carry_over`. Both exit and enter may declare
  `required_verifications`. The default bundled spec is `coding/v0`
  (frame → plan → execute → verify → finish).
  <!-- check: tests/acceptance/workflow-required-verifications.py -->
- Selection: `<workspace>/cord-workflow.json` `{"spec": "…"}`, else `coding/v0`;
  a CLI fields save that starts a workflow may name one with top-level
  `workflow_spec` (with `phase`; a running workflow keeps its spec —
  `workflow_spec_mismatch`). The retired `loop/v0` spec is unavailable.
  <!-- check: tests/acceptance/p3c-workflow-v0.sh -->
- Request: the fields JSON on stdin may carry top-level `phase` and
  `carry_over: true`; CLI `memory save --phase <name> [--carry-over]` folds
  them in (plain-text summaries cannot carry a phase:
  `workflow_phase_needs_fields`); MCP `memory_save` takes `phase` /
  `carry_over`. CLI `workflow show` and MCP `memory_start` report the selected
  workflow; there is no MCP `workflow_show` tool.
  <!-- check: tests/acceptance/p3-mcp-server.sh :: retired_wf_show_refused -->
  <!-- check: tests/acceptance/p3c-workflow-v0.sh :: cli_workflow_show_json -->
- State: capsule v3 key `workflow: {spec, phase, entered_head, carry_over?,
  history[]}`; `history` entries `{left, from, unresolved[], evidence}` snapshot
  the transitioning save so `closed_with_evidence since plan` judges against
  the plan, not the last save.
- Result: `checkpoint_create` JSON carries workflow feedback including `phase`,
  `requested`, `refused`, `blocking[]`, `can_advance_to[]` and `terminal`.
  `current_completion` is the native read-only eligibility projection;
  an eligible task is not closed until the accepted completion is published.
  <!-- check: tests/acceptance/save-current-eligibility.py -->

## Rules

1. **A refused phase can still be saved.** For an otherwise valid save, a
   blocked, skipped, unknown or invalid-spec phase request reports `refused`
   and `blocking[]`, without advancing that phase. This does not promise that
   every save succeeds: invalid fields, missing closure evidence, identity
   conflicts or a closed explicit task can prevent publication.
2. **Forward by exactly one phase** needs the current phase's `exit` and the
   next phase's `enter`. **Backward by any number** is re-planning, allowed
   for an otherwise admitted save. **Skipping is refused.**
3. **No request and no inherited workflow → no key.** With an inherited
   workflow, a save without `phase` keeps the phase.
4. **Phase advancement is decided by the native runtime**;
   `touched_min` counts the tool-computed `touched_files`.
5. Ledger: checkpoint records carry `workflow.{spec,phase}` and
   `delta.phase_from / phase_to`; projections carry `workflow.{spec,phase}`.
<!-- check: tests/acceptance/p3c-workflow-v0.sh -->
<!-- check: tests/acceptance/save-refusal.py :: test_full_merge_nested_and_privacy -->
<!-- check: tests/acceptance/process-task-binding.py -->
<!-- check: tests/acceptance/workflow-close.sh :: explicit_closed_cannot_silently_start_new_line -->

## Projection and closure

```
- workflow: coding/v0 · phase verify (entered at 4dd0e1b) · next: finish
- to leave verify: 2_obligation(s)_closed_since_plan_without_evidence
```
An accepted terminal transition closes the capsule. For the default task,
its next read is `ready mode=fresh` with the finished work and carried-over
obligations retained; a later save without a phase starts independent work.
An explicit `work_id` instead reads `mode=closed`, and an ordinary save is
refused with `work_closed`. An explicit backward phase can reopen that same
task; use `new_task` for a different task. Carry-over is a handoff, not a claim
of objective success. See `lifecycle-v0.md`.
<!-- check: tests/acceptance/e17-close-retention.sh -->
<!-- check: tests/acceptance/workflow-close.sh -->

## Test

`tests/acceptance/p3c-workflow-v0.sh`: legal chain, skip saved without advance,
blocked transitions, inheritance, carry-over, no-phase compatibility and bad
specs. Further acceptance suites cover save admission and explicit-task
closure.
