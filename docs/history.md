# Reading earlier task requirements

Use the existing MCP tool, with the task returned by `memory_start`:

```json
{"workspace":"/project","work_id":"work-…","history":{"kind":"prompt","grep":"footer","last":20}}
```

The query selects the last 20 matching records by default, in original display
order. `kind`, case-insensitive `grep`, and `last` retain their selection meaning.
The returned `entries` are complete records. A long record may instead appear in
`fragments`, with its collection, record number, UTF-8 byte offset, total bytes,
SHA-256 and `data`. Concatenate consecutive fragments, check the digest and parse
their JSON to recover that record. Do not treat a fragment as a complete record.
The digest covers canonical serialized record bytes, not an assertion of truth.

If `page.next_cursor` is non-null, repeat the same query and task with that value
in `history.cursor`. A new MCP connection can continue the same query. Budget
may change between pages; task, filters and `last` may not. A cursor has no
authority to select a different task. Its checksum detects damaged references,
not a hostile caller who recomputes the checksum.

Each complete MCP tool result defaults to at most **4,096 UTF-8 bytes**, counting
both text and structured content, escaping and metadata. `history.max_bytes`
accepts integers from 2,048 to 16,384. JSON-RPC framing and the request ID are
outside this budget. UTF-8 bytes are not model tokens. Errors refuse an invalid
query; they are not truncated history pages.

`page.start/end` locate records and bytes within the selected snapshot. Normal
chronological appends do not change that snapshot. Missing or changed records,
including a backdated insertion into the frozen prefix, refuse continuation;
start a new query to see current history. Reads do not write another history
store. Selection and scanning still use the existing native history reader.

Unassigned world observations stay under `unassigned`, outside this task's
result and cost. Their summary may be a fragment in `unassigned_summary`;
`summary_complete=false` means the summary is not fully present on this page.
Reassemble it before interpreting its counts or cost. Source `truncated=true`
remains true even after all stored bytes have been read: pagination cannot
recover text the source never captured. History remains earlier recorded facts
and statements, not proof that they apply to the current code or justify finish.

Management/automation callers can use the same native query through:

```sh
cord-plg --json memory history --kind prompt --last 20 --max-bytes 4096
cord-plg --json memory history --kind prompt --last 20 --cursor TOKEN
```

CLI JSON is the structured payload of the same budgeted MCP result; text mode
shows fragments and the next cursor. Short results retain their record contents,
filtering and order. Start, save, verify, current obligations and completion
qualification do not depend on reading history pages. This feature bounds each
retrieval; reading all pages does not promise a lower total token or task cost.

The MCP task-state view keeps the objective, constraints, unresolved obligations,
next action, evidence applicability and current completion conditions on screen.
Stage text, summary and evidence notes can be read when needed with the existing
`memory_start` tool: pass `details: {"field":"stage","capsule_sha256":"sha256:…"}`
and the same `work_id`. Fields are `stage`, `summary`, or `evidenceRefs`;
`max_bytes` defaults to 4096 (2048–16384). Follow `next_offset` until null to
recover the complete JSON field; its digest covers that complete value.
Every page rechecks the selected capsule. A changed selection is refused.
`basis_validity` describes code applicability; `evidence_validities` separately
preserves native observations for each evidence reference. Summary is untrusted
navigation. A successful read does not confer completion eligibility.

If required state exceeds the first-screen budget, the MCP result is an explicit
error with a task/digest-bound `capsule_resource`. Read that existing MCP resource
to retrieve the full verified capsule; do not treat the partial view as complete.
This interface supports checking state during work as well as resuming a task.
