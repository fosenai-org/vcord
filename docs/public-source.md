# Public source candidate

`docs/public-source-files.txt` lists every file of the public checkout
candidate: the product, its build and packaging scripts, current user
documentation, and the checks admitted for public review with everything they
need. `docs/distribution-source-files.txt` remains the smaller buildable
subset described in `distribution.md`.

`tests/acceptance/public/checks.txt` lists the admitted checks. A check is
admitted on its own, when all of these hold:

- it passes in a copy that holds only the listed files;
- every file it needs is listed and may be published;
- it checks the product itself, not an evaluation or an optional environment;
- the full private runner or the native session acceptance script runs it too.

Not admitted: evaluation and optional-environment checks, internal evidence
tools, and checks that read recorded run originals. Recorded run originals
and internal records are never listed.

Make a copy at a reviewed revision and run the admitted checks in it:

```sh
python3 tests/acceptance/public/closure.py copy --rev <commit> --out ../public-candidate
cd ../public-candidate
PLG_TEST_NATIVE_DIR=<directory with cord-plg-native> sh tests/acceptance/public/run.sh
```

Pack checks share one package assembled from the selected native binaries. The file-session
check also builds the two parity examples with locked offline Cargo dependencies in the
run's own target directory. This requires the Rust toolchain even with a prebuilt native.

Run `python3 tests/acceptance/public/closure.py private-checks` to reconcile public
contract references whose tests are outside the snapshot. The tab-separated
`tests/acceptance/public/private-checks.txt` records the contract, paragraph fingerprint,
test path, check name (or `-`), occurrence count and reason. These rows carry no public
execution result. Changes to their reasons require review.

Without `PLG_TEST_NATIVE_DIR` the runner builds the native binary first
(Rust 1.95.0, see `distribution.md`). The runner ends with
`summary pass=<n> failed=0` only when every admitted check passed.

`python3 tests/acceptance/public/closure.py gaps` reads the listed code and
prints any unlisted file it names or imports when it loads. It is a fast guard,
not proof; only the run in a copy shows that nothing is missing. The guard does
not see:

- a path built at run time, or named relative to the repository root without
  its top directory;
- an import made inside a function that loading calls;
- the module search path: a module beside the importer is taken as the one it
  loads, and otherwise any fully listed provider on the module path is
  accepted.

It can also report a file that is only named, for example an output written
next to a tracked file of the same name. `tests/acceptance/public/mentions.txt`
records, with a reason, each such name that is not a dependency.

`copy --rev` reads the list as committed at that revision, so the copy is the
candidate reviewed there.
