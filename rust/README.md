# Native runtime

The installed command dispatches hook, start, save and MCP operations to
`cord-plg-native`. The pack includes the binary and its SHA-256 digest;
the installer records the digest and `vcord doctor` verifies it. Installation
and some management commands also use Python.

For the current installed behavior, see the [session contract](../docs/contracts/session-v1.md)
and the [MCP server contract](../docs/contracts/mcp-server-v0.md).
The history below describes the kernel at the time each component was tested.

Build the binary with `sh scripts/build-native.sh --out <new-directory>`;
build a pack with `sh scripts/make-private-pack.sh --native <new-directory>/cord-plg-native --out <new-pack>`. Cargo dependencies must already be cached: pack builds are offline.
`--native <binary>` accepts an explicitly built host-compatible artifact.
For the acceptance checks included with the source, see the [public runner instructions](../docs/public-source.md).

## Kernel slice history and retained limits

The library normalizes host tool events, recognizes existing report grammars,
and derives the factual half of a session. It also reads/writes the existing
session layout, assembles auto-save fields and reads bounded Unix stdin. The
session fact path does not infer knowledge, close obligations, or decide whether
a protected action completed. The new session writer is isolated
from shipping hooks and exercised only with temporary test prefixes.
Source behavior: `bin/lib/plg-session.py`; contract: `docs/contracts/session-v1.md`.

Candidate differences require admission before dispatch: unsafe session IDs,
symlinks and malformed metadata return errors; new files default to `0600`;
appends establish a newline after an unterminated log tail instead of losing
the next event. A failed sweep carries the IDs already marked alongside its
error; any future folding caller must consume those IDs even on failure. This
is not durable delivery if the process dies before the caller receives them,
nor a multi-file transaction or a concurrent-writer guarantee.

Unix input uses a 4 MiB observed-byte cap and serde_json's bounded nesting
depth; observed overflow or unsupported input returns the hook's existing
empty-object no-op shape. At the deadline it parses only bytes read so far;
it can accept a complete JSON prefix without EOF and cannot certify a writer's
later bytes. Deadline tests and observed-overflow tests are separate.
Numbers use arbitrary precision so large IDs are not silently rounded. These
are bounded workshop semantics, not equivalence for every Python JSON input.
The [session implementation](src/session.rs) handles storage and recovery.

The next internal seam publishes **prepared ordinary v3 capsule bytes** into
the existing content-addressed layout and scoped/compatible legacy pointers,
using the existing Python-compatible advisory lock. It validates structure,
hashes, parent lineage and an expected-parent compare-and-swap. On a caught
publication failure it restores prior pointer bytes; projection-ledger append
remains best-effort after success. It is not a transaction across SIGKILL or
power loss between pointer updates.

`checkpoint-parity` is also workshop-only. Its input is **not** an agent-facing
save API: trusted preparation must enforce installer ownership, protected
handoffs, basis, touched files, workflow, and closure. Ordinary-v3 structural
checks cannot replace those decisions. The tests intentionally use the actual
Python policy factory; this prepared-byte adapter alone does not prove a native
raw-input save path.
Legacy/fresh/provider variants outside this seam fail explicitly. Validated
workflow/closed v3 objects are now admitted at the prepared-byte storage seam;
that does not make the primitive a workflow authorizer.
Publication retains exact prepared bytes (including floats); the projection
hash encoder only accepts string/integer JSON and refuses unsupported float
encoding rather than silently generating a different digest.

The Git basis candidate obtains the seven identity fields and touched-file
digests directly from Git/filesystem, and checks ancestry or saved-blob
containment before describing basis loss/movement. `git-basis-parity` is a
workshop adapter; Git is its only external executable. It does not select
arbitrary providers, authorize saving, adjudicate workflows, or replace the
installed start path. Dataset/custom providers remain with the existing
registry. Git query failures must return errors, not certify empty changes.
For the Git observations used by the runtime, see [git_basis.rs](src/git_basis.rs).

