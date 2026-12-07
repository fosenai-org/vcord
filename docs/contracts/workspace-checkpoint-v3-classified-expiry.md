# Workspace checkpoint v3 — structured fields and classified expiry

Status: candidate contract, implemented.

## User outcome

A continuation written by one Agent is read by the next Agent as **memory,
not notes**: each part of it carries its own expiry anchor, so after the code
moves the reader is told exactly which parts still hold (the durable half) and
which must be re-verified (the code-bound half). Nothing is deleted or
rewritten by the reader; expiry is computed at render time from objective
events only. Time is never an anchor.

## Write side: `cord-plg memory save` (also spelled `checkpoint create`)

stdin (≤ 8192 UTF-8 bytes) is one of:

- plain text or empty input → refused (`fields_json_invalid`); older installs
  wrote it as a summary-only `cord-plg-workspace-checkpoint/v2` capsule, which
  is still read;
- a JSON object → schema `cord-plg-workspace-checkpoint/v3` with `fields`:
<!-- check: tests/acceptance/e17-close-retention.sh :: plain_save_refused -->
<!-- check: tests/acceptance/e17-close-retention.sh :: empty_save_refused -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: legacy_text_still_v2 -->

```json
{
  "objective":   "…",                          "constraints": ["…"],
  "stage":       "…",                          "unresolved":  ["…"],
  "evidenceRefs": [{"locator": "…", "sha256": "sha256:…", "note": "…", "metric": 0.0}],   // metric optional, finite number
  // optional top-level "provenance": {"stage": "derived", "objective": "inherited", …} — who said each field
  "next":        {"kind": "instruction|human_action", "text": "…"} | "…",
  "summary":     "optional free text"
}
```

Each field is stored as `{"state":"known","value":…}` or
`{"state":"unknown","reason":"…"}`. A missing field is `unknown
(not_provided)`; an explicit `unknown` **must** carry a reason. Unknown keys
are rejected (`fields_unknown_key:<k>`); a v3 capsule with malformed fields
fails validation (`capsule_fields_invalid`). Values are bounded (lists ≤ 32,
strings ≤ 1000, locators ≤ 500). When `summary` is absent it is derived from
`objective` and `next` so v1/v2 readers still see a true one-liner.

Structured saves refuse oversized declarations instead of saving a shortened
field: `field_too_long:<field/path>:<limit>` for text, and
`field_overflow:<field>` for a list over 32 items. The same rule applies to
full saves and incremental CLI/MCP saves, before publication; a refusal leaves
the selected capsule and its original bytes unchanged. Existing whitespace
normalization remains: text collapses whitespace, evidence locators only trim
their ends. Limits count Unicode code points (not grapheme clusters) after that normalization, not
UTF-8 bytes. Display projections retain their independent truncation rules.
<!-- check: tests/acceptance/checkpoint-lossless-fields.sh -->

| Declaration | Character/item limit |
|---|---:|
| `objective`, `stage`, `next.text` (including string `next`) | 1000 characters |
| Each `constraints` / `unresolved` item | 500 characters |
| Each explicit unknown `reason` | 200 characters |
| Evidence `locator` / `note` | 500 / 300 characters |
| Explicit `summary` | 2048 characters |
| `constraints`, `unresolved`, declared `evidenceRefs` | 32 items |

The 8 KiB request and 256 KiB composed-state byte limits are unchanged. This
does not migrate or restore text already truncated in an older capsule.

The basis of a v3 capsule is its existing `workspace_identity.head` and
`workspace_identity.dirty_fingerprint`; no new anchor field is added.

## Read side: `start --agent` / `start --hook`

The bundled policy is `bin/policies/v0.json`; use `--policy` to select another.
The header comes first and the basis observation and instruction form the tail.
The policy orders the visible sections between them. The bundled order places
open obligations before objective, constraints, next, evidence locators, stage,
and summary. MCP start can also supply a decision summary. A linked project
goal sits just above the objective; task structure follows the explicitly
ordered sections in the bundled view. Selection priority determines which
items fit; it does not set their display order. A custom order can, for
example, place stage before objective.
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: v3_order_unresolved_before_objective -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: basis_after_stable_content -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: v3_evidence_locator_only -->
<!-- check: tests/acceptance/e15-policy-pack.sh :: reordered_stage_before_objective -->

