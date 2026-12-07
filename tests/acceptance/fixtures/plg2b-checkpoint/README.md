# PLG-2B B0 synthetic checkpoint fixtures

Data-only contract fixtures. Not a product validator, compiler, or
second operation truth.

`./check-fixtures.sh` checks inventory, strict single JSON, required
top-level metadata, allowed `expected_disposition`, object shapes, the
two fixed single-variable pairs, and input-determinism: the same
canonical `checkpoint_candidate + fresh_native_facts` fingerprint must
not map to two expected outputs.

Not a product validator/compiler.
Fixture parse pass != B1 RED or product pass.

`accepted-current.json` is B1-minimum plus envelope-only
`schema_version`. It has no `capsule_id`. Owner instruction identity is
`active_instruction_ref` / `supersedes_instruction_refs[]`.

Single-variable negatives:

- `instruction-superseded.json` — only instruction refs differ
- `authorization-boundary.json` — only fresh `authorization_boundary` differs;
  `only_next` stays the accepted `action show` command

Compare with `compare-single-variable.py`.

Values are synthetic. No private keys, real Owner identity, personal
home paths, or private raw logs.
