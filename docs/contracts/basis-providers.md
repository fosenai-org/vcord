# Basis providers

Status: candidate contract, implemented.

## What a basis is

A continuation's code-bound half (`stage`, `evidenceRefs`, `next`) answers to a
**basis**: the versioned thing the work was done against. The durable half
(`objective`, `constraints`, `unresolved`) answers only to people. The expiry policy
([workspace-checkpoint-v3-classified-expiry.md](workspace-checkpoint-v3-classified-expiry.md))
is written against the basis, not against git.

Every provider fills the same seven identity keys, so scope, lineage, drift,
expiry, the ledger and the projection stay provider-agnostic:

| key | meaning | git provider | dataset provider |
|---|---|---|---|
| `repository_common_dir`, `repository_fingerprint`, `workspace`, `worktree_git_dir` | stable scope (what this memory belongs to) | repo common dir, root-commit fingerprint, worktree path, worktree git dir | manifest directory, `sha256("dataset\0"+dataset_id)`, directory, manifest path |
| `branch_ref` | the line inside the scope | `refs/heads/…` | `refs/basis/schema/<schema_version>` |
| `head` | the committed version | commit sha | `sha256(canonical manifest)[:40]` |
| `dirty_fingerprint` | uncommitted state | diff + untracked digests | digests of the listed files vs. the manifest |

Both providers use the same drift reason classes (`workspace_identity_drift`,
`_branch_drift`, `_head_drift`, `_dirty_drift`); their meaning per provider
follows the table:
for a dataset, re-cleaning a file without republishing the manifest is
`dirty_drift` (evidence/stage stale, obligations fresh). Publishing a new
manifest version, or a new annotation schema, of the same dataset is a moved
basis, not a lost one: the task resumes, its
obligations and task structure stay in force, and what was concluded against
the earlier version (stage, evidence, next, recorded checks) is marked for
recheck. Dataset versions carry no order: a version this task already worked
against is said to be a rollback, never a step forward. Another dataset id at
the same path is `workspace_identity_drift` and is refused; a change to a file
the manifest does not list is no basis change; an unreadable manifest fails
closed.
<!-- check: tests/acceptance/beta1-basis-provider.sh :: new_version_resumes_with_obligations_fresh -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: new_version_marks_evidence_stale -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: schema_bump_is_moved_not_lost -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: earlier_version_is_said_to_be_a_rollback -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: other_dataset_at_same_path_is_identity_drift -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: unlisted_file_change_is_no_basis_change -->

A conclusion keeps the basis it was reached on. A save after the basis moved
that carries the stage or the evidence list unchanged (provenance `inherited`)
records that earlier basis for the field (`field_basis`, head and dirty
fingerprint); the view then judges the carried field against its own basis,
not against the basis of the save that carried it, so an unrelated save (a new
next step, a note) must not make an unverified conclusion current again. A
field the save declares anew is current; a field it did not touch is not.
Closing an obligation appends its evidence to the list and declares the list;
the entries before the appended ones were not re-checked, so the whole list
keeps its earlier basis (the appended entries may read as unverified too; an
earlier entry must never read as current). Nothing is recorded when the bases
agree. Both providers behave the same.
<!-- check: tests/acceptance/beta1-basis-provider.sh :: unrelated_save_keeps_stage_unverified -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: unrelated_save_keeps_evidence_unverified -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: second_unrelated_save_keeps_both_unverified -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: new_stage_is_current_old_evidence_is_not -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: new_evidence_is_current -->
<!-- check: tests/acceptance/beta1-basis-provider.sh :: closing_an_obligation_does_not_refresh_earlier_evidence -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: carried_stage_not_refreshed -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: carried_evidence_not_refreshed -->
<!-- check: tests/acceptance/m2-drift-gate.sh :: restated_stage_is_current -->

## Git repository fingerprint

