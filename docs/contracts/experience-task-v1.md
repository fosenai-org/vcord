# cord-experience/task-v1 — explicit task consumption
Candidate contract; [machine schema](experience-task-v1.schema.json) reuses the
[v1 session definitions](experience-v1.md). The default session exporter remains v1.
`cord-plg --json memory export --experience OUT --work-id ID` exports exactly that
selected task, one JSONL row, with no implicit descendants. OUT must not exist.
<!-- check: tests/acceptance/task-experience.py -->

`trajectory_id = task:WORK_ID`; `task` carries the native work/[world](verification-events-v1.md#world) identity,
selected capsule digest, direct parent, joined child snapshots, recorded closure,
current completion projection and open-obligation count. These are distinct facts:
a passing last check or recorded closure is not proof the whole objective succeeded.
`segments` retain pseudonymous sessions and every attributed event digest/kind;
observation/execution IDs preserve repeated observations and reuse. `steps`, historical
`outcome`, and cost classification reuse v1. `executions` contains unique native
execution IDs and their original digest, result, cancellation and timing evidence.

A task record may carry `declarations` — the projection-ledger rows of
the task's capsule chain (`obligation_source`, `requirement_backing`,
`requirement_interpretation`) copied as recorded. They are the agent's claims;
the consumer checks each belongs to this task, points at a capsule, and that a
backing by run names a run the export carries, and can rebuild the completion
report's requirement statuses from them plus `executions`. The record also
carries `requirements` (statuses, text digests, `by`, `has_criterion`, counts,
no free text); the consumer rebuilds each backing from the declarations (latest
per requirement), refuses a status that contradicts them or an exported
execution's result, and checks the counts. The current-versus-stale ordering
is the exporter's and is not rebuilt. Older records omit both fields.
<!-- check: tests/acceptance/task-report.sh :: completion_report_in_text_and_export_declarations -->
<!-- check: tests/acceptance/p3-mcp-server.sh :: c1_export_rebuilds_requirement_statuses -->

`cost` describes this task alone; parent cost excludes children. Deduplicate by
execution_id before combining execution details across tasks; never sum cumulative
round reports or repeated exports. Milliseconds describe executions, not parallel
wall time. Complete, partial and unknown timing remain separate. Task `wall_s` and
`tokens` stay null when attribution is unavailable; null outcome/cost means no usable
facts. `unassigned.count` is a world-wide diagnostic, repeated across task rows and
not additive. No currency estimate is fabricated. Default export adds no event text;
`--with-text` explicitly includes only this task's attributed event bodies.
<!-- check: tests/acceptance/task-experience.py -->

For runs owned by the environment runtime, `CordTask.fork(label)` performs a
native fork (task-fork-join-v1) and returns a child
CordTask; callers execute that child normally and retain its `binding` in
`run.json` → `cord_task.children`. There is no recursive executor or session inference.
`tests/bench/join.py --native NATIVE --out BUNDLE/data.jsonl BUNDLE/RUN...` uses the
explicit root/child bindings, or the v1 session path without bindings.
This version supports host worlds; Docker join is refused, without remapping `/app`.
Owned join opts into `--with-text`; these bodies may include private paths and are
not a public default. Task `environment` adds run_id, task label, relative
material_root, sealed run.json / results.jsonl references, and per-round work/attempt/session IDs, external outcomes
and raw usage. Usage describes the round only; it is not allocated among children.
<!-- check: tests/acceptance/task-experience.py -->

`python3 tests/bench/consume.py BUNDLE/data.jsonl LEGACY.jsonl --materials-root BUNDLE`
validates both formats and all referenced owned round/binding materials using the
existing validators. Keep the run directories beneath BUNDLE; paths cannot traverse
or follow symlinks. Output retains every record and projects task relationships,
execution details, costs and gaps; `legacy_records` counts v1 rows without inventing
work IDs. Native task execution accounting requires `--with-text` original bodies;
a raw export without environment needs no Runner materials, but redacted execution
rows cannot establish an independently checked account and are refused by this consumer.
The consumer checks canonical event digests (float event values are explicitly unsupported)
and reports unique execution count, known complete milliseconds and incomplete count.
Missing material, mismatched hashes/identity, duplicate export IDs and
overwrite are errors. Historical v1 carries its original limits; consumption
grants no pairing, training or task-completion eligibility.
<!-- check: tests/acceptance/task-experience.py -->
