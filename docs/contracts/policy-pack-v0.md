# Policy pack v0 — the injection policy as data

What the agent view gives, in what order, within
what budget, and what expires on what — is data in `bin/policies/v0.json`,
read by the native renderer at every `start
--agent` / `--hook`, and named in every projection ledger record (`policy`).

```json
{"kind":"cord-plg-policy","id":"v0","selection":"whole_items","budget_bytes":8192,
 "order":["continuation","decision","unresolved","objective","constraints","next","evidence","history","stage","summary","retained","facts"],
 "never_dropped":["continuation","unresolved"],
 "durable_fields":["objective","constraints","unresolved"],
 "tiers":{"unchanged":"fresh","elsewhere_changed":"needs_review","touched_changed":"stale","no_touched_list":"stale"},
 "next_when_code_changed":"needs_review","closure_without_evidence":"needs_review","evidence_sha_mismatch":"invalid"}
```

## Rules

- The bundled `v0.json` is the default: `start --agent` without a pack renders
  byte-identically to `--policy v0.json` (acceptance + evaluator gate prove it).
- `start --agent --policy <file>` (also `--hook`; env `CORD_PLG_POLICY`) renders
  with another pack. `--policy` is refused elsewhere.
- Validation is strict and fails closed **before anything is rendered**
  (`policy_invalid`, exit 2): every section key exactly once in `order`, the
  optional keys `previous`, `history` and `decision` at most once;
  `unresolved` must be in `never_dropped` (a pack cannot make obligations
  droppable); tags only from `fresh | needs_review | stale | invalid`;
  budget 1024–65536.
- `history` is the history index line: on a resume it says that this work's
  earlier task instructions are kept verbatim where the host records them and
  how to read them (`memory_start` `history`, `cord-plg memory history`). It
  carries no count and no excerpt. A pack that leaves `history` out of `order`
  does not show it; v0 lists it.
  <!-- check: tests/acceptance/e15-policy-pack.sh :: index_line_on_resume -->
  <!-- check: tests/acceptance/e15-policy-pack.sh :: pack_without_history_hides_index_line -->
- `selection` (optional, only `"whole_items"`):
  the bundled pack declares it. `never_dropped` then means a section's items
  are never cut and whatever is not delivered is named with its read, under a
  navigation shell that is always present — not that the whole section always
  fits. Selection order is fixed (objective, next, structure, the decision
  summary, unresolved, constraints, then the pack's order); display order
  stays the pack's. A pack without `selection` keeps the reading it had before
  the key existed (the drop order in
  [workspace-checkpoint-v3-classified-expiry.md](workspace-checkpoint-v3-classified-expiry.md)).
  The explicit key and the renderer version (`agent-projection/8`) mark the
  change; the pack id stays `v0`.
  <!-- check: tests/acceptance/e15-policy-pack.sh :: bundled_pack_selects_whole_items -->
- The pack changes only the projection: what is shown, in what order, how
  much, and which tag a code event gets. It never touches capsules, the
  store, or the drift gate.
- The installer ships `bin/policies/`; packs are read from the prefix.

## Why

Policies must be comparable and replaceable as data, so that one can be
compared with another and searched. Changing
the default is a one-line PR that has to pass the evaluator gate.

Test: `tests/acceptance/e15-policy-pack.sh`.