The git fingerprint is the repository common dir plus its root commits from
every ref except vcord's own (`refs/cord/*`), the stash, and a ref whose name Git
refuses (for example a copy `main 2` beside `main`); any other unreadable ref is
named (`git_ref_invalid:<ref>`) instead of failing quietly. `git stash -u`
records untracked files in a parentless commit, so the stash coming and going
does not change the repository a workspace belongs to.
<!-- check: tests/acceptance/repo-identity.sh :: stash_u_pushed_still_resumes -->
<!-- check: tests/acceptance/repo-identity.sh :: space_named_ref_copy_ignored -->

A workspace saved before this rule (the stash counted) keeps that identity while
its records are the only ones at that place, so nothing saved earlier is cut
off. When the roots of the same repository change (an orphan branch, a stash
under the old rule), nothing is selected and the reason is
`workspace_identity_rotated`: the HEAD the earlier work recorded is still a
commit here and every root it descends from is one of this repository's. The
user previews and applies the move with `cord-plg memory migrate-identity`
(then `--apply`): each task's selection there is copied to the current identity
as a resume of it (only the fingerprint differs), and the earlier pointer is
renamed beside its slot (`rotated-<digest>.json`), never deleted. Another
repository at the same path, or a rewritten root, is still
`workspace_identity_drift`; several earlier identities of the same repository
are `workspace_identity_ambiguous` and are not guessed. `start --fresh` stays
available over all three.
<!-- check: tests/acceptance/repo-identity.sh :: orphan_root_is_rotation_not_drift -->
<!-- check: tests/acceptance/repo-identity.sh :: apply_publishes_both -->
<!-- check: tests/acceptance/repo-identity.sh :: task_resumes_after_migration -->
<!-- check: tests/acceptance/repo-identity.sh :: old_pointers_retired_not_deleted -->

From a new directory, `cord-plg memory migrate-identity` lists source workspaces
with locally verifiable commit history. One missing or replaced source can be
previewed directly. For multiple candidates, or a live clone, name the recorded
absolute path with `--from <workspace>`. A live sibling worktree remains
separate. The preview shows objectives, outstanding items, task identifiers,
source liveness, the destination commit and a digest binding both locations
and the members' pointer bytes. Before applying a cross-location plan the
user supplies `--apply --plan <digest>` and repeats any live source selection.
With `--from`, preview and application verify the groups recorded at that path.
Multiple eligible identities there remain ambiguous. Without a named source,
unverifiable source groups block selection; the receipt lists their paths and
suggests naming a known source. Store integrity checks apply in both cases.
Verification uses local Git objects. A group with an unproved member in a
complete repository is excluded as a whole. An unreadable history or an
incomplete clone that cannot prove a requested commit returns a retryable refusal.

Each task moves under the selection lock, starting with the default task.
A migration checkpoint retains its parent's contents and execution basis.
A source that advanced while a partially published plan was interrupted stays
where it is and requires a fresh preview. Each result identifies the member,
and partial results give the completed count and total. A completed member's
old checkpoint remains readable by digest.

For each member the store prepares the exact destination pointer beside its
future active slot and syncs it before sealing the source. Publication renames
that file onto the active slot. If other work occupies the destination, the
original source can be restored only while its exact plan fence, original
pointer bytes, and that same prepared pointer can all be verified. A destination
whose current ancestry no longer contains the migrated task can occur after a
successful move, close, and independent save. Missing or changed proof leaves
the source sealed and reports the member for inspection. Retrying leaves any
independent work at the destination intact.

At a sealed source, the refusal names the destination. Explicit `start --fresh`
can replace a default source fence with independent work when the prepared
pointer has been consumed and a verified publication receipt or the current
destination lineage proves publication of that member's exact copy. The publisher rechecks under the selection
lock and retains the fence. Without that proof the source stays sealed.
With the original prepared pointer still in place, a refused explicit fresh
start names the destination and the same plan to rerun there. At either
workspace the inventory distinguishes a pending retry from manual review.
With no prepared pointer, the inventory requests manual review only when the
source still has this plan's fence and the destination slot is empty. An occupied
destination has no such notice, including after closing and replacing a moved
task. A mismatched prepared pointer has its own diagnostic. Listing an occupied
slot gives no permission to reopen the source or overwrite the destination.
<!-- check: tests/acceptance/repo-identity.sh :: historical_retry_keeps_new_work_at_both_sites -->

