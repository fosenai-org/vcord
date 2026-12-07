#!/bin/sh
# W5 step 5: replay across the retention window. The words that set a relation
# the user later revoked do not set it again, by the same event, a rewritten
# text, a subset of its paths or another spelling; a genuinely new instruction
# does, once the revocation was observable to its session. A confirmation
# source is consumed once across the task's complete history; a history that
# cannot be read refuses and names the diagnostic exit; an agent's retract is
# not a revocation; another task's revocation does not reach here.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/structure-replay.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work/docs" "$BOX/work/tests"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=structure-replay\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/docs/a.md"; printf 'y\n' >"$BOX/work/tests/t.py"; git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import hashlib, json, os, shutil, subprocess, sys
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:500]), flush=True)
def run(args, data=None, extra=None):
    r = subprocess.run([cli, *args], cwd=w, env=dict(env, **(extra or {})), input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=120)
    try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
def hook(sub, sid, **payload):
    return run(['hook', sub], dict(session_id=sid, cwd=str(w), **payload))[1]
def start(sid, **extra):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup', **extra))[1]
def prompt(sid, text, **extra):
    return hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text, **extra)
def display(sid, delta, message, turn='t-1'):
    out = hook('message-display', sid, hook_event_name='MessageDisplay', turn_id=turn, message_id=message, index=0, final=True, delta=delta)
    return (out.get('hookSpecificOutput') or {}).get('displayContent') if isinstance(out, dict) else None
def save(data, work=None):
    args = ['--json'] + (['--work-id', work] if work else []) + ['memory', 'save', '--merge']
    return run(args, data)
def post_save(sid, reply, use):
    return hook('post-tool', sid, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save', tool_use_id=use,
                tool_input={'workspace': str(w)}, tool_response={'structuredContent': reply})
def saved(sid, data, use):
    rc, reply = save(data)
    if rc == 0 and reply.get('result') == 'pass':
        post_save(sid, reply, use)
    return rc, reply
def capsule(sha):
    return json.loads((p / 'workspace-checkpoints' / sha[7:] / 'capsule.json').read_text())
def selected(work=None):
    rc, st = run(['--json'] + (['--work-id', work] if work else []) + ['start'])
    return st.get('continuation', {}).get('capsule_sha256')
def structure(work=None):
    cur = selected(work)
    return capsule(cur).get('structure', {}) if cur else {}
def rel(rid, work=None):
    return next((r for r in structure(work).get('relations', []) if r['id'] == rid), {})
def revision(work=None):
    return structure(work).get('revision', 0)
def delta(*changes, **kw):
    return {'structure_delta': {'read_revision': kw.get('rev', revision(kw.get('work'))), 'changes': list(changes)}}
def refused(reply, reason):
    return reply.get('result') != 'pass' and reason in json.dumps(reply)
def cool():
    # Drop the task's history facts: the next authorizing change reads the chain strictly.
    shutil.rmtree(p / 'workspace-checkpoints' / '.task-generation-v1' / 'history-v1', ignore_errors=True)
