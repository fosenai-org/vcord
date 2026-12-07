#!/bin/sh
# Basis providers (P1): the code-bound half of a continuation answers to a basis.
# git is the default; a directory holding cord-basis.json (dataset manifest) uses
# the dataset provider with no git at all. Scope, lineage, drift, expiry, ledger
# and projection are provider-agnostic; git behaviour is unchanged.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-basis.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; DS="$BOX/dataset-x"; DS2="$BOX/dataset-y"
mkdir -p "$PREFIX/home" "$DS" "$DS2"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
manifest() { # dir dataset_id version schema files...
  python3 - "$@" <<'PY'
import hashlib,json,os,sys
d,did,ver,schema=sys.argv[1:5]; files=sys.argv[5:]
def h(p): return "sha256:"+hashlib.sha256(open(p,"rb").read()).hexdigest()
json.dump({"kind":"cord-dataset-manifest","dataset_id":did,"version":ver,"schema_version":schema,
           "files":[{"path":f,"sha256":h(os.path.join(d,f))} for f in files]},open(os.path.join(d,"cord-basis.json"),"w"),indent=1)
PY
}
printf 'id,label\n1,pos\n2,neg\n' >"$DS/train.csv"; printf 'id,label\n3,pos\n' >"$DS/holdout.csv"
manifest "$DS" oncology-labels 2026-09-16.1 anno-v2 train.csv holdout.csv

# no git anywhere in DS: fresh start works
check no_git_in_dataset sh -c '! git -C "$1" rev-parse --is-inside-work-tree >/dev/null 2>&1' _ "$DS"
(cd "$DS" && "$CLI" --json start) >"$BOX/s0.json"
check dataset_fresh_start python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="ready" and o["mode"]=="fresh"' "$BOX/s0.json"

# checkpoint records the provider; identity keys are the same seven
printf '%s' '{"objective":"clean to anno-v2","constraints":["holdout untouched"],"stage":"60%","unresolved":["QC signoff pending"],"evidenceRefs":[{"locator":"train.csv","note":"pass 1"}],"next":"rows 61-100"}' \
  | (cd "$DS" && "$CLI" --json checkpoint create) >"$BOX/c1.json"
CAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/c1.json")
check dataset_capsule_provider python3 - "$CAP" <<'PY'
import json,sys; c=json.load(open(sys.argv[1])); i=c["workspace_identity"]
assert c["basis_provider"]=="dataset" and i["branch_ref"]=="refs/basis/schema/anno-v2" and len(i["head"])==40
assert set(i)=={"repository_common_dir","repository_fingerprint","workspace","worktree_git_dir","branch_ref","head","dirty_fingerprint"}
assert i["worktree_git_dir"].endswith("cord-basis.json")
PY
(cd "$DS" && "$CLI" start --agent) >"$BOX/r1.md"
check dataset_resume_fresh_tags sh -c 'grep -q "^- mode: resume$" "$1" && grep -q "^- basis: dataset .* (same)$" "$1" && grep -q "^## Fresh dataset facts" "$1" && grep -q "^- files_diverged_from_manifest: 0$" "$1"' _ "$BOX/r1.md"

# re-cleaning a file without republishing the manifest = the basis moved (dirty): resume, evidence/stage stale, obligations fresh
printf 'id,label\n1,pos\n2,pos\n' >"$DS/train.csv"
set +e; (cd "$DS" && "$CLI" start --agent) >"$BOX/r2.md" 2>&1; ec2=$?; set -e
check recleaned_is_resume sh -c 'test "$1" -eq 0 && grep -q "^- basis: dataset .* (same); state changed since checkpoint$" "$2"' _ "$ec2" "$BOX/r2.md"
check recleaned_obligation_fresh grep -q '^### Unresolved obligations (never dropped) — fresh$' "$BOX/r2.md"
check recleaned_evidence_stale grep -q '^- stale: train.csv' "$BOX/r2.md"
check recleaned_files_diverged grep -q '^- files_diverged_from_manifest: 1$' "$BOX/r2.md"