After syncing the destination pointer, the store writes an exclusive receipt for
that member and syncs it. A retry can acknowledge this historical publication
after either repository advances or the old directory disappears. It verifies the
plan, member, both slots, source backup, fence (active or archived), and exact
destination capsule. The caller still supplies the planned location and any
required explicit source. The destination identity includes both Git directory paths,
the workspace path and the repository fingerprint. An ordinary commit, branch
switch or dirty worktree preserves read-only acknowledgement while this
identity stays the same. A different root set changes the fingerprint.
Recording a missing receipt, publishing a member or
restoring its source requires the original write checks. If those checks fail,
the result counts verified members and leaves the files untouched. Shared slots
retain their own exact-head check. After a member raises an error, a retry
reports any subsequent members already verified and skips further writes in
that invocation (`not_attempted_after_error`). Exhausting the ancestry budget leaves a
missing publication unconfirmed.
<!-- check: tests/acceptance/repo-identity.sh :: replaced_destination_retains_both_publications_and_independent_work -->

A malformed receipt or a receipt alongside its prepared pointer requires manual
review, even when the current destination still contains the migrated task.
Preserve the damaged files and the prefix before investigating. On an isolated
copy, inspect the plan, source fence, prepared pointer and destination lineage.
For a damaged receipt, restore its exact original from a trusted backup of the
same plan and member on the copy, then rerun the original plan and verify both
tasks. Any repair of the live prefix is a separate operator decision. Without
a verified backup, keep the source sealed and continue at the verified
destination if available. A receipt alongside a prepared pointer remains a
conflict requiring separate investigation. Inventory retains the referenced capsule
and refuses to classify damaged or unknown files. Older inventories report
inconclusive on this format. After a default task is registered and then moved,
the verified source fences identify the destination workspace and separate task
ID for explicit selection. Instructions at the old address remain unassigned.
<!-- check: tests/acceptance/repo-identity.sh :: inventory_preserves_a_damaged_publication_receipt -->
<!-- check: tests/acceptance/repo-identity.sh :: old_default_names_the_moved_registered_task_without_binding -->

<!-- waiver: Recovery advice after losing a staged pointer is covered by Rust relocation fault tests and an isolated CLI probe; the formal relocation suite covers publication and preservation. -->

<!-- check: tests/acceptance/repo-identity.sh :: named_missing_source_binds_both_task_pointers_default_first -->
<!-- check: tests/acceptance/repo-identity.sh :: relocation_publishes_default_then_named_at_the_new_location -->
<!-- check: tests/acceptance/repo-identity.sh :: relocation_preserves_public_evidence_classification -->
<!-- check: tests/acceptance/repo-identity.sh :: replaced_destination_retains_both_publications_and_independent_work -->
<!-- check: tests/acceptance/repo-identity.sh :: migration_preview_counts_records_saved_elsewhere -->
<!-- check: tests/acceptance/repo-identity.sh :: other_repository_same_path_is_drift -->
<!-- check: tests/acceptance/repo-identity.sh :: second_root_change_is_one_rotation -->

If publication is interrupted before the old pointer is retired, applying the
same migration again completes retirement (including the legacy compatibility
pointer). An old active pointer is never hidden from this repair scan merely
because its child already exists. A concurrent change to that source pointer
is a conflict, not successful retirement. Returning to an earlier root set
after repair carries the latest continuation, never the abandoned old head.
The common reader/history validator also checks the full content of a rotation
copy; the exception for a cross-identity resume cannot change goals, constraints
or obligations. Explicit tasks receive the same rotation diagnosis as default
work; an unrelated task id remains unknown.
<!-- check: tests/acceptance/repo-identity.sh :: unchanged_rotation_still_resumes -->
<!-- check: tests/acceptance/repo-identity.sh :: explicit_task_gets_rotation_recovery -->
<!-- check: tests/acceptance/repo-identity.sh :: unrelated_work_id_still_unknown -->