def timed(data):
    r = subprocess.run([cli, '--json', 'memory', 'save', '--merge'], cwd=w, env=dict(env, CORD_PLG_TIMING='1'), input=json.dumps(data), text=True, capture_output=True, timeout=120)
    timing = [json.loads(l) for l in r.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
    return r, (timing[-1].get('counters', {}) if timing else {})
def newest(reply):
    rs = capsule(reply['capsule_sha256'])['structure']['relations']
    return rs[-1]['id']
def pad(n):
    # n ordinary structure revisions (agent proposals) to push a revocation out of the retained window.
    for i in range(n):
        rc, r = save(delta({'kind': 'suggestion', 'text': f'pad {revision()}'}))
        assert rc == 0, r

A = 'session-a'
start(A)

# --- R1/R2: the same event cannot set the relation again; the same words said again, after the revocation, can.
prompt(A, 'Keep the public API stable.')
rc, r = save(delta({'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'}))
api = newest(r)
check('user_words_set_relation_with_a_placed_source', rc == 0 and rel(api)['accepted'] == 'accepted' and rel(api)['source'].get('session') == A and isinstance(rel(api)['source'].get('line'), int), rel(api))
prompt(A, 'Drop the API requirement.')
rc, r = save(delta({'op': 'revoke', 'target': api, 'quote': 'Drop the API requirement.'}))
check('user_words_revoke_with_a_placed_source', rc == 0 and rel(api)['accepted'] == 'revoked' and rel(api)['revoked']['source'].get('session') == A and isinstance(rel(api)['revoked']['source'].get('line'), int), rel(api))
# Controlled pre-position capsule shapes, each in its own copied prefix.
# Rehash only the fixture capsule; no production migration or source fabrication.
original_p, original_cli, original_env = p, cli, env
legacy_head = r['capsule_sha256']
for missing in (False, True):
    p = b / ('legacy-missing' if missing else 'legacy-present')
    shutil.copytree(original_p, p)
    legacy = capsule(legacy_head)
    old = next(x for x in legacy['structure']['relations'] if x['id'] == api)
    for source in (old['source'], old['revoked']['source']):
        source.pop('session', None); source.pop('line', None)
    raw = (json.dumps(legacy, ensure_ascii=False, sort_keys=True, separators=(',', ':')) + '\n').encode()
    digest = 'sha256:' + hashlib.sha256(raw).hexdigest()
    target = p / 'workspace-checkpoints' / digest[7:] / 'capsule.json'
    target.parent.mkdir(mode=0o700); target.write_bytes(raw); target.chmod(0o600)
    for pointer in (p / 'workspace-checkpoints').rglob('active.json'):
        value = json.loads(pointer.read_text())
        if value.get('capsule_sha256') == legacy_head:
            value['capsule_sha256'] = digest
        if value.get('capsule_sha256'):
            value['capsule_path'] = str(p / 'workspace-checkpoints' / value['capsule_sha256'][7:] / 'capsule.json')
        pointer.write_text(json.dumps(value)); pointer.chmod(0o600)
    if missing:
        events = p / 'sessions' / A / 'events.jsonl'
        lines = events.read_text().splitlines(True)
        events.write_text(''.join(l for l in lines if not (
            json.loads(l).get('kind') == 'prompt' and json.loads(l).get('text') == 'Keep the public API stable.')))
    cli = str(p / 'bin/cord-plg')
    env = dict(original_env, CORD_PLG_PREFIX=str(p), HOME=str(p / 'home'))
    B = 'legacy-new-session'
    # Record a verified current-capsule observation, then a new same-text prompt.
    start(B)
    rc, receipt = save({'next': 'observe revocation'})
    assert rc == 0, receipt
    post_save(B, receipt, 'observe-legacy')
    prompt(B, 'Keep the public API stable.')
    before = selected()
    rc, result = save(delta({'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'}))
    if missing:
        check('missing_old_source_is_unknown_not_a_proven_replay', refused(result, 'structure_source_unlocatable:0') and selected() == before, result)
    else:
        check('located_old_source_allows_observed_new_same_words', rc == 0 and result.get('result') == 'pass', result)
p, cli, env = original_p, original_cli, original_env

rc, x = save(delta({'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'}))
check('same_event_does_not_set_it_again', refused(x, 'structure_quote_revoked:0'), x)
rc, x = save(delta({'kind': 'requirement', 'text': 'Public API must not change (rewritten)', 'quote': 'Keep the public API stable.'}))
check('rewritten_text_from_the_same_event_is_refused', refused(x, 'structure_quote_revoked:0'), x)
prompt(A, 'Keep the public API stable.')
rc, r = save(delta({'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'}))
api2 = newest(r) if rc == 0 else None
check('same_words_said_again_after_the_revocation_set_it', rc == 0 and rel(api2)['accepted'] == 'accepted' and rel(api2)['source']['line'] > rel(api)['revoked']['source']['line'], r)

# --- R3: the revocation leaves the snapshot's retained window; the history still refuses the same event.
prompt(A, 'Drop it again.')
rc, r = save(delta({'op': 'revoke', 'target': api2, 'quote': 'Drop it again.'}))
assert rc == 0, r
pad(4)
check('revocation_pruned_from_the_snapshot', rel(api2) == {} and rel(api) == {}, [rel(api2), rel(api)])
rc, x = save(delta({'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'}))
check('pruned_revocation_still_refuses_the_same_event', refused(x, 'structure_quote_revoked:0'), x)
prompt(A, 'Keep the public API stable.')
rc, r = save(delta({'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'}))
check('new_words_after_a_pruned_revocation_set_it', rc == 0 and rel(newest(r))['accepted'] == 'accepted', r)

# --- R4: a lifted boundary cannot come back as a subset or another spelling of its paths from the same words.
prompt(A, 'Do not modify docs/ and tests/.')
rc, r = save(delta({'kind': 'boundary', 'text': 'No edits under docs or tests', 'quote': 'Do not modify docs/ and tests/.', 'paths': ['docs/', 'tests/']}))
bnd = newest(r)
check('path_boundary_in_force', rc == 0 and rel(bnd)['accepted'] == 'accepted' and rel(bnd).get('mapping', {}).get('status') == 'verified', rel(bnd))
prompt(A, f'lift {bnd}')
rc, r = save(delta({'op': 'revoke', 'target': bnd, 'quote': f'lift {bnd}'}))
check('boundary_lifted', rc == 0 and rel(bnd)['accepted'] == 'revoked', r)
rc, x = save(delta({'kind': 'boundary', 'text': 'No edits under docs', 'quote': 'Do not modify docs/ and tests/.', 'paths': ['docs/']}))
check('path_subset_from_the_same_words_is_refused', refused(x, 'structure_quote_revoked:0'), x)
rc, x = save(delta({'kind': 'boundary', 'text': 'No edits under tests', 'quote': 'Do not modify docs/ and tests/.', 'paths': ['tests/**']}))
check('path_spelling_from_the_same_words_is_refused', refused(x, 'structure_quote_revoked:0'), x)
rc, x = save(delta({'kind': 'boundary', 'text': 'No edits under docs', 'quote': 'Do not modify docs/ and tests/.', 'paths': ['docs/sub/']}))
# A path the clause does not name would only be proposed; a path proposal from the user's words asks
# before an edit, so the lifted words do not bring it back under the lifted directory either.
check('unverified_path_from_the_same_words_is_refused', refused(x, 'structure_quote_revoked:0'), x)

# --- R5: one message, two clauses; revoking one leaves the other's authority.
prompt(A, 'Keep headers sorted. Keep docs in sync.')
rc, r = save(delta({'kind': 'requirement', 'text': 'Sorted headers', 'quote': 'Keep headers sorted.'}, {'kind': 'requirement', 'text': 'Docs in sync', 'quote': 'Keep docs in sync.'}))
c1, c2 = f'r{revision()}.1', f'r{revision()}.2'
check('two_clauses_registered', rc == 0 and rel(c1)['accepted'] == 'accepted' and rel(c2)['accepted'] == 'accepted', r)
prompt(A, 'Drop the sorted headers clause.')
rc, r = save(delta({'op': 'revoke', 'target': c1, 'quote': 'Drop the sorted headers clause.'}))
assert rc == 0, r
rc, x = save(delta({'kind': 'requirement', 'text': 'Headers sorted (again)', 'quote': 'Keep headers sorted.'}))
check('revoked_clause_cannot_be_reread_from_the_same_message', refused(x, 'structure_quote_revoked:0'), x)
rc, r = save(delta({'kind': 'requirement', 'text': 'Docs kept in sync (restated)', 'quote': 'Keep docs in sync.'}))
check('other_clause_of_the_same_message_keeps_its_authority', rc == 0 and rel(newest(r))['accepted'] == 'accepted', r)

# --- R6: an agent's retract is not the user's revocation.
rc, r = save(delta({'kind': 'requirement', 'text': 'Use tabs'}))
prop = newest(r)
rc, r = save(delta({'op': 'retract', 'target': prop}))
check('agent_retracted_its_proposal', rc == 0 and rel(prop)['accepted'] == 'revoked' and rel(prop)['revoked']['op'] == 'retract', rel(prop))
prompt(A, 'Use tabs.')
rc, r = save(delta({'kind': 'requirement', 'text': 'Use tabs', 'quote': 'Use tabs.'}))
check('retract_does_not_block_the_users_later_words', rc == 0 and rel(newest(r))['accepted'] == 'accepted', r)

# --- R7: another session: the same words are a new instruction only after that session observed the revocation.
prompt(A, 'Log quietly.')
rc, r = save(delta({'kind': 'requirement', 'text': 'Quiet logs', 'quote': 'Log quietly.'}))
quiet = newest(r)
B = 'session-b'
start(B)  # a SessionStart record alone is no observation of a capsule
prompt(A, 'Stop requiring quiet logs.')
rc, r = save(delta({'op': 'revoke', 'target': quiet, 'quote': 'Stop requiring quiet logs.'}))
assert rc == 0 and rel(quiet)['accepted'] == 'revoked', r
prompt(B, 'Log quietly.')
rc, x = save(delta({'kind': 'requirement', 'text': 'Quiet logs', 'quote': 'Log quietly.'}))
check('same_words_in_a_session_that_did_not_see_the_revocation_are_refused', refused(x, 'structure_revocation_unobserved:0'), x)
# The session observes the capsule holding the revocation: a verified start receipt (W5 §38.2).
out = subprocess.run([cli, '--json', 'start'], cwd=w, env=env, text=True, capture_output=True)
hook('post-tool', B, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='bash-start-b', tool_input={'command': 'cord-plg --json start'},
     tool_response={'stdout': out.stdout, 'stderr': '', 'exit_code': 0})
prompt(B, 'Log quietly.')
rc, r = save(delta({'kind': 'requirement', 'text': 'Quiet logs', 'quote': 'Log quietly.'}))
check('same_words_after_the_session_observed_the_revocation_set_it', rc == 0 and rel(newest(r))['accepted'] == 'accepted' and rel(newest(r))['source']['session'] == B, r)

# --- R8: another task's revocation does not reach this task.
rc, created = run(['--json', 'start', '--new-task'])
other = created.get('work_id')
save({'objective': 'other'}, work=other)
O = 'session-other'
start(O, work_id=other)
prompt(O, 'Use spaces.', work_id=other)
rc, r = save(delta({'kind': 'requirement', 'text': 'Use spaces', 'quote': 'Use spaces.'}, work=other), work=other)
sp = newest(r)
prompt(O, 'Drop spaces.', work_id=other)
rc, r = save(delta({'op': 'revoke', 'target': sp, 'quote': 'Drop spaces.'}, work=other), work=other)
check('other_task_revoked_its_relation', rc == 0 and rel(sp, other)['accepted'] == 'revoked', r)
prompt(A, 'Use spaces.')
rc, r = save(delta({'kind': 'requirement', 'text': 'Use spaces', 'quote': 'Use spaces.'}))
check('other_tasks_revocation_does_not_reach_this_task', rc == 0 and rel(newest(r))['accepted'] == 'accepted', r)

# --- R9: a confirmed proposal, revoked, then the same reading approved anew by a new message.
rc, r = saved(A, delta({'kind': 'requirement', 'text': 'Keep the changelog current'}), 'u-add-cl')
cl = newest(r)
display(A, f'My reading.\n\nCord proposal: {cl}\n', message='m-cl')
prompt(A, '同意')
rc, r = saved(A, delta({'op': 'approve', 'target': cl, 'quote': '同意'}), 'u-approve-cl')
check('approval_puts_the_reading_in_force', rc == 0 and rel(cl)['accepted'] == 'accepted' and rel(cl)['confirmed']['method'] == 'approval', r)
prompt(A, 'Drop the changelog requirement.')
rc, r = save(delta({'op': 'revoke', 'target': cl, 'quote': 'Drop the changelog requirement.'}))
assert rc == 0, r
rc, r = saved(A, delta({'kind': 'requirement', 'text': 'Keep the changelog current'}), 'u-add-cl2')
cl2 = newest(r)
display(A, f'My reading again.\n\nCord proposal: {cl2}\n', message='m-cl2')
prompt(A, '同意')
rc, r = saved(A, delta({'op': 'approve', 'target': cl2, 'quote': '同意'}), 'u-approve-cl2')
check('new_approval_after_the_revocation_puts_it_in_force_again', rc == 0 and rel(cl2)['accepted'] == 'accepted', r)
rc, r = saved(A, delta({'kind': 'requirement', 'text': 'Third reading'}), 'u-add-3')
third = newest(r)
display(A, f'Third.\n\nCord proposal: {third}\n', message='m-3')
rc, x = save(delta({'op': 'approve', 'target': third, 'quote': '同意'}))
check('stale_approval_cannot_approve_a_later_proposal', refused(x, 'structure_approve_ambiguous:0') and rel(third)['accepted'] == 'proposed', x)
# The history read is counted (F4): an authorizing change set reports the chain nodes and bytes it read.
# Without history facts that is every original of the task.
cool()
prompt(A, 'Keep the README current.')
expected_bytes = 0
current = selected()
while current:
    source = p / 'workspace-checkpoints' / current[7:] / 'capsule.json'
    expected_bytes += source.stat().st_size
    c = json.loads(source.read_bytes())
    current = c['lineage'].get('parent_capsule_sha256') if c['lineage']['kind'] in ('resume', 'join') else None
r = subprocess.run([cli, '--json', 'memory', 'save', '--merge'], cwd=w, env=dict(env, CORD_PLG_TIMING='1'), input=json.dumps(delta({'kind': 'requirement', 'text': 'README current', 'quote': 'Keep the README current.'})), text=True, capture_output=True, timeout=120)
timing = [json.loads(l) for l in r.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
counters = timing[-1].get('counters', {}) if timing else {}
check('history_bytes_are_original_bytes_including_newlines', counters.get('structure.history_bytes') == expected_bytes, counters)
check('history_read_is_counted', r.returncode == 0 and counters.get('structure.history_nodes', 0) > 0 and counters.get('structure.history_bytes', 0) > 0, counters)
r = subprocess.run([cli, '--json', 'memory', 'save', '--merge'], cwd=w, env=dict(env, CORD_PLG_TIMING='1'), input=json.dumps({'next': 'plain progress'}), text=True, capture_output=True, timeout=120)
timing = [json.loads(l) for l in r.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
counters = timing[-1].get('counters', {}) if timing else {}
check('ordinary_save_reads_no_history', r.returncode == 0 and 'structure.history_nodes' not in counters, counters)
# The strict read left the task's history facts behind: the next authorizing
# change is answered by them, with no original read for the history.
prompt(A, 'Keep the NOTICE current.')
r, counters = timed(delta({'kind': 'requirement', 'text': 'NOTICE current', 'quote': 'Keep the NOTICE current.'}))
check('warm_history_facts_answer_without_reading_originals', r.returncode == 0 and counters.get('history.fact_hits') == 1
      and 'structure.history_nodes' not in counters and 'history.fact_fallbacks' not in counters, counters)

# --- R10: a history that cannot be read to the root refuses authorizing changes, and only those.
head = selected()
chain = []
cur = head
while cur:
    c = capsule(cur); chain.append(cur); cur = c['lineage'].get('parent_capsule_sha256')
victim = chain[len(chain) // 2]
path = p / 'workspace-checkpoints' / victim[7:] / 'capsule.json'
original = path.read_bytes()
prompt(A, 'Keep tests green.')  # recorded while the history is whole
path.write_bytes(original.replace(b'"structure"', b'"strukture"', 1))
cool()  # no facts: the history is the originals
rc, x = save(delta({'kind': 'requirement', 'text': 'Tests green', 'quote': 'Keep tests green.'}))
check('damaged_history_refuses_an_authorizing_change', refused(x, 'structure_history_unavailable:0'), x)
rc, r = save({'next': 'ordinary progress'})
check('ordinary_save_does_not_read_the_history', rc == 0 and r.get('result') == 'pass', r)
rc, a = run(['--json', 'memory', 'audit-structure'])
check('audit_exit_names_the_damage', a.get('result') != 'pass' and 'digest_mismatch' in json.dumps(a), a)
path.write_bytes(original)
rc, r = save(delta({'kind': 'requirement', 'text': 'Tests green', 'quote': 'Keep tests green.'}))
check('restored_history_admits_the_change', rc == 0 and rel(newest(r))['accepted'] == 'accepted', r)

# --- R10: authorization never reads an incomplete history as a clean one. The
# proposal was observed in a capsule; an ancestor between that capsule and the
# current head is unreadable, so membership cannot be established: the approval
# is refused, not admitted. With the ancestor back, the same approval sets it.
C = 'session-c'
start(C)
rc, r = saved(C, delta({'kind': 'requirement', 'text': 'Keep the README current'}), 'u-add-rm')
rm = newest(r)
rc, r1 = save({'stage_note': 'history gap 1'}); assert rc == 0, r1
rc, r2 = save({'stage_note': 'history gap 2'}); assert rc == 0, r2
rc, r3 = save({'stage_note': 'history gap 3'}); assert rc == 0, r3
display(C, f'My reading.\n\nCord proposal: {rm}\n', message='m-rm')
gap = p / 'workspace-checkpoints' / r1['capsule_sha256'][7:] / 'capsule.json'
kept = gap.read_bytes(); gap.unlink()
cool()  # no facts: the history is the originals
prompt(C, '同意')
head_before = selected()
rc, x = saved(C, delta({'op': 'approve', 'target': rm, 'quote': '同意'}), 'u-approve-rm-gap')
gap.write_bytes(kept); gap.chmod(0o600)
check('approval_over_unreadable_history_is_refused', x.get('result') != 'pass' and selected() == head_before
      and rel(rm).get('accepted') != 'accepted' and refused(x, 'structure_history_unavailable'), x)
display(C, f'My reading, shown again.\n\nCord proposal: {rm}\n', message='m-rm-2', turn='t-2')
prompt(C, '同意')
rc, x = saved(C, delta({'op': 'approve', 'target': rm, 'quote': '同意'}), 'u-approve-rm')
check('same_approval_with_history_restored_sets_it', rc == 0 and rel(rm)['accepted'] == 'accepted', x)

# --- R11: the exact confirmation, where the proposal was provided only by a
# save receipt (a capsule the session observed, no display). Whether that
# capsule belongs to this task is a history walk too: over an unreadable
# ancestor it is refused, and with the ancestor back the same command confirms.
import re
rc, r = saved(C, delta({'kind': 'requirement', 'text': 'Keep the LICENSE current'}), 'u-add-lic')
lic = newest(r)
D = 'session-d'
start(D)
shown = json.dumps(prompt(D, 'Status?'), ensure_ascii=False)
at = shown.find(f'[{lic}]')
m = re.search(r'confirm (work-[0-9a-f]+) (sha256:[0-9a-f]{64})', shown[at:]) if at >= 0 else None
assert m, shown[-1500:]
command = f'confirm {m.group(1)} {m.group(2)}'
rc, g1 = save({'stage_note': 'history gap 4'}); assert rc == 0, g1
rc, g2 = save({'stage_note': 'history gap 5'}); assert rc == 0, g2
rc, g3 = save({'stage_note': 'history gap 6'}); assert rc == 0, g3
gap = p / 'workspace-checkpoints' / g1['capsule_sha256'][7:] / 'capsule.json'
kept = gap.read_bytes(); gap.unlink()
prompt(C, command)
head_before = selected()
rc, x = saved(C, delta({'op': 'confirm', 'target': lic, 'quote': command}), 'u-confirm-lic-gap')
gap.write_bytes(kept); gap.chmod(0o600)
check('exact_confirm_over_unreadable_history_is_refused', x.get('result') != 'pass' and selected() == head_before
      and rel(lic).get('accepted') != 'accepted', x)
prompt(C, command)
rc, x = saved(C, delta({'op': 'confirm', 'target': lic, 'quote': command}), 'u-confirm-lic')
check('same_exact_confirm_with_history_restored_sets_it', rc == 0 and rel(lic)['accepted'] == 'accepted'
      and rel(lic)['confirmed']['method'] == 'exact', x)

# --- R12: history facts. Warm facts answer an authorizing change without
# rereading the originals, so a damaged original is the audit's to find; once
# the audit has failed, facts are not used: the change is read strictly and
# refused until the original is back and the audit passes.
E = 'session-e'
start(E)
prompt(E, 'Keep the AUTHORS current.')
prompt(E, 'Keep the CREDITS current.')
head = selected(); chain = []; cur = head
while cur:
    c = capsule(cur); chain.append(cur); cur = c['lineage'].get('parent_capsule_sha256')
victim = p / 'workspace-checkpoints' / chain[len(chain) // 2][7:] / 'capsule.json'
kept = victim.read_bytes(); victim.unlink()
r, counters = timed(delta({'kind': 'requirement', 'text': 'AUTHORS current', 'quote': 'Keep the AUTHORS current.'}))
check('warm_facts_admit_a_change_over_a_missing_original', r.returncode == 0 and counters.get('history.fact_hits') == 1, [r.stdout[-300:], counters])
rev = revision(); head_before = selected()  # read before the audit fails: a failed audit also stops `start`
rc, a = run(['--json', 'memory', 'audit-generation'])
check('generation_audit_finds_the_missing_original', rc != 0 and a.get('result') != 'pass', a)
rc, x = save(delta({'kind': 'requirement', 'text': 'CREDITS current', 'quote': 'Keep the CREDITS current.'}, rev=rev))
# The failed audit stops the task context first, so the refusal is the quote
# lookup's (the history layer under a remembered failure is covered by the
# unit tests of the facts); what matters here is that nothing is admitted.
check('after_a_failed_audit_the_change_is_refused', refused(x, 'structure_quote_not_found:0'), x)
victim.write_bytes(kept); victim.chmod(0o600)
rc, a = run(['--json', 'memory', 'audit-generation'])
check('audit_passes_with_the_original_back', rc == 0 and a.get('result') == 'pass' and selected() == head_before, a)
rc, r = save(delta({'kind': 'requirement', 'text': 'CREDITS current', 'quote': 'Keep the CREDITS current.'}))
check('after_a_passing_audit_the_same_change_is_admitted', rc == 0 and rel(newest(r))['accepted'] == 'accepted', r)
# The facts live inside the generation view: the store inventory accepts them.
facts = p / 'workspace-checkpoints' / '.task-generation-v1' / 'history-v1'
rc, g = run(['--json', 'memory', 'gc', '--dry-run'])
check('inventory_accepts_a_store_with_history_facts', rc == 0 and facts.is_dir() and any(facts.iterdir()), g)

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}', flush=True)
sys.exit(0 if all(checks) else 1)
PY