The `prepare-parity` workshop driver now composes raw structured fields, native
Git observation, an exact selected-parent digest and existing CAS publication
for **ordinary declared saves**. Tests disable Python in the Rust child's PATH,
compare stored bytes against the Python factory, then validate with the existing
Python reader. Prefix marker recognition and protected-pointer absence are
checked twice; they are not Owner authentication or atomic protected admission.
The older `save` adapter still explicitly refuses workflow/closed parents and
phase/closure/carry-over requests. Floating metrics in integrated saves refuse.
The `save_lifecycle` adapter additionally composes phase rules with persistence:
phase refusals save the fields with unchanged phase, terminal entry closes,
explicit phase requests reopen, and unphased saves after finish start independent
work. New independent work still compares the exact selected digest and rechecks
finish under the same publication lock; it retains the prior capsule but does
not inherit its ledger delta. This is not auto/merge or installed CLI acceptance,
nor the start fresh/retained projection, archive/prune, or a memory-close wrapper.
Malformed `closed` values reject rather than inheriting Python's silent ignore;
strict spec validation is also a candidate compatibility change requiring
admission before dispatch. The lifecycle candidate also preserves a closed marker
on refused reopen and preserves workflow/history when a changed spec removes the
current phase (`workflow_spec_invalid`), correcting Python's historical silent
state loss. These are explicitly non-parity safety changes pending admission.
The current [workflow contract](../docs/contracts/workflow-v0.md) describes phase transitions.

`memory_save` now joins auto/merge, session facts, native hook state and nudge
decisions with that save path as an isolated candidate. Knowledge is inherited,
not generated from events; only an explicit evidenced merge closes an obligation.
This early test exercised the route in isolation.

`projection-parity` adds the native read-side candidate: verified selection and
Git observations feed a policy-driven UTF-8-bounded start projection. It returns
`start`, `text` and a diagnostic `record`, without appending the record or
changing selection. A `start` JSON-line request accepts `prefix`, `workspace`,
`now`, `hook` and optional `policy_path`; its only external executable is Git.
Direct touched-file bytes override unchanged Git proxy signals. Missing,
unreadable or external hashed evidence remains unknown. Obligations retain
their count and locator under compaction; an unknown core that cannot fit
refuses rather than inventing a count. Finished work is retained, not inherited.
This is not host SessionStart dispatch, a shipping CLI or a latency result.
The current [projection implementation](src/projection.rs) selects entries for the first screen.

Build from the repository root:

```sh
cargo build --locked --release --manifest-path rust/Cargo.toml
```

The `session-parity` **example** is a test-only JSON-lines adapter. It is not
installed or invoked by hooks. `tests/eval/rust_session_parity.py` invokes the
current Python implementation as oracle, comparing JSON values and exact
stage/evidence strings. The Rust child has an empty PATH. All test records
live in a temporary prefix, never in the user's installed runtime.

The shipped verifier grammars are covered by the differential corpus, not
proven equivalent for all possible inputs. Python word/space classes and
word boundaries are translated centrally; `fancy-regex` supplies the internal
lookarounds needed for Python's alphanumeric-plus-underscore boundary (Rust's
default boundary includes combining marks and excludes some numeric symbols).
Summary trimming includes Python's extra U+001C–U+001F whitespace characters.
Source pattern group extensions, unsupported class combinations, and compile
errors are explicit errors rather than silently dropped recognizers. Python
currently skips malformed regexes instead. Arbitrary Python `re` syntax and
Unicode-version equivalence remain unproven. These remaining compatibility
decisions must be resolved before production dispatch; this slice does not
redefine the public verifier contract. Non-string container representations,
oversized exit integers, symlink loops, and non-UTF-8 paths are also outside
the first event-parity slice; see explicit errors in `src/event.rs`.

Isolated callback tests cover the installed program. Verifying that Claude Code
or Codex invokes those callbacks also requires running the host.
