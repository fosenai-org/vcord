# Same-world task fork and join

This document states the fork/join task lifecycle and its acceptance targets.
Relationship-aware export, environment distribution and training
are out of scope.

## Contract and boundary

One explicit parent forks two independently selected children. Each child inherits
the parent's goal, constraints, open obligations and historical references, but
starts its workflow at its initial phase. Verification eligibility is still
computed from that child's own current work and [world](verification-events-v1.md#world); references confer no pass.

Children save through the existing entry points. Join preserves the parent's
current open obligations and imports newly open child obligations with their work
ID as provenance. A child removing an inherited item never closes it in the parent.
The parent explicitly closes its own items using the existing evidence/verification
contract. Changed child goals or constraints require an explicit decision and are
refused here, rather than classified by a semantic model. Parent field changes
since fork remain authoritative; join does not replace them with old child fields.
<!-- check: tests/acceptance/explicit-task-selection.py -->

Both CLI operations read one JSON object on stdin; `memory_save` exposes the same
object through `task_operation`. This cannot be combined with fields or phase changes.

```sh
printf '%s\n' '{"kind":"fork","expected_parent":"sha256:CURRENT_PARENT"}' |
  cord-plg --json memory fork --work-id PARENT_ID
printf '%s\n' '{"kind":"join","expected_parent":"sha256:CURRENT_PARENT","children":[{"work_id":"CHILD_ID","capsule_sha256":"sha256:CURRENT_CHILD"}]}' |
  cord-plg --json memory join --work-id PARENT_ID
```

Replace the placeholders with IDs/digests returned by `start`. Fork leaves the
parent selection and caller binding unchanged. Join publishes only one parent
selection using the existing compare-and-swap and global selection lock. Children remain
addressable. Repeating an already-consumed result changes no obligation or pointer;
a lost reply to an identical join can be queried/repeated without a second join.
A different stale parent or a moved child selection is refused. Fork intentionally
allocates a new child per request; after a lost fork reply inspect existing task
selections before making another fork. Only join claims retry idempotence.
<!-- check: tests/acceptance/explicit-task-selection.py -->

A parent can finish only after every direct child has returned (closed, including
explicit carry-over) and its current snapshot was joined. Child carry-over means
unresolved work was handed back, not that the child objective succeeded. Parent
obligations and current mandatory checks still independently block completion.
After parent closure, the child cannot publish more work under that relationship.
Ordinary saves remain available while the parent is open. Relations are rechecked
under the same publication lock; there is no child registry or second ledger.

To find the fork a task descends from, publication, join and completion read the
lineage root from the parent's cached `task-generation/v1` fact instead of walking
every ancestor under that lock. The root is used only when the fact passes its
rule, digest and audit-scope checks, the root capsule verifies and is itself a
lineage root, and its `work_id` is the task's own (or its registration's source
task). Otherwise the strict ancestor walk runs. The fact records no digest of
its parent's fact; it rests on deterministic rules, digest keys and the explicit
audit. Consequently a save does not re-verify every ancestor: an unreadable
old ancestor is reported by the report's strict read or by audit, as for the
default task, and the walk's node limit applies only when no cached fact is available.
<!-- check: tests/acceptance/fork-join-root.sh :: long_chain_save_reads_no_ancestor -->
<!-- check: tests/acceptance/fork-join-root.sh :: forged_root_of_another_task_cannot_hide_open_child -->
<!-- check: tests/acceptance/fork-join-root.sh :: live_audit_save_falls_back_to_chain -->
<!-- check: tests/acceptance/fork-join-root.sh :: audit_reports_missing_middle_ancestor -->
<!-- check: tests/acceptance/fork-join-root.sh :: failed_audit_routes_save_to_strict_walk -->
<!-- check: tests/acceptance/fork-join-root.sh :: join_reads_child_origin_from_generation -->

Repeated versions of a child do not resurrect obligations already consumed and
explicitly closed by the parent. Identical text from distinct children remains two
responsibilities. This string-based representation cannot infer a semantic reopening
of the same text: observed disappearance/reappearance is refused; reopen that
responsibility explicitly in the parent. There is no fuzzy
matching, automatic source merge, automatic evidence promotion or list truncation.
Obligation lists are bounded at 32 items; an oversized join leaves all selections intact.
<!-- check: tests/acceptance/explicit-task-selection.py -->

## Acceptance

- Canonical state: native task capsule, existing publication/CAS and workflow.
- Inputs: explicit IDs, expected parent digest and exact child digests, same world.
- Outputs: immutable fork/join edges, preserved open responsibility, current native
  completion decision, fresh-connection recovery, existing ledger/history/inventory.
- Scope exclusions: cross-world transport/trust, item-ID redesign, model judging,
  global installation and migration.
- Verification: the installed `explicit-task-selection` suite, a fault
  injected into the Rust publisher before commit, compatibility checks and an
  independent fresh fixture.

| Responsibility | Required result |
| --- | --- |
| Two forks | inheritance 2/2; parent overwritten 0 |
| Independent saves | separate identities/state 2/2; cross-write 0 |
| Conservation | six responsibilities traceable; two parent closures leave four |
| Retry/conflicts | exact retry no duplicate; no silent goal/constraint overwrite |
| Completion | actual wrong finish rejected; valid parent finish and reconnect |
| World changes | stale receipts cannot finish; overlapping source impact visible |
| Identity/material | unknown child, wrong parent, missing base refused 3/3 | <!-- check: tests/acceptance/explicit-task-selection.py -->
| Publication | stale parent CAS and pre-commit fault preserve selections |
| Readers | parent/two children 3/3; all referenced capsules retained by inventory |
| Compatibility/capacity | default/resume preserved; 33 obligations rejected intact |

No count of unit tests substitutes for these responsibilities.

## What this does not establish

Fork and join extend isolated tasks to explicit parent/child responsibility.
Task reports expose relationships without silently adding child costs to parent
totals. This does not establish continuously correct agent behavior or any
measured benefit.
