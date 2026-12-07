# Contributing to vcord

Thank you for helping. This page says how to build and check a change, where
each kind of logic lives, and what a pull request needs.

## Before you start

- For a change in behaviour, open an issue first and describe what a user or an
  agent would see differently. Documentation fixes and small bug fixes can go
  straight to a pull request.
- Keep one change per pull request.

## Build and check

You need Python 3, Git and Rust 1.95.0
(see [distribution](docs/distribution.md) for fetching locked dependencies).

```sh
cargo fmt --manifest-path rust/Cargo.toml -- --check
cargo test --locked --manifest-path rust/Cargo.toml
sh tests/acceptance/public/run.sh
```

The acceptance runner builds the native binary first unless
`PLG_TEST_NATIVE_DIR` names a directory that holds `cord-plg-native`. It works
in its own temporary home directory, so it does not touch your installation.
It ends with `summary pass=<n> failed=0` only when every admitted check passed;
[public source](docs/public-source.md) explains which checks are admitted and
why.

In the pull request, say what you ran and its result, and name anything you
did not run.

## Where logic lives

- **Native core (Rust, `rust/src`).** Hooks, start, save, verify, the MCP
  server, reports and everything that needs verification, basis, session or
  checkpoint logic. Each piece of logic has one implementation; do not add a
  second copy in Python or shell.
- **Installation and management (`bin/`, `install.sh`, `scripts/`).** Shell and
  Python that install, diagnose and dispatch to the native binary.
- **Tests and tools (`tests/`).** Python and shell. They are never shipped as
  product logic.

## Contracts

`docs/contracts/` states what the product promises. A paragraph that says
*must*, *never* or *refuse* names the test that judges it, or says why it
cannot be judged yet:

```markdown
<!-- check: tests/acceptance/example.sh :: name_of_the_check -->
<!-- waiver: why this cannot be judged yet -->
```

A change in behaviour updates the contract and its check in the same pull
request. The maintainers keep a record of every anchored paragraph and its
check; editing checked text, dropping a check or adding a waiver is reviewed as
a change to what the project promises.

Changes to the bundled default policy (`bin/policies/v0.json`) or to what the
first screen shows must also pass the maintainers' offline evaluation before
release. The evaluator and its baseline are maintained privately, so a
maintainer runs it for your pull request.

## What not to commit

Credentials, personal paths or account names, private data, and recorded
originals of experiments or agent runs. Keep evidence summaries short in the
pull request description.

## License

By contributing, you agree that your contribution is licensed under the
[Apache License 2.0](LICENSE), as section 5 of the license describes.
