# Legacy root pointer ownership: a sticky note per room

Before per-workspace pointers, one global pointer,
`workspace-checkpoints/active.json`, named the selected record. It can name
another repository's record; a repository with no record of its own must not
fail with `fresh_selection_workspace_drift` because of it.

## Rule

`workspace-checkpoints/active.json` (the global slot from before per-workspace pointers) is **one
workspace's sticky note, not a global authority**.

1. **Ownership before drift.** When a caller has no scoped pointer and the
   global slot exists, the store first checks integrity (schema, digest, path
   binding — a tampered store still fails closed for everyone), then asks
   whether the record's stable identity is this workspace. If it is not, the
   caller has **no record**: `start` reports `ready mode=fresh` with nothing
   inherited, `checkpoint create` starts an `independent` lineage. It is never
   `fresh_selection_workspace_drift` / `workspace_drift` for a stranger.
2. **Owner-only drift.** HEAD / dirty drift against the record's own workspace
   (including the v1 path check) is evaluated only for the owner. A's dirty
   tree never blocks B's lookup.
3. **Mirror only when owned.** A scoped write mirrors into the global slot only
   if the slot is absent or already belongs to the same workspace. B's `--fresh`
   or checkpoint never overwrites A's note.
4. **Retained checkpoint.** `start --fresh` reads the global slot
   as `retained_checkpoint` evidence (it is a pointer to an immutable Capsule,
   not a claim of ownership).
5. **Hook is silent when it has nothing.** `start --hook` prints nothing and
   exits 0 for `ready mode=fresh` without continuation or retained record,
   unless this workspace's world has unassigned facts or they cannot be read;
   then it prints the fresh first screen with that warning (see
   [unassigned fact feedback](task-attribution-feedback-v1.md)).

## Tests

`tests/acceptance/beta1-memory-viewer.sh` covers these rules
(`foreign_legacy_pointer_is_absent_not_drift`,
`hook_silent_when_nothing_saved_here`, `legacy_owner_still_resumes`). The
workspace-identity and selection suites locate B's selection through B's
scoped pointer, never through the global slot.
