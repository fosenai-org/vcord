# Frozen Python reference (test oracle only)

These files are the retired Python hot path (checkpoint writer, selection
scope, start/agent renderer, host hooks, basis providers). The product no
longer ships or runs them (C8, 2026-09-30): hook, start, save and close are
native. They stay here only as the reference the parity evals compare the
native implementation against (`tests/eval/rust_checkpoint_store.py`,
`rust_hook_input.py`) and as the writer of older records for acceptance
fixtures. Do not add features here; a parity eval that no longer needs its
oracle should drop it.

The start/agent renderer (`lib/plg-agent-projection.sh`) is compared against
by nothing (L8-2): the native first screen is its own reference, pinned by the
golden fixtures in `tests/eval/fixtures/first-screen/`
(`tests/eval/rust_start_projection.py`), and the offline evaluator renders
natively. The file is kept read-only as history.

`cord-plg-hotpath.sh` is the shell entry as it was before the Python hot path
was removed (main dc9721f); `rust_session_storage.py` and
`rust_memory_auto_merge.py` read its auto/merge composers as their reference.
It is never executed.

`lib/plg-session.py` is the retired Python session/derive implementation, moved
without changing its bytes when `memory stats` moved to the native projection.
It is retained for `rust_session_parity.py`, legacy writer/fence regressions and
explicit historical performance probes. It is not shipped or a runtime fallback.

`lib/plg-workflow.py` is the retired phase adjudicator, moved without changing
its bytes when all `workflow show` selections moved to the existing native
projection. The checkpoint parity and legacy-record fixtures load it explicitly
from this oracle; it is not shipped or used to decide current eligibility.

`lib/plg_save_outcome.py` is the retired shell-side refusal observer, retained
byte-for-byte for the frozen shell/checkpoint oracle. Current refusal categories
and best-effort recording belong only to native `checkpoint_ledger`; the helper
is not shipped or used by current acceptance.

S3 freezes `lib/plg-workspace-selection-store.py` unchanged and only the unused checkpoint-ledger functions in `lib/plg-ledger-checkpoint.sh`. These are historical parity references, excluded from the pack; archive/management acceptance and native store tests validate the current owner.