The view carries no generated wall-clock line; the projection ledger row
keeps its `ts`. Identical observed state, capsule and policy yield identical
UTF-8 bytes at any wall-clock time, and `start --hook` yields the same bytes
as `start --agent` (a fresh start with nothing to carry prints nothing on the
hook); real validity or fact changes stay visible. This is
deterministic rendering, not cached validation, a provider cache-hit
guarantee or cross-model KV transfer. Workflow notices and evidence-free
closure warnings sit in the continuation section. The basis observation is
always inside the budget and is not removed for it, whatever the pack's
section order.

Validity per field, computed at render time and **never written back**:
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: v3_render_does_not_write -->

| field | anchor | after the code moves |
|---|---|---|
| `objective`, `constraints`, `unresolved` | explicit revocation or a newer checkpoint only | `fresh` |
| `stage` | head or dirty fingerprint | `stale` |
| `evidenceRefs` | basis head; per-ref `sha256` when the locator resolves | `stale`; `invalid` when the bytes no longer match |
| `next` | the fields it depends on | `needs_review` |

The tags are the bundled pack's values (`tiers`, `next_when_code_changed`,
`evidence_sha_mismatch`, `closure_without_evidence`); another pack may name
others. Obligations that left `unresolved` since the parent checkpoint with no
evidence recorded mark `unresolved` `needs_review` and add a warning line. An
evidence ref whose locator cannot be read shows `unknown`. A `stage` or
`evidenceRefs` carried unchanged from a save on another basis is judged
against that basis and says so.

### Three tiers

At save, the tool records `touched_files` — the files this work actually
rested on: changed between the parent checkpoint's head and now, plus the
uncommitted and untracked files, each with its working-tree digest. The agent
never declares this list. On a git-provider capsule that carries it, "the
code moved" is refined before the table above applies:
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: v3_touched_files_recorded -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: v3b_touched_is_since_parent -->

| what changed since the basis | code-bound half (`stage`, `evidenceRefs`) | `next` |
|---|---|---|
| nothing | `fresh` | `fresh` |
| only files **not** in `touched_files` | `needs_review` — basis observation says how many changed elsewhere | `needs_review` |
| any file in `touched_files` (content differs or gone) | `stale` — basis observation names them | `needs_review` |
| capsule has no `touched_files` (older, or dataset basis) | v0 rule: `stale` | `needs_review` |

A metadata edit (`memory revoke` / `rollback`) with nothing moved since the
parent inherits the parent's list — the work still rests on the same files.
An empty list is never written and, if read, means "no information" (v0 rule).

"Only elsewhere" is deliberately not `fresh`: a dependency you did not edit can
still invalidate what you verified, so the reader is told, not reassured.
Per-ref `sha256` on evidence still wins (`invalid`).

What moved comes from the start, not from the renderer: a resume names it in
`continuation.basis_moved` (see the drift gate below), a same-scope drift
failure in `mismatch_dimensions`; the start also re-digests each touched
file. When the selection gate does not resume, it fails closed with
`human_action_required` and the product's `next`; the rendered view
(`start --agent` and `start --hook`) additionally shows the selected capsule,
read by the digest the failure already reports: its durable half as fresh and
its code-bound half evaluated by the three tiers above against the workspace as
it is now (`stale` when a touched file differs).

`unknown` fields are shown with their reason verbatim. Evidence is shown as
locators; the reader fetches on demand.

## Negative controls

- rendering twice leaves the capsule bytes unchanged;
- no field is ever promoted from `unknown` to `known` by the reader;
- no time-based decay, importance score, or similarity retrieval;
- v1/v2 capsules retain their summary-only content, using the same stable layout.

## Acceptance

`tests/acceptance/beta1-start-agent-projection.sh` section 7: v3
create/schema; resume all fresh; unknown reason verbatim; order; locators
only; after a commit: gate unchanged, durable fresh, stage stale, next
needs_review, evidence invalid on sha mismatch, basis line; render is
read-only; unknown key / unknown-without-reason rejected; an older v2
(summary-only) capsule still renders.

## Activation budget

The bundled policy uses `selection: whole_items` with an 8192-byte budget.
A view that fits has no omission notice. A crowded view keeps whole items
and names omissions. Each entry accounts for each open obligation in its own
screen. The CLI heading “Unresolved obligations (never dropped)” also allows
an obligation to be named in the omission notice instead of printed in full. Follow the first read
and continuation instructions from that entry to retrieve the text. CLI and
hook agree on their set; MCP full and compact agree on theirs. The two sets
may differ at the same checkpoint.
<!-- check: tests/acceptance/first-screen-items.sh :: complete_view_has_no_notice -->
<!-- check: tests/acceptance/first-screen-items.sh :: crowded_view_whole_items -->
<!-- check: tests/acceptance/first-screen-items.sh :: every_obligation_shown_or_named -->