# D1: publishing a new dataset version is a moved basis, not a lost one: the
# task resumes, obligations stay fresh, what was concluded against the old
# version is stale; versions carry no order.
manifest "$DS" oncology-labels 2026-09-16.2 anno-v2 train.csv holdout.csv
set +e; (cd "$DS" && "$CLI" start --agent) >"$BOX/r3.md" 2>&1; ec3=$?; set -e
check new_version_resumes_with_obligations_fresh sh -c 'test "$1" -eq 0 && grep -q "^- mode: resume$" "$2" && grep -q "^### Unresolved obligations (never dropped) — fresh$" "$2" && ! grep -q "^- reason: workspace_head_drift$" "$2"' _ "$ec3" "$BOX/r3.md"
check new_version_basis_line grep -q '^- basis: dataset .* → now .* (moved)' "$BOX/r3.md"
check new_version_marks_evidence_stale sh -c 'grep -q "^- stale: " "$1" || grep -q "— stale" "$1"' _ "$BOX/r3.md"
# a save that only changes the next step carries stage and evidence unchanged:
# they stay concluded on the earlier version (not re-checked), twice over; a new
# stage declaration is current, the evidence it did not touch is not
printf '%s' '{"next":"continue discussion only"}' | (cd "$DS" && "$CLI" --json memory save --merge) >/dev/null
(cd "$DS" && "$CLI" start --agent) >"$BOX/r3b.md" 2>&1 || true
check unrelated_save_keeps_stage_unverified sh -c 'grep -q "^### Stage (inherited) — stale$" "$1" && grep -q "^- note: concluded on an earlier basis" "$1" && ! grep -q "^### Stage (inherited) — fresh$" "$1"' _ "$BOX/r3b.md"
check unrelated_save_keeps_evidence_unverified sh -c 'grep -q "^- stale: train.csv" "$1" && ! grep -q "^- fresh: train.csv" "$1"' _ "$BOX/r3b.md"
printf '%s' '{"next":"still only talking"}' | (cd "$DS" && "$CLI" --json memory save --merge) >/dev/null
(cd "$DS" && "$CLI" start --agent) >"$BOX/r3c.md" 2>&1 || true
check second_unrelated_save_keeps_both_unverified sh -c 'grep -q "^### Stage (inherited) — stale$" "$1" && grep -q "^- stale: train.csv" "$1"' _ "$BOX/r3c.md"
printf '%s' '{"stage_note":"re-read rows 1-60 against 2026-09-16.2"}' | (cd "$DS" && "$CLI" --json memory save --merge) >/dev/null
(cd "$DS" && "$CLI" start --agent) >"$BOX/r3d.md" 2>&1 || true
check new_stage_is_current_old_evidence_is_not sh -c 'grep -q "^### Stage — fresh$" "$1" && grep -q "^- stale: train.csv" "$1" && ! grep -q "^### Stage (inherited)" "$1"' _ "$BOX/r3d.md"
# closing an obligation appends its evidence: the entries before it were not re-checked and stay so
printf '%s' '{"unresolved_done":[{"text":"QC signoff pending","evidence":{"locator":"holdout.csv","note":"signed off"}}]}' | (cd "$DS" && "$CLI" --json memory save --merge) >/dev/null
(cd "$DS" && "$CLI" start --agent) >"$BOX/r3f.md" 2>&1 || true
check closing_an_obligation_does_not_refresh_earlier_evidence sh -c 'grep -q "^- stale: train.csv" "$1" && ! grep -q "^- fresh: train.csv" "$1" && grep -q "holdout.csv — signed off" "$1"' _ "$BOX/r3f.md"
printf '%s' '{"evidenceRefs":[{"locator":"train.csv","note":"pass 2 on 2026-09-16.2"}]}' | (cd "$DS" && "$CLI" --json memory save --merge) >/dev/null
(cd "$DS" && "$CLI" start --agent) >"$BOX/r3e.md" 2>&1 || true
check new_evidence_is_current grep -q '^- fresh: train.csv — pass 2' "$BOX/r3e.md"
manifest "$DS" oncology-labels 2026-09-16.2 anno-v3 train.csv holdout.csv
set +e; (cd "$DS" && "$CLI" start --agent) >"$BOX/r4.md" 2>&1; ec4=$?; set -e
check schema_bump_is_moved_not_lost sh -c 'test "$1" -eq 0 && grep -q "^- mode: resume$" "$2" && grep -q "(moved)" "$2"' _ "$ec4" "$BOX/r4.md"
# a file the manifest does not list is not the basis (checked at the same version, after a save there)
printf '%s' '{"stage_note":"worked against 2026-09-16.2 / anno-v3"}' | (cd "$DS" && "$CLI" --json memory save --merge) >/dev/null
printf 'scratch\n' >"$DS/notes.txt"
(cd "$DS" && "$CLI" start --agent) >"$BOX/r6.md" 2>&1 || true
check unlisted_file_change_is_no_basis_change sh -c 'grep -q "^- basis: dataset .* (same)$" "$1" && ! grep -q "state changed since checkpoint" "$1"' _ "$BOX/r6.md"
# republish the first version with its original content: a version this task already worked against is a rollback, said as such
printf 'id,label\n1,pos\n2,neg\n' >"$DS/train.csv"
manifest "$DS" oncology-labels 2026-09-16.1 anno-v2 train.csv holdout.csv
set +e; (cd "$DS" && "$CLI" start --agent) >"$BOX/r5.md" 2>&1; set -e
check earlier_version_is_said_to_be_a_rollback grep -q 'seen earlier in this task (a rollback' "$BOX/r5.md"
# another dataset at the same path is not this task's resource
manifest "$DS" other-labels 2026-09-16.1 anno-v2 train.csv holdout.csv
set +e; (cd "$DS" && "$CLI" --json start) >"$BOX/r7.json" 2>/dev/null; set -e
check other_dataset_at_same_path_is_identity_drift python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="failed" and o["reason_class"]=="workspace_identity_drift"' "$BOX/r7.json"
manifest "$DS" oncology-labels 2026-09-16.1 anno-v2 train.csv holdout.csv