## Selection

The providers are compiled into the native
runtime (`rust/src/git_basis.rs`, `rust/src/dataset_basis.rs`). `dataset`
claims a directory that itself holds a regular file `cord-basis.json` and needs
no git at all; a symlinked manifest is not a basis. Everything else is `git`.
v3 capsules record `basis_provider` (`git` or `dataset`); v1/v2 capsules are
git by construction. Dataset identities are byte-for-byte those of the retired
Python provider, so work saved there resumes unchanged.

A provider file placed in the prefix (for example under `bin/lib/providers/`)
is not loaded or executed: adding a basis is adding one Rust module behind
the same seven identity keys and the same answers below (the entry points in
`git_basis` ask the dataset provider first).

### What a provider answers

| question | git | dataset | entry point |
|---|---|---|---|
| Is this directory mine? | any directory inside a Git work tree that is not a dataset | a directory holding a regular, non-symlinked `cord-basis.json` | `dataset_basis::detect`, `git_basis::is_workspace` |
| What is the basis now? | the seven identity keys above, read from Git | the seven identity keys above, computed from the manifest and the files it lists | `git_basis::identity` |
| Which files does the saved work rest on? | `[{path, sha256}]` for the paths changed since the parent head (or previous commit), plus staged, unstaged and untracked paths; a missing file has a null digest | no file-level answer (`null`); expiry follows the version | `git_basis::inspect` |
| How did the basis move since the save? | same head, forward by ancestry or content, rewind, divergence, unrelated history, missing evidence or changed identity | the same dataset under the same or another version; versions carry no order | `git_basis::basis_relation` |
| What does the projection show? | branch, head, short head, changed paths, upstream distance and the distance to the remote default branch (local refs only) | version and dirty state from the manifest | `git_basis::projection_observation`, `dataset_basis::fresh` |

An identity question fails closed when the provider cannot answer (for
example an unreadable manifest). In the projection, a value Git may simply not
have, such as an upstream or a remote default branch, is shown as unknown or
not applicable; a failed status or head query is a failure, not an empty
answer.

## Dataset manifest

```json
{ "kind": "cord-dataset-manifest",
  "dataset_id": "oncology-labels", "version": "2026-09-16.1", "schema_version": "anno-v2",
  "files": [ {"path": "train.csv", "sha256": "sha256:…"}, {"path": "holdout.csv", "sha256": "sha256:…"} ] }
```

`dataset_id`, `version`, `schema_version` are required non-empty strings; `files`
is a list of relative paths (no `..`, no absolute) with optional digests. An
invalid manifest fails closed (`basis_manifest_invalid`). Manifest versions
carry no order, so a fresh selection can only be checkpointed while the
version is unchanged (git uses merge-base ancestry).

## Projection

The Agent view labels the basis (`- basis: <name> <version> (same|moved)`) and
reports fresh facts from the provider's `fresh()`: git as `branch / head /
dirty_files / unpushed_commits`, plus `behind_upstream` or `behind_default` and
a not-scanned worktree discovery entry; any other provider as `## Fresh <name> facts`
with `line`, `version`, `files_diverged_from_manifest`. The ledger records
`basis` on every projection.

## Acceptance

`tests/acceptance/beta1-basis-provider.sh` (two of its checks drop a provider file into the prefix and prove it is never executed): no-git fresh start,
provider recorded, resume fresh, re-clean → dirty drift with obligations fresh
and evidence stale, version bump → moved (resume), schema bump → moved (versions
carry no order), two datasets in separate scopes, invalid/symlinked manifest
fail closed, ledger basis.
<!-- check: tests/acceptance/beta1-basis-provider.sh -->