The shell and a linked project goal are reserved before discretionary items.
If the shell, required goal and omission notice cannot fit, the result is
`projection_budget_exceeded`. The decision summary is shown whole or named
in the notice. See [Whole-item first screen](mcp-server-v0.md#whole-item-first-screen)
for selection order and the read for each kind of omission.
<!-- check: tests/acceptance/first-screen-3b.sh :: lean_budgets_decision_whole_or_named -->

In the large-capsule example, the Markdown view fits in 8192 bytes, carries
the basis line and twelve obligations, and keeps the objective ahead of
lower-priority content. The omission notice names the displaced sections.
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_is_markdown_not_json -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_within_budget -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_all_obligations_present -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_drift_verdict_present -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_objective_kept_before_tail -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_omitted_line -->
<!-- check: tests/acceptance/beta1-start-agent-projection.sh :: big_omitted_names_sections -->

A legacy policy with no `selection` uses section-level budgeting. The agent
view points to the capsule if only a count of remaining obligations fits.
The policy must keep `unresolved` in `never_dropped`; an oversized legacy
compact MCP view returns `projection_budget_exceeded`.
<!-- check: tests/acceptance/e15-policy-pack.sh :: policy_cannot_make_obligations_droppable -->
<!-- check: tests/acceptance/first-screen-items.sh :: v0_pack_keeps_refusal -->

## Human face: `cord-plg memory`

`memory ls` lists every workspace with a selected continuation (current one
marked); `memory show [<sha>]` prints one capsule's fields with `[N]` indices;
`memory revoke --constraint N | --unresolved N | --objective <text> | --next
<text>` and `memory rollback <sha>` write a **new** capsule through the
ordinary `checkpoint create` path from the current workspace — lineage `resume`,
selection advanced, old bytes untouched, so a rollback is always possible.
Explicit revocation is the only expiry anchor of the durable half; revoking the
last item yields `unknown (all_revoked_by_owner)`, never an empty list. Edits
from another workspace or with a bad index fail closed and write nothing.
`--json` emits exactly one object. When nothing binds the session to a task,
`start --hook` in a non-Git directory loads nothing. Unless the directory is
`$HOME` or `/`, it lists the workspaces with saved work up to four directory
levels below it; when there are none (and always in `$HOME`), it lists the most
recently saved tasks anywhere instead (at most five; see
[task context](task-context-v1.md)). In `/`, or with nothing saved anywhere,
it prints nothing. Acceptance:
`tests/acceptance/beta1-memory-viewer.sh`.

Asked from a Git workspace, `memory ls` also says how each record stands to
the repository there (`relation`): saved at this place under this repository's
identity (`here`), at another worktree of the same repository
(`same_repository_other_worktree`), at this place under an earlier identity of
this repository with the same Git location (`earlier_identity_here`; the migration
preview checks eligibility), at the same path with shared history but a different
Git location (`shared_history_here`), or at another place with a recorded HEAD that is a commit here
descending only from this repository's roots (`shared_history_elsewhere`). The
last is evidence of shared commit history and nothing more: a moved
repository, a clone and a fork all show it. `place_exists` says only that the
recorded place is a directory now, not that the repository is still there. The
reply counts the last kind (`shared_history_elsewhere`). A record saved at
this path by a repository without that history carries no relation: the path
alone proves nothing. The relation is judged from the Git objects already
here; nothing is fetched, so in a shallow or partial clone a record whose
commit is not local is listed without a relation. When local history cannot be
checked, the listing keeps the records, reports
`relation_check: repository_history_unverifiable`, and omits the count.
Migration refuses an incomplete candidate proof, even if another identity has
a successful proof. After restoring Git reads, retry the preview. This is a read: nothing is
selected, carried over or guessed, a moved repository still starts fresh, and
a record of another repository carries no relation. Outside a Git workspace no
relation is given. When a workspace migration is interrupted, `memory ls`
reports its plan digest and how many of the intended tasks can be verified at
the destination. Resume with the same reviewed plan. See the workspace
relocation contract in [basis providers](basis-providers.md).
<!-- check: tests/acceptance/repo-identity.sh :: record_saved_here_is_marked_here -->
<!-- check: tests/acceptance/repo-identity.sh :: renamed_repository_lists_its_records_as_saved_elsewhere -->
<!-- check: tests/acceptance/repo-identity.sh :: record_of_another_repository_is_not_related -->
<!-- check: tests/acceptance/repo-identity.sh :: renamed_repository_still_starts_fresh_without_carrying_anything -->
<!-- check: tests/acceptance/repo-identity.sh :: clone_lists_the_original_record_as_saved_elsewhere_and_alive -->
<!-- check: tests/acceptance/repo-identity.sh :: sibling_worktree_record_is_marked_as_another_worktree -->
<!-- check: tests/acceptance/repo-identity.sh :: listing_outside_a_git_workspace_relates_nothing -->
<!-- check: tests/acceptance/repo-identity.sh :: other_repository_at_the_same_path_is_not_here -->
<!-- check: tests/acceptance/repo-identity.sh :: earlier_identity_at_this_place_is_named -->
<!-- check: tests/acceptance/repo-identity.sh :: listing_in_a_partial_clone_fetches_nothing -->
<!-- check: tests/acceptance/repo-identity.sh :: relation_reads_this_repository_roots_once -->
<!-- check: tests/acceptance/repo-identity.sh :: listing_with_an_unreadable_ref_keeps_rows_and_fetches_nothing -->
<!-- check: tests/acceptance/repo-identity.sh :: same_path_with_another_git_location_is_shared_history_only -->
<!-- check: tests/acceptance/repo-identity.sh :: unreadable_history_is_not_answered_as_no_earlier_identity -->
<!-- check: tests/acceptance/repo-identity.sh :: readable_history_again_offers_the_migration -->

## Projection ledger

`<prefix>/ledger/projections.jsonl` is the product's own append-only record
of what it gave and what followed. Two record kinds, pointers and tags only,
never field text:

- `projection` — written by `start --agent/--hook` after rendering: the
  renderer that produced it (`renderer`, e.g. `agent-projection/2`; rows
  without it came from `agent-projection/1`), trigger (`hook`/`agent`), policy
  version, result/mode/reason_class, workspace, head,
  capsule digest, capsule schema, `code_changed`, validity per field, unknown
  fields, sections given and omitted, bytes and budget; and `inputs`, what the
  renderer was given (the start minus the capsule's text, the basis facts, the
  touched and elsewhere changed paths, the evidence observations, the workflow
  lines), so the row can be rendered again exactly under another policy.
  The capsule and its parent are not copied: the store keeps them by digest,
  and their text is refilled from there. If `inputs` cannot be encoded the row
  is still written with `inputs: "unencodable"` and the reason on stderr.
  <!-- check: tests/acceptance/beta1-projection-ledger.sh :: projection_records_render_inputs -->
  <!-- check: tests/acceptance/beta1-projection-ledger.sh :: projection_inputs_have_no_field_text -->
  Every first-screen change must bump `renderer`: the golden first-screen
  fixtures refuse to regenerate a changed first
  screen under an unchanged version. <!-- check: tests/acceptance/beta1-projection-ledger.sh :: projection_records_renderer -->
- `checkpoint` — written by each save (origin names the writer, for example
  `checkpoint_create`, `memory_save`, `memory_save_merge`, `auto_save`,
  `mcp_save`, `mcp_save_merge`, `memory_revoke`, `memory_rollback`): capsule digest, lineage, parent digest,
  field counts, and — when a parent exists — the delta against it
  (`stage_moved`, `objective_changed`, `unresolved`, `constraints`,
  `head_moved`). This is the implicit outcome signal nobody has to type.

A ledger write never changes a command's result or exit code; an unwritable
ledger is skipped silently. `memory ls` shows each workspace's last read.
The host sandbox grant covers the `ledger` directory alongside the store.
Acceptance: `tests/acceptance/beta1-projection-ledger.sh`.

`memory export [<file>]` writes one anonymised JSON (ledger records with workspace paths replaced by `ws:`+sha256[:16] and their replay `inputs` removed, plus the current selections in the same form) for the user to hand to the developers; it refuses to overwrite. No telemetry exists; this is the only channel and it is user-initiated. <!-- check: tests/acceptance/beta1-projection-ledger.sh :: export_anonymised -->

## The drift gate: how the basis moved decides

The basis moving between a save and the next read is work, not an accident.
One classification answers how it moved, `basis_relation(saved, current)`:
`same`, `forward` (the current head contains the saved work, below), `rewind`
(the current head is an ancestor of the saved one), `diverged` (another line
with a common base), `unrelated` (no common history), `unverifiable` (the
saved commit is gone, or Git cannot answer), `identity_drift` (the stable
identity differs), or `dataset`. Continuation — `start`, the hook, MCP
`memory_start`, `memory save` and inheritance — keeps the task for `same`,
`forward`, `rewind`, `diverged` and `dataset`, and refuses the other three.
Neither the ref name nor uncommitted edits ever refuse; what moved without a
refusal is described in `basis_moved` and the three tiers decide what still
counts.
<!-- check: tests/acceptance/m2-drift-gate.sh :: dirty_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: detached_same_head_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: rewind_resumes_as_rewind -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: diverged_branch_resumes -->
<!-- check: tests/acceptance/basis-continuation-g.sh :: gone_commit_start_reason -->

A save that requests a workflow phase uses the same continuation check as
other saves. The requested phase is still subject to the workflow's conditions.
Managed execution, verification conditions and fork/join check the saved
basis more strictly. A different line without the saved work yields
`workspace_head_drift` from the strict basis check. Verification conditions
report a detected loss as `verification_conditions_basis_lost`. An error
reading Git objects can propagate from that check (including
`git_command_failed` when a saved commit cannot be read).
<!-- check: tests/acceptance/basis-continuation-g.sh :: fork_on_other_line_still_strict -->
<!-- check: tests/acceptance/basis-continuation-g.sh :: work_context_on_other_line_still_strict -->

### Forward: the current head contains the saved work

`forward` is decided by content, not by ancestry alone: the saved head is an
ancestor of the current one, or — when neither is an ancestor of the other —
for every path the saved line changed since the merge base, the blob it left
there was at some point the content of that path on the current line since
that base (`git diff --raw base saved` against `git log --raw base..current
-- paths`, asked only on the non-ancestor path). This can recognize a squash merge,
a rebase, a cherry-pick or a reworded amend when the containment check
succeeds. A strict rewind is never
forward, even when the content matches; a rewrite with different content and
a sibling with content the saved line never had are `diverged`; a saved
commit Git cannot find is `unverifiable`.
<!-- check: tests/acceptance/m2-drift-gate.sh :: squash_merge_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: reworded_amend_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: landed_later_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: rewritten_history_resumes_diverged -->

A resume after any move carries `continuation.basis_moved = {reason,
saved_head, current_head, forward, relation}`. `reason` names the first thing
that differs, in order: the head (`workspace_head_drift`), uncommitted
changes (`workspace_dirty_drift`), and, only when both are unchanged, the ref
(`workspace_branch_drift`). `forward` is true only for `forward` and `same`,
so uncommitted edits alone are forward. On a forward move the human view
prints `Basis moved forward: <saved> → <current>`, the agent view keeps the
`- basis: … (moved)` line, and the ledger records `result: ready, mode:
resume, code_changed: true`; the renderer treats `basis_moved` as the moved
dimensions a failure used to name.
<!-- check: tests/acceptance/m2-drift-gate.sh :: forward_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: forward_human_line -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: forward_agent_basis_line -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: forward_ledger_resume -->

### The ref name does not decide

A branch switch or a detached head continues or stops by how the saved basis
relates to the current one; the branch name itself never decides. A detached
head or another branch at a containing head resumes; `basis_moved` then also
carries `saved_line` / `current_line` (symbolic refs, `null` when detached).
The human view describes the line change. When only the ref changed, `reason`
is `workspace_branch_drift`, a description and not a failure class; a
refusal's `mismatch_dimensions` still lists `branch_ref` descriptively.
<!-- check: tests/acceptance/m2-drift-gate.sh :: other_branch_same_head_resumes -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: other_branch_human_line -->

### Another line, a rewind, a reset: the task continues

`same`, `forward`, `rewind` and `diverged` continue: the task, its
obligations and its structure carry on. These relations permit a save,
including a hook auto-save, subject to its other checks. `basis_moved` carries `relation`. The agent view
adds "rewound to an earlier commit" or "another line … not a step forward" to
the basis line; the human view says "Basis rewound" / "Basis moved to another
line" instead of "Basis moved forward". Conclusions keep the basis they were
made on and are evaluated by the tiers, so a stage from the saved basis is not
current, and a verification is reused only for the basis it ran on.
<!-- check: tests/acceptance/basis-continuation-g.sh :: other_line_stage_keeps_b_basis -->
<!-- check: tests/acceptance/basis-continuation-g.sh :: verify_not_reused_on_other_line -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: rewind_resumes_as_rewind -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: rewind_stage_not_current -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: diverged_branch_resumes -->
<!-- check: tests/acceptance/basis-continuity.sh :: other_line_auto_saved -->

A dataset whose manifest version changed keeps its task: the relation is
`dataset`, `reason` is `workspace_head_drift`, and `forward` is `null`,
because versions carry no order; a version this task already worked against
is said to be a rollback.
<!-- check: tests/acceptance/m2-drift-gate.sh :: dataset_version_bump_resumes_moved -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: earlier_version_is_said_to_be_a_rollback -->

### Refusals

`unrelated` → `workspace_head_unrelated`, `unverifiable` →
`workspace_head_unverifiable`, and identity drift → `workspace_identity_drift`
are continuation refusals. When the saved commit is gone, start directs the
caller to restore or fetch it. MCP returns the same reason in both shapes.
<!-- check: tests/acceptance/basis-continuity.sh :: refusal_names_reason -->
<!-- check: tests/acceptance/basis-continuation-g.sh :: gone_commit_start_reason -->
<!-- check: tests/acceptance/basis-continuation-g.sh :: gone_commit_mcp_compact_reason -->

The relation covers moves made **before** a request. A save composed on one
basis is published only if the workspace still has that basis when the
publisher runs; otherwise it is refused
(`workspace_changed_during_preparation`) and the selection does not move.
This narrows the window to the publisher; it is not a transaction with Git.
<!-- check: tests/acceptance/basis-continuation-g.sh :: change_during_save_refused -->
<!-- check: tests/acceptance/basis-continuation-g.sh :: change_during_save_published_nothing -->

Reading the continuation leaves the saved checkpoints unchanged. A fresh-selection
marker written by an older install is retired: it is never continued, and a
start that finds it refuses with the way out (`start --fresh`).
<!-- check: tests/acceptance/m2-drift-gate.sh :: dirty_store_untouched -->
<!-- check: tests/acceptance/e17-close-retention.sh :: retired_record_refused_with_way_out -->

The native implementation (`rust/src/git_basis.rs`: `basis_relation`,
`continuation_lost`, `basis_lost`, `basis_moved`; a registered repository
task is related through `registered_relation` by
`checkpoint_store::continuation_relation`) owns these rules. Verification:
`tests/acceptance/m2-drift-gate.sh`, `basis-continuation-g.sh`,
`basis-continuity.sh`, `beta1-basis-provider.sh` (a new dataset version or
schema is a moved basis, not a lost one), `wi-a-workspace-identity-negative.sh`
(detached at the same content resumes).

## Lineage validation boundary

Every read of the selected continuation and every publication check the
capsule itself (digest, schema, identity) and its **edge to the parent**: the
parent exists at its content address, its bytes match the digest, its schema
and lineage shape are supported, it belongs to the same workspace scope, and
the child's `parent_head` is the parent's head. Damage at that edge refuses the
read or the save without mutation, as before.

Ancestors further back are not re-walked on every read. This is part
of the contract, not only a speed-up: current work continues once what it depends on is
verified; the state of unscanned older history is **unknown** (content
addressing detects a mismatch when a file is read, but cannot prevent later
damage or deletion) until the explicit history check runs. Its conditions:

- the current objective, constraints, obligations and evidence live in the
  current capsule and do not require unread ancestors;
- any operation that does use an older capsule verifies that object when it
  reads it (the loop history walk and the ledger's descent check read each
  ancestor by digest and stop at a mismatch).

Re-walking the chain would make each save and start grow with history; the
edge check keeps them independent of history length. The full walk is an explicit
check, like `git fsck`: `cord-plg memory show` for the current continuation
reports `history: checked, intact` or where and why the check
failed. In `--json`, the command's `result` only says the query succeeded; the
check's outcome is `history_check.result` (`pass` / `failed`; `not_run` for a
lookup by sha, which stays O(1)). Damage far back is reported there and does not
stop current work. The native implementation and the Python parity
reference under `tests/oracle/` apply the same boundary.

Verification: long chains read and publish; damage at the parent edge refuses
without mutation for corrupt / missing / schema / identity / parent-head;
damage far back does not stop read or publish.
`tests/acceptance/beta1-memory-viewer.sh` covers history intact, deep damage
reported in text and JSON, and save and resume still passing.