# a second dataset gets its own scope; the first is untouched
printf 'a\n' >"$DS2/d.csv"; manifest "$DS2" other-set 1 s1 d.csv
(cd "$DS2" && "$CLI" --json start --fresh) >/dev/null
printf '%s' '{"stage_note":"other"}' | (cd "$DS2" && "$CLI" --json memory save --merge) >"$BOX/c2.json"
check second_dataset_pass python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["result"]=="pass"' "$BOX/c2.json"
(cd "$DS2" && "$CLI" memory ls) >"$BOX/ls.out"
check ls_lists_both_datasets sh -c 'grep -q "dataset-x$" "$1" && grep -q "dataset-y$" "$1"' _ "$BOX/ls.out"

# invalid manifest fails closed; symlinked manifest is not a basis
printf '{"kind":"nope"}' >"$DS2/cord-basis.json"
set +e; (cd "$DS2" && "$CLI" --json start) >"$BOX/bad.json" 2>&1; bec=$?; set -e
check invalid_manifest_fails_closed sh -c 'test "$1" -ne 0 && grep -q basis_manifest_invalid "$2"' _ "$bec" "$BOX/bad.json"
DS3="$BOX/dataset-z"; mkdir -p "$DS3"; ln -s "$DS/cord-basis.json" "$DS3/cord-basis.json"
set +e; (cd "$DS3" && "$CLI" --json start) >"$BOX/sym.json" 2>&1; sec=$?; set -e
check symlinked_manifest_not_a_basis sh -c 'test "$1" -ne 0 && grep -q workspace_not_git "$2"' _ "$sec" "$BOX/sym.json"

# ledger records the basis
check ledger_records_basis sh -c 'grep -q "\"basis\":\"dataset\"" "$1"' _ "$PREFIX/ledger/projections.jsonl"
check provider_names_no_host sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1"' _ "$ROOT/rust/src/dataset_basis.rs"

# Providers are compiled in (git, dataset). A provider file dropped into the
# prefix is never executed: the directory is judged by its own manifest only.
mkdir -p "$PREFIX/bin/lib/providers"
cat >"$PREFIX/bin/lib/providers/fixture.py" <<'EOF2'
NAME = "fixture"
PRIORITY = 5
raise SystemExit("provider files must never be executed")
EOF2
FX="$BOX/fixture-ws"; mkdir -p "$FX"; printf '1\n' >"$FX/cord-fixture-basis"; printf 'x\n' >"$FX/cord-basis.json"
set +e
printf '{"objective":"fx","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n"}' | (cd "$FX" && "$CLI" --json memory save) >"$BOX/fx.json" 2>&1
fxc=$?
set -e
check provider_file_not_executed sh -c 'test "$1" -ne 0 && grep -q basis_manifest_invalid "$2" && ! grep -q "must never be executed" "$2"' _ "$fxc" "$BOX/fx.json"
check provider_file_saves_nothing sh -c '! grep -rq "cord-fixture-basis\|\"fixture\"" "$1/workspace-checkpoints"' _ "$PREFIX"

