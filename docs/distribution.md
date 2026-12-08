# Source and distribution candidates

Cord PLG provides one native task/evidence core, verification, test observations,
evaluation and evidence-backed reward projections. MCP is the agent entry.
The optional environment package supplies the declared isolated execution path;
Docker and Linux requirements belong to that package, not to every MCP user.

## Installer language

The public installer uses the first nonempty value of `LC_ALL`, `LC_MESSAGES`, and `LANG`. Chinese locales use Chinese. Other or missing locales use English, including when macOS Terminal does not set locale variables. To save a preference, run `sh install.sh TAG --lang en` or `--lang zh` with your release tag. Upgrades keep the saved choice. For one command, use `vcord --lang en doctor`. Pack builders can supply `--lang zh` or `--lang en` to set a package default.

## Buildable source

`docs/distribution-source-files.txt` enumerates this limited source candidate:
native kernel and bootstrap, locked build inputs, runtime modules, contracts,
independent consumer, and applicable checks. No Git history, private task
originals, credentials, dependency caches, or prebuilt binaries are selected.
The included CI workflow is a source reference for the privacy check; this
subset does not contain everything required to run the repository's full CI.

From the named, reviewed commit, copy only listed regular files into a new
directory, preserving executable modes. Reject aliases and missing files.
Keep the approved inventory outside that directory. Generate it from reviewed
source and independently recorded artifact hashes, not by trusting a received
archive's own inventory. Its shape is:

```json
{"schema":"cord-distribution-inventory/v1","files":{"LICENSE":"sha256:<64 lowercase hex digits>"}}
```

The example is abbreviated: every selected file, including LICENSE, NOTICE and
THIRD_PARTY_NOTICES.txt, is required. Check the extracted directory with a
trusted copy of the tool before executing any supplied code:

```sh
python3 scripts/publication-privacy.py inventory --root candidate --expected approved-inventory.json
```

This proves exact agreement with that externally approved inventory and checks
known privacy patterns. It does not authenticate the inventory's author, prove
build provenance, or grant publication rights. Hashes alone cannot establish
any of those facts.

The source build uses Python 3 and Rust 1.95.0. Acquire locked dependencies
explicitly; the subsequent build script is offline:

```sh
cargo +1.95.0 fetch --locked --manifest-path rust/Cargo.toml
sh scripts/build-native.sh --out new-native
```

The kernel and bootstrap are built together. A successful clean build proves
source buildability, not bit-for-bit reproducibility or equivalence to another
previously accepted binary. Record exact compiler, target, linker, inputs and
outputs. Do not silently replace accepted binaries with newly built ones.

## Packages

### Mac: one user entry, two architecture assets

Build the two native/bootstrap pairs from the same reviewed native inputs.
An unchanged accepted pair may be reused with its original evidence. Assemble
on the matching Mac host using the existing release builder:

```sh
sh scripts/make-release.sh --version <tag> --native accepted/cord-plg-native --out new-release
```

The operator replaces the placeholders before execution. The Mac assets are
named `vcord-<tag>-macos-x86_64.tar.gz` and
`vcord-<tag>-macos-arm64.tar.gz`, each with its own `.sha256`. Both use the
same generated `install.sh`; compare its bytes before attaching it once.
The generated `install.sh` downloads from the public repository's release,
`https://github.com/fosenai-org/vcord/releases/download/<tag>`; pass
`--release-base` only for an approved mirror, never a private source
repository. The user runs one command from the Release page:

```sh
curl -fsSL https://github.com/fosenai-org/vcord/releases/download/<tag>/install.sh | sh -s -- <tag>
```

No CPU argument is required. The installer checks Rosetta and Apple Silicon
hardware, the archive digest, the file inventory, and both actual Mach-O
architectures before invoking the existing package installer. No Linux
environment, images or evaluation fixtures are user installation prerequisites.

Mac archives add `release.json` to the 34-file core pack. It records the tag,
platform, source revision/tree where available, dirty-source status, native
input digests and package-file digests. This is a binding manifest, not an
independent provenance attestation. A source-only snapshot without Git records
unknown revision values; supply its externally approved source identity in the
release notes. Do not call a dirty candidate a frozen published source.

Keep actual macOS version and CPU in reception evidence. Mechanical Rosetta
selection tests do not establish execution on ARM64; a Mach-O minimum OS marker
does not establish support for all later versions. Record signing/quarantine
status for the actual download path. Do not instruct users to disable system
protection globally. Bind the selected source, package digests and reception
outcomes before publication. The existing one-line installer acceptance covers
download failure, wrong digest, wrong pair architecture, installed MCP
continuation, verification, export/consumption, owned upgrade and backup/restore.

Use the existing builders with an independently accepted native/bootstrap pair
appropriate for the build host:

```sh
sh scripts/make-private-pack.sh --native accepted/cord-plg-native --out new-core
python3 scripts/make-environment-pack.py --out new-environment
```

Both packages require and include the project license and notices. After
assembly, use `inventory` against the external expected list for each package.
Changed bytes, missing notices or extra files refuse the delivery check.
Retain failed output for inspection; it is not a ready release.

For the optional environment’s exported task results, see the [task experience contract](contracts/experience-task-v1.md). The fixed Flask
contract and supported host combination do not establish arbitrary-domain
judgment, whole-session freedom from drift, policy improvement or model
training. Known and unknown costs remain separate.

