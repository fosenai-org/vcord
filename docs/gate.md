# Merge gate: `cord-plg gate`

An agent can skip `verify`. It cannot skip the merge. `cord-plg gate` runs in
CI as a required check. It judges only what CI can see for itself, and it
trusts no local record.

1. **The declared checks cannot be weakened quietly.** `.cord/verify.json`, as
   committed, is compared with the merge base.
   - Removing a check, changing its command or effective scope is a *widening*. A widening
     fails unless a human approves it.
   - Adding a check is not a widening.
2. **CI runs every declared check itself.** The rules are the same as the
   `verify` tool's: both call `rust/src/verification.rs`, whose process
   execution is owned by `verification_process.rs`:
   - the real exit code decides;
   - `pipefail` is on, so `cmd | tail` cannot hide a failure;
   - the full output is hashed;
   - the process group is killed when the check ends or times out.
3. **It fails closed.** Each of these is a failure with its reason, never a
   silent pass:
   - no declared checks;
   - an unreadable or malformed file;
   - uncommitted changes to tracked files;
   - a merge base that cannot be resolved.
   - a missing native verifier or an incomplete/contradictory native receipt.

The gate uses the bundled `bin/cord-plg-native`, or the explicit path in
`CORD_PLG_GATE_NATIVE`. From a source checkout, build that checkout with
`scripts/build-native.sh --out <new-directory>` and set the variable to its
`cord-plg-native`. It never searches PATH for a global installation or falls
back to a Python executor. No user prefix or task registration is needed.

Gate calls use the native CLI's stateless policy: every check runs fresh,
without managed routing, cache reuse or task-event writes. These CI receipts
do not confer completion eligibility on a Cord task. Ordinary MCP verification
retains its task binding, cache reuse and public-request idempotency.

```json
{"commands": {"unit": "pytest -q", "lint": "ruff check ."}}
```

The gate and local verification share native declaration parsing. A command may
also be `{"run":"pytest -q","scope":"full"}`; omitted scope or `"focused"`
has the same meaning as the string form. Mixing these forms is supported.
Changing only the representation needs no approval. Adding a check, including
the first declaration in a project, is allowed and the new check actually runs.
Declaring `full` does not enable verification tiers; those remain opt-in.

Local verification by ID keeps its existing behavior for unrelated malformed
entries. The gate checks the entire committed file and refuses any invalid
entry, including empty IDs, unsupported scope or unknown object fields.
Its private `verification-plan` native transport reads the two Git documents
and compares their normalized meaning without an installed prefix or task writes.
The gate still owns Git/base selection and approval, and always executes the
current checks through stateless native verification.

## GitHub Actions

Check out full history, so the merge base resolves. Pass approval from a
label. Then make the job a required status check in branch protection.

```yaml
on:
  pull_request:
    types: [opened, synchronize, reopened, labeled, unlabeled]
jobs:
  cord-gate:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      # Supply a trusted Cord pack for this platform, keeping its bin layout.
      - run: python3 path/to/cord-pack/bin/lib/plg-gate.py
        env:
          CORD_GATE_APPROVED: ${{ contains(github.event.pull_request.labels.*.name, 'cord-approved-widening') }}
```

The base defaults to `$GITHUB_BASE_REF` (tried as `origin/<ref>`, then as
`<ref>`), then `origin/HEAD`, then `origin/main`. Pass `--base` to choose it.

## Options and output

- `--approved` / `CORD_GATE_APPROVED=true`: a human approved the widenings.
- `--timeout SECONDS`: the limit per check (default 900, at most 3600).
- `--json`: one JSON object with `result`, `base`, `head`, `widenings`,
  `checks` (command, exit code, output digest, duration, output tail) and
  `reasons`.
- Under GitHub Actions a table is appended to the step summary.
- TERM/INT to the gate propagates to the active native verifier, which cleans
  up its command process group; the gate starts no subsequent check.

Exit codes: `0` pass, `1` failed, `2` usage.

## Not yet

- Local git hooks can be bypassed with `--no-verify`. They are reminders
  only, so the gate lives server side.
- Open obligations blocking a merge, and signed local `verify` receipts
  trusted instead of re-run, need Cord's records to travel with the
  repository. That is planned, not implemented.
