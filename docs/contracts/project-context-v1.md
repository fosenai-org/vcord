# Project context v1

A project owns one versioned goal. Each task retains its own objective, structure,
obligations and evidence, plus a `project_ref` naming the version it adopted.
No project reference means `unlinked`, not that the task objective is a project goal.
This is the native interface; its consumers are listed below.

## Management and authority

`cord-plg --json memory project` accepts one JSON request on stdin. The caller is
project setup/revision management, including an agent preparing a proposal for
user confirmation. This adds no MCP tool and does not select a different task.
The same native module supplies `resolve(prefix, capsule)` to consumers.
Task selection belongs to JSON `work_id`; a CLI `--work-id` on this management
command is rejected rather than silently ignored.

- `propose`: `workspace`, nullable storage `work_id`, nullable `project_id`,
  nullable expected project digest, and `goal_text` (1–1000 characters).
  Requires an active saved task for source attribution.
  The result returns a random project id on creation, a proposal digest, the
  complete proposed goal, and an exact confirmation command. A proposal is inert.
- `confirm`: `proposal_digest` and `source:{session,sha256}`. The whole recorded
  user instruction is `confirm-project PROJECT_ID PROPOSAL_DIGEST`.
- `context`: `workspace` and nullable storage `work_id`; returns the selected
  task's read-only project context.

Confirmation must come from a complete recorded prompt in the proposal's
workspace and canonical task, with matching storage attribution and text digest.
A quote supplied by the caller, negative/conditional prose, an FYI example,
unassigned input, a different task and a truncated record never authorize it.
The MCP/save interfaces have no `confirmed:true` flag or environment bypass.
A host without prompt capture has no supported confirmation route; it can
propose and read. This interface restriction is not proof of human origin.
<!-- check: tests/acceptance/project-context.sh -->

The narrow command is an authorization protocol, not a natural-language intent
classifier. Broader source classification remains a shared ingestion concern.
The stored local event is trusted as an observation of the host. The public
`cord-plg hook user-prompt` CLI can write an eligible event: an agent with shell
access can fabricate the exact instruction and its attribution through that
entry point without editing underlying files. This protocol prevents accidental
or inferred confirmation through the proposal/save interfaces; it does not
authenticate a human or resist deliberate event fabrication by a local agent.
Source locators and text digests support
audit and binding, not identity proof. Callers must obtain the user's actual
confirmation; manufacturing a prompt event is not an authorized fallback for
a host without prompt capture. Acceptance fixtures use this public ingestion
entry to exercise the protocol, not to demonstrate trusted human input.
<!-- check: tests/acceptance/project-context.sh -->

## Version publication and adoption

Native publication uses the existing private-file helpers, an exclusive project
publication lock, immutable content-addressed proposal/revision files, and one
atomic current-pointer replacement. A revision records its proposal, previous
project digest and confirmation source locator. Replaying the current accepted
proposal is idempotent; a different update with a stale expected digest refuses.
A project change never writes any task's adoption or closes its obligations.
<!-- check: tests/acceptance/project-context.sh -->

`project_ref:{project_id,adopted_revision,adopted_digest}` is an optional v3 task
capsule field and a save operation. Explicit adoption checks an existing current
project version and publishes with the task's ordinary save (compare-and-swap on the
selection). Ordinary saves
inherit adoption; new independent work does not inherit it. Invalid or stale
adoption refuses the entire save. Project publication and task adoption are two
explicit operations, not a claimed cross-object transaction.
<!-- check: tests/acceptance/project-context.sh -->

`resolve` returns `current`, `needs_review`, `unlinked` or `unavailable`. For a
linked task it returns the current project goal and version alongside the adopted
version. Read-only queries never advance adoption. A project update after an
adoption check can therefore make the task `needs_review`; it cannot silently
make an old adoption current. A corrupt/missing reference is unavailable, not empty.
<!-- check: tests/acceptance/project-context.sh -->

## Storage, recovery and compatibility

Project records live under `workspace-checkpoints/projects/` so an installed
prefix's existing checkpoint preservation includes them. Capsule-only inventory
and prune retain this directory; their reachability result does not cover project
records. Project packing, collection and forgetting are not implemented here.
Old binaries reject linked capsules they do not understand; there is no downgrade
that strips a reference. State transfer refuses a linked task
(`transfer_project_closure_unsupported`); an unlinked task transfers as in
state-transfer-v1.
<!-- check: tests/acceptance/project-context.sh -->

A stopped process before pointer replacement leaves only inert immutable objects;
after replacement the pointer is the publication result. An ambiguous replacement
error is read back before reporting success. This reuses process-visible file
semantics; it does not add an fsync or power-loss durability claim. Source history
retention and explicit full auditing are separate lifecycle contracts.

## Consumers

The first screen (`start`, and `memory_start` through the same bundle), the
decision delivery on each user instruction, and the task report each call
`resolve` once and show its result beside, never inside, the task objective.
`current` shows the confirmed goal and its version; `needs_review` shows the
current goal, both versions and the exact `project_ref` that would adopt it,
and says the old adoption otherwise stays; `unavailable` shows the reason and
that the task objective is not the project goal; `unlinked` shows nothing.
No consumer adopts a version or falls back to the task objective.
The whole-item first screen reserves the complete linked project block together
with navigation before selecting task objective, next, structure, decision,
obligations and constraints, within the policy's byte budget. Other sections may
be omitted with their existing read-back entry; a project block that cannot fit
with the navigation is `projection_budget_exceeded`, never an omitted project.
<!-- check: tests/acceptance/project-consumers.sh -->

The decision delivery repeats only when the project status, current digest or
adopted digest changes, also for a task without a structure, and records the
version facts it carried (no goal text). Project and structure have independent
session delivery cursors: a structure/experience change does not repeat the
unchanged project, and a project-only change does not suppress structural
changes. PreCompact clears both cursors. An older state without the project
cursor re-delivers it once; a structure-only event records no project delivery.
A start records the context in its
replay inputs, so a replay renders the same version.
<!-- check: tests/acceptance/project-consumers.sh -->

A provided report records the project version facts in its scope. Retrieval
returns the provided text verbatim; a later project revision never re-renders it.
<!-- check: tests/acceptance/project-consumers.sh -->

A stale adoption refuses the whole save and names the current revision and
digest and both ways out: adopt it after review, or omit `project_ref` to keep
the earlier adoption as `needs_review`. A failed confirmation names the exact
line the user must type and whether the source was unavailable or did not match;
the match itself is not loosened.
<!-- check: tests/acceptance/project-consumers.sh -->

## Consumer boundary

Consumers share this context, but task outcome, source applicability, adoption and
project version are separate facts. Shared text does not establish correct action.
Real-host delivery and action effects remain unverified until exercised in each
host; the consumer suite drives the installed CLI, hook and MCP entries only.
