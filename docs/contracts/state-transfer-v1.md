# Explicit state transfer for linear Git tasks

A management caller can carry an explicitly selected, published task between
local clones, then explicitly adopt it in the receiving [world](verification-events-v1.md#world). Git transports
immutable bytes; native checkpoint publication remains the selection authority.
This contract covers linear tasks. It does not migrate active task families,
merge competing goals, convey remote trust, or exempt verification.
<!-- check: tests/acceptance/state-transfer.py -->

## Public management entry

`cord-plg --json memory transfer` reads one JSON object from standard input.
It is for an operator or automation choosing exact published state. It adds no
MCP tool, background synchronization, ordinary-start hook or automatic upload.
Only export accepts `--work-id`; import and adopt obtain the task from the
validated source capsule; both require an unbound management process (no
`CORD_PLG_WORK_ID`). A process-bound task cannot be overridden by a different
explicit export task.
<!-- check: tests/acceptance/state-transfer.py -->

Export takes `kind: "export"`, `expected_source` (a full `sha256:` digest),
`ref` (`refs/cord/local/<writer>/<work_id>`, with a 32-lowercase-hex writer),
and `expected_ref` (the prior full Git OID, or null for creation). The explicit
work ID and selected source must agree. Source state must be a published linear
Git task on its current clean code HEAD. This version supports a first hop only.
Any fork/join/adopt edge or related child
makes this version refuse; it never truncates that relationship into a linear
success. The complete admitted ancestor closure is transported, with unchanged
capsule bytes and SHA-256 identities.
<!-- check: tests/acceptance/state-transfer.py -->

A successful response includes `source` and `git_oid`. Updating the writer ref
uses the expected old OID, with no blind overwrite. An exact ref is required; a
child ref with that name as its prefix cannot satisfy an existing-ref lookup. Repeating an unchanged
source at the same ref reuses the existing commit and creates no new capsule.
A stale selected source or ref expectation refuses. Transport failure does not
roll back a successful checkpoint publication or advance session coverage.
<!-- check: tests/acceptance/state-transfer.py -->

The caller fetches that exact ref separately when wanted. For example, for two
local clones and IDs returned by the CLI:

```sh
git -C CLONE_B fetch --no-tags CLONE_A \
  refs/cord/local/WRITER/WORK_ID:refs/cord/incoming/WRITER/WORK_ID
```

This is an explicit local Git operation, not permission to share real user
state with a public remote. Capsule text and identity can contain private
material and absolute source paths. Original bytes are preserved, not redacted.
No repository file, including `.cord/share`, automatically authorizes export.
Every Git invocation made by native transfer is local-only: lazy fetching is
disabled, protocols (including file) are forbidden, and fsmonitor, repository
hooks and commit signing are disabled. Inspection, export, import and adoption
never run those repository-configured commands or fetch a missing object. The
operator's separate explicit local fetch is outside that native invocation.
Raw sessions, prompts, caches and verification output files are excluded from
the transport tree and its reachable commit history. A caller's unrelated Git commands are outside this contract.
<!-- check: tests/acceptance/state-transfer.py -->

## Transport format and admission

The Git tree contains exactly one regular `transfer.json` blob. Its versioned
JSON envelope contains `schema_version`, `source`, and a `capsules` map from
full capsule digest to original UTF-8 bytes represented as a JSON string.
Capsules are not parsed and reserialized to calculate their identity. The
transport limit is 256 objects, 8 MiB of raw object bytes and 16 MiB of encoded
envelope. Missing dependencies, mismatched hashes, surplus objects, unexpected
paths, extra blobs and symlinks refuse admission. The entire reachable Git history is bounded to 256 commits, each with at most
one parent and the same strict one-blob tree shape. Every historical capsule
set must be a subset of the current explicitly authorized closure; a valid tip
cannot carry unrelated code, private objects or extra earlier capsules. Export
checks this history even when an existing tip could otherwise be reused. Every
commit is at most 4096 bytes and must match this exact raw form, with the single
parent line omitted for a root (placeholders are full lowercase Git OIDs):
<!-- check: tests/acceptance/state-transfer.py -->

```text
tree TREE_OID
parent PARENT_OID
author Cord <cord@example.invalid> 0 +0000
committer Cord <cord@example.invalid> 0 +0000

Cord state transfer v1
```

There is one final newline, no extra headers, and no caller-selected message,
author, timestamp or signature. Native export writes these bytes using Git's
commit-object hashing entry; repository commit configuration cannot supply
private metadata. Graph validation remains native.
<!-- check: tests/acceptance/state-transfer.py -->

Import takes `{"kind":"import","git_oid":"FULL_40_HEX_OID"}` and reads an
already available local Git object. It returns `source` and `objects`, storing
verified immutable objects without registering a task or moving any selection.
Repeated import is idempotent. Importing into an empty destination is not
permission to select the foreign object. Local and incoming vcord refs, whether
loose or packed, do not alter code identity or its roots-cache dependency;
actual changes to code roots still invalidate that identity.
<!-- check: tests/acceptance/state-transfer.py -->

## Explicit native adoption

### Registered task compatibility

A capsule closure that carries a repository task address (`task_address`; see
repo-task-addressing-v1) uses `cord-plg-state-transfer/v2`: the original
three envelope fields plus `registration_proofs`, mapping each referenced
proof digest to its exact original UTF-8 bytes. The proof set is exactly the
union of capsule address references. Capsules and distinct proofs share the
object and raw-byte limits above; proof objects retain their individual format
limit. Every transport ancestor's capsule and proof bytes must also be a
subset of the selected closure. Closures without an address emit v1.
Old v1 readers reject the additional envelope field before importing anything.
<!-- check: tests/acceptance/state-transfer.py :: registered_wire_has_exact_proof_closure -->

Import validates the entire capsule/proof set and every lineage edge before
writing immutable objects. Imported proofs live only in
`imported-registration-proofs/v1/<digest>/proof.json`; they carry no source
pointer backup, repository selection, retirement fence, prompt or worker.
Only historical validation can read this directory. Exact repository selection,
navigation and publication still require local registration proofs. A corrupt,
unsafe or mismatched local proof cannot fall back to an imported copy.
Semantic rejection writes no capsule or proof. Storage interruption may retain
an immutable, unselected subset for retry; it never grants task selection.
Inventory validates imported proof layout and all references, including archived
capsules. Capsule pruning does not delete proof objects or local source backups.
<!-- check: tests/acceptance/state-transfer.py -->

Explicit adoption removes the source `task_address`, preserving the original
cross-world adoption checks and work ID. The receiver is a writable,
location-scoped explicit task, not a repository-registered head. Ordinary saves
remain location-scoped until a separate registration. The adopt edge stops task
membership; source ancestry remains verified provenance, not local authorization
or current verification. A later registration must preserve that boundary.
An already adopted source returns idempotently, including after registration;
an unrelated registered head conflicts. Locked publication refuses a shadow
location head if a repository registration has appeared meanwhile.
This does not expand fork/join/adopt/project-context export support.
<!-- check: tests/acceptance/state-transfer.py :: adopt_exits_registration_domain -->
<!-- check: tests/acceptance/state-transfer.py :: adopt_can_register_in_receiver -->
<!-- check: tests/acceptance/state-transfer.py :: adopt_after_registration_remains_idempotent -->

Adopt takes `kind: "adopt"`, `source` (the imported capsule digest) and an explicit
installed `workflow_spec`, such as `delivery-stage/v0`. The native observed Git
root supplies the receiving identity and workflow declaration, even when invoked
from a subdirectory. A subdirectory default or override cannot substitute its
workflow for the actual root's declaration; an explicit mismatching spec refuses.
Both worlds must be clean
Git workspaces at the same code HEAD for this version. The receiving world
retains its actual native identity; the original capsule, source identity,
work ID, bytes and complete admitted lineage remain intact.
<!-- check: tests/acceptance/state-transfer.py -->

Native adoption publishes a new capsule for the same work ID through the
existing locked publisher. Its adoption edge names the original source digest;
this is a narrowly admitted same-task cross-world edge, not permission for
ordinary resume/fork/join edges to cross worlds. Objective, constraints, open
obligations and next action survive. Stage and evidence references become unknown, the summary
is neutral, any source `closed` marker is removed, and the explicitly selected
local workflow begins at its initial phase. Source verification records are not
transported or counted as receiving-world executions or current evidence.
<!-- check: tests/acceptance/state-transfer.py -->

Only the first receiving selection can be created. A different already-selected
source refuses instead of overwriting local responsibilities. Two competing
adoptions cannot both replace the same selection. Retrying the same source,
including after subsequent local saves, preserves the current descendant and
creates no replacement capsule. Original imported candidates remain available
for inspection; this version does not decide their semantic conflict.
<!-- check: tests/acceptance/state-transfer.py -->

A source pass or terminal phase cannot make the receiving workflow complete.
The receiving task must run its required native verification and satisfy its
own current obligations before phase advancement and completion. An unavailable
or invalid local workflow, dirty world, different HEAD, unsupported relationship
or conflicting selection is a refusal, never a fallback to the default task.
<!-- check: tests/acceptance/state-transfer.py -->

## Acceptance and bounded meaning

The state-transfer acceptance suite installs an
existing pack into two fresh isolated prefixes and exercises two local clones.
It records original replies and synthetic malformed Git objects. It does not
build, contact public remotes, run models, use containers, alter an existing
installation, or edit published checkpoint files. Failures retain the directory.
<!-- check: tests/acceptance/state-transfer.py -->

The acceptance covers the full export, fetch, import, explicit-adopt and local
verification path; exact-byte closure; retry after local progress; selected
source/ref compare-and-swap; competing adoption; refusal to count a source's
pass; malformed content;
fork/join and unreturned-child refusal; process binding, hooks/signing, exact
ref lookup, subdirectory/root workflow binding, fsmonitor suppression and bounded
canonical Git history; and loose/packed metadata isolation with a
real-code-root negative control. A pass establishes this bounded linear-task
path. General task-family migration, automatic merge, signed trust, remote
verification reuse and arbitrary cross-world workflows remain outside it. This
fixture does not create a promisor partial clone or exercise a missing-object
lazy fetch; that runtime boundary is explicitly `not_run`, rather than inferred
from the local-clone pass.
<!-- check: tests/acceptance/state-transfer.py -->