## Prepare a first-use delivery

Freeze one source revision and one declared target before assembling artifacts.
The core native/bootstrap pair must match the recipient's platform. The optional
environment currently declares Linux amd64 containers with Claude Code 2.1.275
and Node 22.23.3.
Do not advertise an untested platform or natural host event as supported.

Provide the following together, with actual locations and independently approved
hashes in the delivery notes. This source candidate does not supply a public
download location for them:

| Item | Acquisition and use |
|---|---|
| Core pack | Assemble with `make-private-pack.sh` and the accepted platform pair; the recipient uses its `install` and `使用手册.md` |
| Environment pack, if selected | Assemble with `make-environment-pack.py`; follow its `README.md` and use its `cord-environment` entry |
| Selected source and source companion | Copy the reviewed allowlist and applicable build inputs; provide the Linux source companion described below with the binary |
| Independent consumer | Retain the selected source tree, including `tests/bench/consume.py`, its dependencies and contracts; copying only that file is insufficient |
| Task inputs and images | The task owner supplies versioned source/instruction/feedback/material/specification and image identities; they are not bundled or fetched by either pack builder |
| External inventories | Record the complete core/environment/source file inventories outside each artifact, from reviewed source and independently accepted binaries |

For a complete Linux task, the task owner can assemble these approved inputs
into a delivery after the target-platform materials are ready. Bind the
specification to those materials and verify the resulting delivery read-only.
The component builders retain their existing scope.

Check each unpacked artifact against its external inventory using the trusted
checker shown above. Use the installed core for ordinary MCP work. To run the
optional environment, follow its fixed specification and command; the source
example's placeholder hashes are not first-use inputs. Keep secrets and private
judge materials out of the agent's source/instruction and public delivery notes.

Record first-use acceptance separately: a non-author obtains the declared
materials, installs the core, follows the supported task/repair path, saves and
recovers the same work, then exports and independently consumes its result.
Retain the exact version, outcome, known/unknown costs and cleanup result.
Author assistance that supplies a missing file is a delivery gap, not a pass.
Prior mechanical controls or an archive inventory do not establish this journey
for a new version, real-model success, or an external partner's acceptance.

## Licensing and source attribution

Project source uses Apache-2.0; see LICENSE. THIRD_PARTY_NOTICES.txt retains
notices for the default Cargo production graph, Rust 1.95.0, Zig 0.14.1 runtime
sources, LLVM libunwind/compiler-rt and glibc CRT/nonshared sources. The separate
cargo-zigbuild 0.23.4 notice is for the build tool. This conservative source
inventory does not claim every listed source survives linking or constitute an
exact post-LTO binary SBOM. Unbundled hosts, images and task dependencies retain
their own terms.

The Linux GNU build dynamically loads the system C library but can still embed
glibc startup/nonshared code. The fixed CRT selection includes `csu/init.c`,
whose LGPL notice has no linking exception. A binary release must therefore
include a matching source companion at the same download location: corresponding
Cord source and Cargo.lock, build commands, and the exact Zig 0.14.1 source
archive (including glibc sources, headers and build scripts), or a verified
complete subset. Upstream links and license text alone are not that companion.
The official archive is
`https://ziglang.org/download/0.14.1/zig-0.14.1.tar.xz` (17,787,696 bytes),
SHA-256 `237f8abcc8c3fd68c70c66cdbf63dce4fb5ad4a2e6225ac925e3d5b4c388f203`.
Verify it before use; this source archive is not the Linux compiler binary.
Keep the library's modification/relinking rights intact; no added restriction on
reverse engineering for debugging those modifications is imposed by this package.
See the included LGPL-2.1 terms and upstream component-specific exceptions.

The two previously accepted binaries retain their own hashes and build provenance.
A source build at a newer commit does not retroactively establish their inputs.
Check the selected source against the accepted build's source before reusing it.
Preparing these materials is separate from publishing a binary and its source
companion together. Actual relinking and public-source availability are not
established by an inventory pass.

Publication also requires authorization for the selected source and artifacts.
A technical candidate is not a published release or external partner acceptance.
Do not publish private Git history, old PR/CI logs or experimental originals
merely because a current source candidate passes these checks.

## Applicable checks

```sh
python3 -B tests/acceptance/test_distribution_inventory.py
python3 -B tests/acceptance/test_publication_privacy.py
python3 -B tests/acceptance/environment-experience.py --self-test
```

The consumer/reward checks that require run exports take independently pinned
external material. Those originals are not included in this source candidate.
Reusing an unchanged accepted artifact is recorded as reuse, not a new
independent model experiment. A changed artifact needs its affected evidence
reviewed; do not alter historical reports to make hashes match.

The repository delivery reader preserves the historical fixed-pack Runner scope.
That producer consumes an external pack and does not execute the pack builder.
The reader checks the current builder against its full inventory hash separately
from the historical producer's exact executed-source comparison. The sealed
metadata retains the original pack digest; the reader does not re-read that
historical pack directory. All other producer source pins, frozen source records
and raw evidence hashes remain exact. This does not establish build provenance,
re-execution or delivery of a newer pack; check newly assembled packages separately.
