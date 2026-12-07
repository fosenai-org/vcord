#!/bin/sh
# Chain view (`task-view/v2`): a report takes what it needs of the nodes
# between a task's head and root from segments stored beside the generation
# facts, not from every original. The report is the same with a cold and a
# warm view; a warm view reads only the head and the root; a damaged original
# is the audit's to find, and a remembered failure sends the report back to
# the strict chain read.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/chain-view.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=chain-view\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/f"; git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import json, os, shutil, subprocess, sys
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
store = p / 'workspace-checkpoints'; view = store / '.task-generation-v1' / 'view-v1'
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:600]), flush=True)
def run(args, data=None, timing=False, cwd=None):
    r = subprocess.run([cli, *args], cwd=cwd or w, env=dict(env, **({'CORD_PLG_TIMING': '1'} if timing else {})),
                       input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=180)
    try: reply = json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): reply = {'raw': r.stdout[-400:], 'stderr': r.stderr[-400:]}
    lines = [json.loads(l) for l in r.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
    return r.returncode, reply, (lines[-1].get('counters', {}) if lines else {})
def report():
    return run(['--json', 'memory', 'report'], timing=True)
def capsule(sha):
    return json.loads((store / sha[7:] / 'capsule.json').read_text())

run(['start', '--hook'], dict(session_id='s-1', cwd=str(w), hook_event_name='SessionStart', source='startup'))
rc, r, _ = run(['--json', 'memory', 'save'], dict(objective='ship it', constraints=[], stage='started',
                unresolved=['first obligation'], evidenceRefs=[], next='go'))
assert rc == 0, r
# Seventy more saves: obligations are added, closed with evidence, and one
# name comes back and is closed again. The chain crosses a segment (64).
open_items = ['first obligation']
for i in range(1, 71):
    data = {'stage_note': f'step {i}'}
    if i % 3 == 0:
        name = 'recurring obligation' if i % 9 == 0 else f'obligation {i}'
        if name not in open_items:
            data['unresolved_add'] = [name]; open_items.append(name)
    elif i % 3 == 2 and open_items:
        data['unresolved_done'] = [{'index': 0, 'evidence': {'locator': 'f', 'note': f'done at {i}'}}]; open_items.pop(0)
    rc, r, _ = run(['--json', 'memory', 'save', '--merge'], data)
    assert rc == 0 and r.get('result') == 'pass', (i, r)
head = r['capsule_sha256']
chain = []; cur = head
while cur:
    c = capsule(cur); chain.append(cur)
    cur = c['lineage'].get('parent_capsule_sha256') if c['lineage']['kind'] in ('resume', 'join') else None
check('fixture_crosses_a_segment', len(chain) == 71 and view.is_dir(), [len(chain), view.is_dir()])

# The same report, whatever the view's state.
rc, warm, wc = report()
check('warm_view_reads_only_head_and_root', rc == 0 and wc.get('view.hits') == 1
      and wc.get('capsule.query_reads', 0) <= 2, wc)
shutil.rmtree(view)
rc2, cold, cc = report()
check('cold_view_reads_the_whole_chain', rc2 == 0 and 'view.hits' not in cc
      and cc.get('capsule.query_reads', 0) >= len(chain), cc)
check('cold_and_warm_reports_are_equal', warm == cold and warm.get('work', {}).get('checkpoints') == 71
      and warm.get('result_part', {}).get('obligations', {}).get('closed', 0) >= 10,
      [k for k in set(warm) | set(cold) if warm.get(k) != cold.get(k)])
rc3, again, ac = report()
check('the_strict_read_settles_the_view', rc3 == 0 and again == cold and ac.get('view.hits') == 1, ac)

# A publication extends the view: the next report is warm at once.
rc, r, _ = run(['--json', 'memory', 'save', '--merge'], {'stage_note': 'one more'})
rc, extended, ec = report()
check('publication_extends_the_view', rc == 0 and ec.get('view.hits') == 1 and extended['work']['checkpoints'] == 72, ec)

# The relation history reads every node whole: never from the view.
rc, hist, hc = run(['--json', 'memory', 'history', '--relation', 'r0.1'], timing=True)
check('relation_history_reads_whole_nodes', 'view.hits' not in hc and hc.get('capsule.query_reads', 0) >= 72, [rc, hc])

# A sealed segment that was changed is not the one its referrer names.
segment = view / (chain[71 - 64][7:] + '.json')
genuine = segment.read_bytes()
body = json.loads(genuine)
body['body']['entries'] = body['body']['entries'][:-1]
segment.write_bytes(json.dumps(body).encode()); segment.chmod(0o600)
rc, tampered, tc = report()
check('changed_segment_falls_back_to_the_strict_read', rc == 0 and 'view.hits' not in tc
      and tampered == extended, tc)
check('the_strict_read_repairs_the_segment', segment.read_bytes() == genuine)

# A damaged original under a warm view: the report still answers; the audit
# finds it; with the failure remembered the report reads strictly and fails;
# with the original back and a passing audit it answers again.
victim = store / chain[30][7:] / 'capsule.json'
kept = victim.read_bytes(); victim.unlink()
rc, over, oc = report()
check('warm_view_answers_over_a_missing_original', rc == 0 and oc.get('view.hits') == 1 and over == extended, oc)
rc, a, _ = run(['--json', 'memory', 'audit-generation'])
check('generation_audit_finds_the_missing_original', rc != 0 and a.get('result') != 'pass', a)
rc, failed, fc = report()
check('after_a_failed_audit_the_report_is_not_answered_from_the_view', rc != 0 and 'view.hits' not in fc
      and failed.get('result') != 'pass', [failed, fc])
victim.write_bytes(kept); victim.chmod(0o600)
rc, a, _ = run(['--json', 'memory', 'audit-generation'])
check('audit_passes_with_the_original_back', rc == 0 and a.get('result') == 'pass', a)
rc, back, bc = report()
check('after_a_passing_audit_the_report_is_the_same', rc == 0 and back == extended, bc)

# A view rewritten in itself is found by the audit, which names the repair.
current = sorted(view.glob('*.json'), key=lambda f: json.loads(f.read_text())['body']['nodes'])[-1]
doc = json.loads(current.read_text()); doc['body']['open'] = ['never there']
import hashlib
doc['sha256'] = 'sha256:' + hashlib.sha256(json.dumps(doc['body'], separators=(',', ':'), sort_keys=True).encode()).hexdigest()
current.write_bytes(json.dumps(doc, separators=(',', ':'), sort_keys=True).encode()); current.chmod(0o600)
rc, a, _ = run(['--json', 'memory', 'audit-generation'])
check('audit_finds_a_rewritten_view_and_names_the_repair', rc != 0 and 'view_body_mismatch' in json.dumps(a)
      and 'view-v1' in json.dumps(a), a)
shutil.rmtree(view)
rc, a, _ = run(['--json', 'memory', 'audit-generation'])
rc2, healed, _ = report()
check('removing_the_view_and_auditing_recovers', rc == 0 and a.get('result') == 'pass' and rc2 == 0 and healed == extended, a)
rc, g, _ = run(['--json', 'memory', 'gc', '--dry-run'])
check('inventory_accepts_a_store_with_a_view', rc == 0 and view.is_dir() and any(view.iterdir()), g)

# Register that same real history, then exercise the registered report reader.
rc, selected, _ = run(['--json', 'start'])
assert rc == 0, selected
work_id = selected['task']['work_id']
selected_head = selected['continuation']['capsule_sha256']
registration = ['--json', '--work-id', work_id, 'memory', 'register-task',
                '--workspace', str(w), '--expected-capsule', selected_head]
rc, plan, _ = run([*registration, '--dry-run'])
assert rc == 0, plan
rc, registered, _ = run([*registration, '--apply-plan', plan['plan_sha256']])
assert rc == 0, registered
for i in range(3):
    rc, saved, _ = run(['--json', '--work-id', work_id, 'memory', 'save', '--merge'],
                       {'stage_note': f'registered step {i}'})
    assert rc == 0, saved
registered_head = saved['capsule_sha256']
registered_nodes = []
cur = registered_head
while cur:
    node = capsule(cur); registered_nodes.append(cur)
    cur = node['lineage'].get('parent_capsule_sha256') if node['lineage']['kind'] in ('resume', 'join') else None
def registered_report(cwd=None):
    return run(['--json', '--work-id', work_id, 'memory', 'report'], timing=True, cwd=cwd)
rc, settled, _ = registered_report()
assert rc == 0, settled
rc, registered_warm, rw = registered_report()
check('registered_membership_uses_warm_chain_view', rc == 0 and rw.get('view.hits') == 1
      and rw.get('capsule.query_reads', 0) <= 2 and len(registered_nodes) > 64, rw)
shutil.rmtree(view)
rc, registered_cold, rcounters = registered_report()
check('registered_membership_matches_strict_originals', rc == 0 and registered_cold == registered_warm
      and 'view.hits' not in rcounters and rcounters.get('capsule.query_reads', 0) >= len(registered_nodes), rcounters)

# Keep the body well formed and resealed, but remove one ancestor's membership.
body_path = view / (registered_head[7:] + '.json')
doc = json.loads(body_path.read_text())
kept_member = json.loads(json.dumps(doc['body']['entries'][0][4]))
assert kept_member.get('workspace_identity')
del doc['body']['entries'][0][4]['workspace_identity']
if doc['body']['entries'][1][4] is None:
    doc['body']['entries'][1][4] = kept_member
def write_view(path, doc):
    doc['sha256'] = 'sha256:' + hashlib.sha256(json.dumps(doc['body'], separators=(',', ':'), sort_keys=True).encode()).hexdigest()
    path.write_bytes(json.dumps(doc, separators=(',', ':'), sort_keys=True).encode())
    path.chmod(0o600)
write_view(body_path, doc)
rc, reread, reread_counts = registered_report()
check('registered_membership_refusal_rereads_originals', rc == 0 and reread == registered_warm
      and reread_counts.get('view.membership_rereads') == 1, reread_counts)
rc, repaired, repaired_counts = registered_report()
check('registered_membership_strict_read_repairs_view', rc == 0 and repaired == registered_warm
      and repaired_counts.get('view.hits') == 1 and 'view.membership_rereads' not in repaired_counts, repaired_counts)

# Proofs and the caller's current repository attachment are never cached away.
proof_digest = capsule(registered_head)['task_address']['proof_sha256']
proof = store / 'registration-proofs' / 'v1' / proof_digest[7:] / 'proof.json'
original_proof = proof.read_bytes()
try:
    proof.write_bytes(b'{broken\n')
    rc, bad_proof, _ = registered_report()
    check('registered_report_rechecks_registration_proof', rc != 0 and 'result_part' not in bad_proof, bad_proof)
finally:
    proof.write_bytes(original_proof); proof.chmod(0o600)
foreign = b / 'unrelated'; foreign.mkdir()
for args in [('init', '-q'), ('config', 'user.name', 'fixture'), ('config', 'user.email', 'fixture@example.invalid')]:
    subprocess.run(['git', '-C', str(foreign), *args], check=True, capture_output=True)
(foreign / 'f').write_text('different repository\n')
subprocess.run(['git', '-C', str(foreign), 'add', 'f'], check=True, capture_output=True)
subprocess.run(['git', '-C', str(foreign), 'commit', '-qm', 'foreign'], check=True, capture_output=True)
rc, foreign_report, _ = registered_report(foreign)
check('registered_report_rechecks_current_attachment', rc != 0 and 'result_part' not in foreign_report, foreign_report)

# Display may use warm derived facts, but an export still needs all originals.
victim = store / registered_nodes[20][7:] / 'capsule.json'
original = victim.read_bytes()
try:
    victim.unlink()
    rc, displayed, dc = registered_report()
    check('registered_warm_report_keeps_display_only_boundary', rc == 0 and displayed == registered_warm
          and dc.get('view.hits') == 1, dc)
    rc, exported, _ = run(['--json', '--work-id', work_id, 'memory', 'export',
                           '--experience', '--with-text', str(b / 'missing-original-export.jsonl')])
    check('registered_experience_requires_originals', rc != 0, exported)
    rc, audited, _ = run(['--json', 'memory', 'audit-generation'])
    check('registered_generation_audit_finds_missing_original', rc != 0 and audited.get('result') != 'pass', audited)
finally:
    victim.write_bytes(original); victim.chmod(0o600)
shutil.rmtree(view)
rc, audited, _ = run(['--json', 'memory', 'audit-generation'])
rc2, recovered, _ = registered_report()
check('registered_originals_and_audit_restore_report', rc == 0 and audited.get('result') == 'pass'
      and rc2 == 0 and recovered == registered_warm, audited)

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}', flush=True)
sys.exit(0 if all(checks) else 1)
PY
