# Lifecycle v0 — closed and retained

A capsule is written, then selected, then superseded; it can also be
**finished** (closed) and **archived**.

## Closed

- `memory close [--carry-over]` writes a new capsule (same fields, lineage
  `resume`) with `closed: {"head": <basis head>, "carry_over": bool}`. Open
  obligations refuse the close (`close_needs_carry_over`) unless
  `--carry-over`, which records that they travel with you.
- With a selected workflow, a close **without carry-over** must also respect
  that workflow: a nonterminal or invalid phase cannot be closed by omitting
  `phase`. The attempted checkpoint is saved with workflow refusal feedback,
  but remains open. `memory close` returns a failed close with `saved: true`;
  ordinary `memory save` still reports the successful save and refused phase.
  Advance through `memory save --phase <next phase>` under the existing rules.
  Backward re-planning and ordinary saves remain available. Explicit
  `--carry-over` and user-requested `start --fresh` retain their handoff
  behavior; carrying work over is not a claim that its objective succeeded.
  This rule does not enforce arbitrary natural-language
  constraints. It does not enable the experimental verification tiers.
- A terminal workflow phase (`finish` in every bundled spec) closes the capsule by
  itself, with the same rule (the phase machine's `enter` already asks
  `unresolved_empty_or_carry_over`).
- For the default task, `start` on a closed capsule is **`ready mode=fresh`** — nothing inherited —
  with `retained_checkpoint` pointing at it and `previous: {closed_head,
  objective, carried_over[], capsule_locator}`. The agent view shows
  "## Previous work here is finished (nothing inherited)" with the carried
  obligations ("put these in your first save"); the hook is not silent here.
- For the default task, `memory save` after a close is `lineage: independent` (new work); the closed
  capsule stays, `memory ls` marks it `closed`. Ledger origin `memory_close`.
  A save that names a workflow phase (`--phase plan`) is an explicit **reopen**:
  it continues the closed line (lineage `resume`, workflow inherited).
  <!-- check: tests/acceptance/e17-close-retention.sh -->
  <!-- check: tests/acceptance/workflow-close.sh -->
- An explicit `--work-id` retains that identity when closed. `start` reports
  `mode=closed`, and an ordinary save refuses `work_closed`; use `start
  --new-task` for another task or an explicit phase to reopen the same task.
  See [explicit task selection](explicit-task-selection-v1.md).
  <!-- check: tests/acceptance/explicit-task-selection.sh -->

## Retained / archived

- `memory prune [--keep N=10] [--dry-run]`: every capsule referenced by a
  pointer (or as a retained checkpoint) stays; per workspace the newest N
  others stay; the rest move to `workspace-checkpoints/archive/<sha>/`.
  **Nothing is deleted.** Archived capsules stay readable by `memory show
  <sha>` and `memory rollback <sha>`, and by the evaluator's replay; `memory
  ls` lists active ones only.
- Time is used only here — as storage management — never to decide validity.

Test: `tests/acceptance/e17-close-retention.sh`.