# Exercise the actual MCP projection on fresh connections, including the
# supported combination of a dataset manifest and a Git checkout at its root.
check mcp_basis_create_save_restore_and_legal_edits python3 - "$BOX" "$CLI" <<'PY'
import hashlib, json, subprocess, sys
from pathlib import Path
box, cli = Path(sys.argv[1]), sys.argv[2]
calls = []
def mcp(work, name, **arguments):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call', params={
                    'name': name, 'arguments': dict(workspace=str(work), **arguments)})]
    p = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True,
                       input=''.join(json.dumps(m) + '\n' for m in messages), timeout=25)
    reply = next(json.loads(s) for s in p.stdout.splitlines() if json.loads(s).get('id') == 1)
    calls.append(dict(work=work.name, tool=name, arguments=arguments,
                      rc=p.returncode, reply=reply, stderr=p.stderr))
    (box / 'mcp-basis-calls.json').write_text(json.dumps(calls, indent=2))
    assert p.returncode == 0 and 'error' not in reply, reply
    result = reply.get('result', {})
    assert not result.get('isError'), reply
    return result['structuredContent'], '\n'.join(
        item['text'] for item in result.get('content', []) if item.get('type') == 'text')
for kind in ('git', 'dataset', 'mixed'):
    work = box / ('mcp-' + kind)
    work.mkdir()
    (work / 'f').write_text('original\n')
    if kind != 'git':
        (work / 'cord-basis.json').write_text(json.dumps({
            'kind': 'cord-dataset-manifest', 'dataset_id': kind,
            'version': '1', 'schema_version': 'labels-v1', 'files': [{
                'path': 'f', 'sha256': 'sha256:' + hashlib.sha256((work / 'f').read_bytes()).hexdigest()}]}))
    if kind != 'dataset':
        for args in (['init', '-q'], ['config', 'user.email', 'test@example.invalid'],
                     ['config', 'user.name', 'Contract fixture'], ['add', '.'], ['commit', '-qm', 'fixture']):
            subprocess.run(['git', *args], cwd=work, check=True)
    created, _ = mcp(work, 'memory_start', new_task=True)
    wid = created['work_id']
    fields = dict(objective='Preserve the whole goal', constraints=['Keep unrelated records'],
                  stage='Evidence pending', unresolved=['Independent review'],
                  evidenceRefs=[{'locator': 'f', 'sha256': 'sha256:' +
                                 hashlib.sha256((work / 'f').read_bytes()).hexdigest()}],
                  next='Continue the declared task')
    saved, _ = mcp(work, 'memory_save', work_id=wid, fields=fields)
    assert saved['result'] == 'pass' and saved['work_id'] == wid
    recovered, fresh_text = mcp(work, 'memory_start', work_id=wid)
    assert recovered['mode'] == 'resume' and recovered['work_id'] == wid
    assert recovered['continuation']['capsule_sha256'] == saved['capsule_sha256']
    assert '- fresh: f' in fresh_text, fresh_text
    (work / 'f').write_text('legitimate later edit\n')
    edited, text = mcp(work, 'memory_start', work_id=wid)
    assert edited['mode'] == 'resume', edited
    assert edited['continuation']['capsule_sha256'] == saved['capsule_sha256']
    assert 'Independent review' in text and '- invalid: f' in text, text
    resaved, _ = mcp(work, 'memory_save', work_id=wid, stage_note='Legitimate edit saved')
    assert resaved['result'] == 'pass', resaved
    continued, after_save = mcp(work, 'memory_start', work_id=wid)
    assert continued['continuation']['capsule_sha256'] == resaved['capsule_sha256']
    assert 'Independent review' in after_save and '- invalid: f' in after_save, after_save
    print('ok mcp_' + kind + '_fresh_connection_and_later_edit')
PY

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
