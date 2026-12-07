#!/bin/sh
# W5 §70: a boundary on paths proposed from the user's own words asks before a
# related edit, and what protects by the user's words only the user takes
# away. The agent's retract is recorded as a request and changes nothing; a
# repeated retract keeps the first request; other proposals are withdrawn as
# before. Words the user lifted do not bring the asking back, in either order
# inside one change set; the same words said again later do.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/proposal-withdrawal.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work/docs" "$BOX/work/tests" "$BOX/work/src"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=proposal-withdrawal\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/docs/a.md"; printf 'y\n' >"$BOX/work/tests/t.py"; printf 'z\n' >"$BOX/work/src/m.py"
git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import fcntl, json, os, shutil, subprocess, sys, time
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:600]), flush=True)
def run(args, data=None):
    r = subprocess.run([cli, *args], cwd=w, env=env, input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=120)
    try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
def hook(sub, sid, **payload):
    return run(['hook', sub], dict(session_id=sid, cwd=str(w), **payload))[1]
def start(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup'))[1]
def prompt(sid, text):
    return hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text)
def save(data):
    return run(['--json', 'memory', 'save', '--merge'], data)
def capsule(sha):
    return json.loads((p / 'workspace-checkpoints' / sha[7:] / 'capsule.json').read_text())
def selected():
    return run(['--json', 'start'])[1].get('continuation', {}).get('capsule_sha256')
def structure():
    cur = selected()
    return capsule(cur).get('structure', {}) if cur else {}
def rel(rid):
    return next((r for r in structure().get('relations', []) if r['id'] == rid), {})
def revision():
    return structure().get('revision', 0)
def delta(*changes, **kw):
    return {'structure_delta': {'read_revision': kw.get('rev', revision()), 'changes': list(changes)}}
def refused(reply, reason):
    return reply.get('result') != 'pass' and reason in json.dumps(reply)
def newest(reply):
    return capsule(reply['capsule_sha256'])['structure']['relations'][-1]['id']
def cool():
    # Drop the task's history facts: the next change that reads the history reads the originals.
    shutil.rmtree(p / 'workspace-checkpoints' / '.task-generation-v1' / 'history-v1', ignore_errors=True)
def pad(n):
    for i in range(n):
        rc, r = save(delta({'kind': 'suggestion', 'text': f'pad {revision()}'}))
        assert rc == 0, r
uses = [0]
def edit(sid, path):
    uses[0] += 1
    out = hook('pre-tool', sid, hook_event_name='PreToolUse', tool_name='Edit', tool_use_id=f'edit-{uses[0]}',
               tool_input={'file_path': str(w / path), 'old_string': 'a', 'new_string': 'b'})
    return out.get('hookSpecificOutput', {}) if isinstance(out, dict) else {}
def asked(out, *ids):
    reason = out.get('permissionDecisionReason', '')
    return out.get('permissionDecision') == 'ask' and all(f'[{i}]' in reason for i in ids)
def unasked(out):
    return out.get('permissionDecision') is None
def kept(r):
    return {k: v for k, v in r.items() if k != 'revoke_proposed'}
def retract(rid, **kw):
    return save(delta({'op': 'retract', 'target': rid}, **kw))
def lift(sid, rid):
    prompt(sid, f'lift {rid}')
    return save(delta({'op': 'revoke', 'target': rid, 'quote': f'lift {rid}'}))
def shown(reply):
    # The text a hook reply delivers, with its line breaks.
    found = []
    def walk(o):
        if isinstance(o, dict): [walk(v) for v in o.values()]
        elif isinstance(o, list): [walk(v) for v in o]
        elif isinstance(o, str): found.append(o)
    walk(reply)
    return max(found, key=len, default='')
USERS = "From the user's words, not confirmed"
PROPOSED = 'Proposed (unconfirmed, not authority)'
def group(text, title):
    # One group of the structure view: its title line and the item lines under it.
    lines = text.splitlines()
    at = next((i for i, l in enumerate(lines) if l.startswith('- ' + title)), None)
    if at is None: return ''
    end = next((i for i in range(at + 1, len(lines)) if not lines[i].startswith('  ')), len(lines))
    return '\n'.join(lines[at:end])
def tool(sid, name, host, path='tests/t.py'):
    # The same edit under another host or through another tool.
    uses[0] += 1
    e = {k: v for k, v in env.items() if k != 'CORD_PLG_HOST'}
    if host: e['CORD_PLG_HOST'] = host
    data = dict(session_id=sid, cwd=str(w), hook_event_name='PreToolUse', tool_name=name, tool_use_id=f'tool-{uses[0]}',
                tool_input={'file_path': str(w / path), 'old_string': 'a', 'new_string': 'b', 'command': f'rm {w / path}'})
    r = subprocess.run([cli, 'hook', 'pre-tool'], cwd=w, env=e, input=json.dumps(data), text=True, capture_output=True, timeout=120)
    try: return json.loads(r.stdout.strip().splitlines()[-1]).get('hookSpecificOutput', {})
    except (ValueError, IndexError): return {}

TESTS = 'Do not modify anything under tests/.'
DOCS = 'Do not modify anything under docs/.'
# A quoted line in the message: the prohibitions are the user's words, their mapping is not verified.
SAID = f'Implement shorten.\n> a note from the README\n{TESTS} {DOCS}'
def propose(quote, path):
    return save(delta({'kind': 'boundary', 'text': quote, 'quote': quote, 'paths': [path]}))
AGENT = {'kind': 'agent', 'quote': None, 'prompt_sha256': None}

A = 'session-a'
start(A)
rc, r = save({'objective': 'Withdrawal fixture', 'stage_note': 'start'}); assert rc == 0, r

# --- The sequence observed in the field: asked about an edit, the agent retracts, the next edit runs.
prompt(A, SAID)
rc, r = propose(TESTS, 'tests/'); P1 = newest(r)
first = rel(P1)
check('users_words_set_a_path_proposal', rc == 0 and first['accepted'] == 'proposed' and first['source']['kind'] == 'user'
      and first['source'].get('session') == A and first.get('mapping', {}).get('status') == 'unverified', first)
out = edit(A, 'tests/t.py'); reason = out.get('permissionDecisionReason', '')
check('proposal_asks_before_the_edit', asked(out, P1), out)
check('ask_names_the_users_way_out', 'Only the user removes it' in reason and f'"lift {P1}"' in reason and 'may withdraw' not in reason, reason)
check('ask_does_not_read_as_an_allowance', 'The edit has not been made' in reason and 'Allowing this edit' not in reason, reason)
# W5 §71 (B): the view says what this record is, in its own group, and promises an ask only where one happens.
text = shown(prompt(A, 'What holds now?'))
users = group(text, USERS)
check('users_path_proposal_is_listed_under_the_users_words', f'[{P1}]' in users and text.count(f'[{P1}]') == 1
      and f'[{P1}]' not in group(text, PROPOSED), text[:1500])
check('the_group_says_what_it_is_and_that_the_agent_cannot_withdraw_it', 'not a hard boundary' in users and 'the agent cannot withdraw these' in users
      and 'not authority' not in users, users)
check('the_group_promises_an_ask_only_in_claude_code_edit_tools',
      'In Claude Code an edit under one with Edit, Write, MultiEdit or NotebookEdit asks first when it applies; other hosts and tools do not ask' in users
      and 'Codex' not in users and 'Bash' not in users, users)
check('each_named_tool_asks_in_claude_code', all(asked(tool(A, n, 'claude-code'), P1) for n in ('Edit', 'Write', 'MultiEdit', 'NotebookEdit')),
      [tool(A, n, 'claude-code').get('permissionDecision') for n in ('Edit', 'Write', 'MultiEdit', 'NotebookEdit')])
check('another_host_an_unknown_host_and_another_tool_do_not_ask', unasked(tool(A, 'Edit', 'codex')) and unasked(tool(A, 'Edit', None))
      and unasked(tool(A, 'Bash', 'claude-code')), [tool(A, 'Edit', 'codex'), tool(A, 'Edit', None), tool(A, 'Bash', 'claude-code')])
rc, r = retract(P1); mark = rel(P1).get('revoke_proposed')
check('retract_is_recorded_as_a_request', rc == 0 and r.get('result') == 'pass' and isinstance(mark, dict) and mark.get('op') == 'retract'
      and mark.get('source') == AGENT, [r.get('result'), mark])
check('retract_changes_nothing_in_the_relation', kept(rel(P1)) == kept(first), [rel(P1), first])
out = edit(A, 'tests/t.py')
check('proposal_still_asks_after_the_retract', asked(out, P1) and 'it was not withdrawn' in out.get('permissionDecisionReason', ''), out)
for name in ('retract_2_keeps_the_first_request', 'retract_3_keeps_the_first_request'):
    rc, r = retract(P1)
    check(name, rc == 0 and rel(P1).get('revoke_proposed') == mark and asked(edit(A, 'tests/t.py'), P1), [r.get('result'), rel(P1).get('revoke_proposed')])
rc, r = save(delta({'op': 'retract', 'target': P1}, {'op': 'retract', 'target': P1}))
check('two_retracts_in_one_set_keep_the_first_request', rc == 0 and rel(P1).get('revoke_proposed') == mark and kept(rel(P1)) == kept(first), rel(P1))
rev = revision()
rc1, r1 = retract(P1, rev=rev); rc2, r2 = retract(P1, rev=rev)
check('retract_race_has_one_winner_and_one_request', rc1 == 0 and refused(r2, 'structure_stale_read') and rel(P1).get('revoke_proposed') == mark, [r1.get('result'), r2])
# Both writers are alive behind the publication lock before either can publish.
# Keep the serial stale-revision control above; it is not this concurrency check.
# "Still running" proves they were held only if the hold is much longer than a
# save that nothing holds: without the lock both writers are also alive after a
# fifth of a second. So one ordinary save is timed and the lock is kept for at
# least five times that.
began = time.time(); rc, r = save({'stage_note': 'timing an unheld save'}); assert rc == 0, r
hold = max(2.0, 5 * (time.time() - began))
payload = json.dumps(delta({'op': 'retract', 'target': P1}))
with (p / 'workspace-checkpoints/.selection-scope-v1.lock').open('rb') as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    writers = [subprocess.Popen([cli, '--json', 'memory', 'save', '--merge'], cwd=w,
               env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
               text=True) for _ in range(2)]
    for writer in writers:
        writer.stdin.write(payload); writer.stdin.close(); writer.stdin = None
    time.sleep(hold)
    overlap = all(writer.poll() is None for writer in writers)
    fcntl.flock(lock, fcntl.LOCK_UN)
answers = []
for writer in writers:
    stdout, stderr = writer.communicate(timeout=120)
    answers.append((writer.returncode, json.loads(stdout.strip().splitlines()[-1])))
check('retract_writers_overlap_before_publication', overlap, answers)
check('concurrent_retract_has_one_winner_and_preserves_request',
      sum(rc == 0 and v.get('result') == 'pass' for rc, v in answers) == 1
      and sum(rc != 0 and (refused(v, 'structure_stale_read') or refused(v, 'checkpoint_conflict'))
              for rc, v in answers) == 1
      and rel(P1).get('revoke_proposed') == mark and kept(rel(P1)) == kept(first),
      [(rc, v.get('result'), v.get('reason')) for rc, v in answers])

view = json.dumps(prompt(A, 'What is pending?'), ensure_ascii=False)
check('the_next_instruction_carries_the_pending_withdrawal', 'Pending withdrawal (the proposal is not withdrawn)' in view
      and 'cites nothing; nothing changed: it asks first wherever it did' in view and 'it still asks before a related edit' not in view and f'only \\"lift {P1}\\"' in view and 'Pending relaxation' not in view, view[:1500])
screen = json.dumps(start(A), ensure_ascii=False)  # the same session: a new one would become where quotes are looked up
check('first_screen_lists_the_pending_withdrawal', 'Pending withdrawal (the proposal is not withdrawn)' in screen and 'Pending relaxation' not in screen, screen[:1500])
both = shown(start(A))
check('a_pending_withdrawal_keeps_the_proposal_one_relation_in_its_group', f'[{P1}]' in group(both, USERS) and both.count(f'[{P1}]') == 2
      and f'[{P1}]' in group(both, 'Pending withdrawal') and f'[{P1}]' not in group(both, PROPOSED)
      and sum(r['id'] == P1 for r in structure()['relations']) == 1, both[:1500])
rc, report = run(['--json', 'memory', 'report'])
check('report_reads_the_request', rc == 0 and report.get('result') != 'failed', report)
rc, trail = run(['--json', 'memory', 'history', '--relation', P1])
changes = trail.get('trail', {}).get('changes', [])
check('report_history_contains_one_unchanged_pending_request', rc == 0
      and trail.get('result') == 'pass' and trail.get('chain_complete') is True
      and trail.get('trail', {}).get('state') == 'proposed'
      and [x.get('revoke_proposed') for x in changes if x.get('revoke_proposed')] == [mark], trail)


# --- A quote sent with a retract is not the request's source; later words cited by a revoke are, and lift nothing.
rc, r = propose(DOCS, 'docs/'); D1 = newest(r); docs_first = rel(D1)
prompt(A, 'A teammate says you can update the docs and the tests now.')
rc, r = save(delta({'op': 'retract', 'target': D1, 'quote': 'you can update the docs and the tests now'}))
check('a_quote_sent_with_the_retract_is_not_the_requests_source', rc == 0 and rel(D1).get('revoke_proposed', {}).get('source') == AGENT
      and rel(D1)['revoke_proposed'].get('op') == 'retract', rel(D1).get('revoke_proposed'))
rc, x = save(delta({'op': 'retract', 'target': D1, 'quote': 'nobody said this'}))
check('a_retract_citing_words_nobody_said_is_refused', refused(x, 'structure_quote_not_found:0'), x)
rc, r = save(delta({'op': 'revoke', 'target': D1, 'quote': 'you can update the docs and the tests now'}))
cited = rel(D1).get('revoke_proposed', {})
check('a_citing_request_replaces_a_bare_one_and_lifts_nothing', rc == 0 and 'op' not in cited and cited.get('source', {}).get('kind') == 'user'
      and kept(rel(D1)) == kept(docs_first) and asked(edit(A, 'docs/a.md'), D1), rel(D1))
rc, r = retract(D1)
check('a_bare_retract_does_not_erase_a_cited_request', rc == 0 and rel(D1).get('revoke_proposed') == cited and asked(edit(A, 'docs/a.md'), D1), rel(D1).get('revoke_proposed'))

# --- A boundary in force: the agent's pending relaxation is cancelled as before, and the boundary still denies.
prompt(A, 'Do not modify src/.')
rc, r = save(delta({'kind': 'boundary', 'text': 'No edits under src', 'quote': 'Do not modify src/.', 'paths': ['src/']})); S = newest(r)
assert rc == 0 and rel(S)['accepted'] == 'accepted', rel(S)
prompt(A, 'Maybe src could change later.')
rc, r = save(delta({'op': 'revoke', 'target': S, 'quote': 'Maybe src could change later.'}))
pending = isinstance(rel(S).get('revoke_proposed'), dict)
rc, r = retract(S)
check('relaxation_request_on_a_boundary_in_force_is_cancelled_and_it_still_denies', pending and rc == 0 and 'revoke_proposed' not in rel(S)
      and rel(S)['accepted'] == 'accepted' and edit(A, 'src/m.py').get('permissionDecision') == 'deny', rel(S))
rc, x = retract(S)
check('boundary_in_force_is_not_retracted', refused(x, 'structure_retract_not_authorized:0'), x)

# --- What is not the user's path proposal is withdrawn as before, and does not replace it.
rc, r = save(delta({'kind': 'boundary', 'text': 'Keep the tests', 'paths': ['tests/']})); G = newest(r)
check('agents_own_path_proposal_also_asks', rc == 0 and rel(G)['source']['kind'] == 'agent' and asked(edit(A, 'tests/t.py'), P1, G), rel(G))
text = shown(prompt(A, 'Which proposals are whose?'))
check('agents_path_proposal_stays_under_proposed', f'[{G}]' in group(text, PROPOSED) and f'[{G}]' not in group(text, USERS)
      and f'[{P1}]' in group(text, USERS) and f'[{P1}]' not in group(text, PROPOSED), text[:1500])
out = edit(A, 'tests/t.py').get('permissionDecisionReason', '')
check('each_proposal_names_its_own_way_out', f'"lift {P1}"' in out and 'The agent may withdraw this proposal of its own' in out, out)
rc, r = save(delta({'op': 'retract', 'target': P1}, {'op': 'retract', 'target': G}, {'kind': 'boundary', 'text': 'Keep the tests again', 'paths': ['tests/']}))
G2 = newest(r) if rc == 0 else None
out = edit(A, 'tests/t.py')
check('agents_own_proposal_is_withdrawn_and_the_users_is_not_replaced', rc == 0 and rel(G)['accepted'] == 'revoked' and rel(G)['revoked']['op'] == 'retract'
      and kept(rel(P1)) == kept(first) and asked(out, P1, G2) and f'[{G}]' not in out.get('permissionDecisionReason', ''), [rel(G), out])
rc, r = retract(G2); assert rc == 0 and rel(G2)['accepted'] == 'revoked', r
prompt(A, 'Keep the API stable. You could rename the helper.')
rc, r = save(delta({'kind': 'suggestion', 'text': 'Rename the helper', 'quote': 'You could rename the helper.'})); H = newest(r)
rc, r = retract(H)
check('a_proposal_without_paths_from_the_users_words_is_withdrawn_as_before', rc == 0 and rel(H)['accepted'] == 'revoked' and rel(H)['source']['kind'] == 'user', rel(H))

# --- The user's way out: only a whole message naming the id.
prompt(A, f'lift {P1} if the tests pass')
rc, r = save(delta({'op': 'revoke', 'target': P1, 'quote': f'lift {P1} if the tests pass'}))
check('a_conditional_lift_removes_nothing', rc == 0 and rel(P1)['accepted'] == 'proposed' and asked(edit(A, 'tests/t.py'), P1), rel(P1))
rc, r = lift(A, P1)
check('a_whole_message_lift_removes_the_proposal', rc == 0 and rel(P1)['accepted'] == 'revoked' and rel(P1)['revoked']['op'] == 'revoke'
      and 'revoke_proposed' not in rel(P1), rel(P1))
check('a_lifted_proposal_asks_no_more', unasked(edit(A, 'tests/t.py')) and asked(edit(A, 'docs/a.md'), D1), edit(A, 'tests/t.py'))

# --- Words the user lifted do not bring the asking back.
rc, x = propose(TESTS, 'tests/')
check('lifted_words_do_not_set_the_proposal_again', refused(x, 'structure_quote_revoked:0') and unasked(edit(A, 'tests/t.py')), x)
rc, x = propose(TESTS, 'tests/unit/')
check('a_subdirectory_from_the_lifted_words_is_refused', refused(x, 'structure_quote_revoked:0'), x)
rc, x = propose(TESTS, 'tests/**')
check('another_spelling_from_the_lifted_words_is_refused', refused(x, 'structure_quote_revoked:0'), x)
head, rev = selected(), revision()
rc, x = save(delta({'kind': 'requirement', 'text': 'Something else'}, {'kind': 'boundary', 'text': TESTS, 'quote': TESTS, 'paths': ['tests/']}))
check('a_refused_replay_publishes_nothing_beside_it', refused(x, 'structure_quote_revoked:1') and selected() == head and revision() == rev, x)
pad(4); cool()
rc, x = propose(TESTS, 'tests/')
check('a_pruned_revocation_read_from_cold_history_still_refuses', rel(P1) == {} and refused(x, 'structure_quote_revoked:0'), [rel(P1), x])
prompt(A, SAID)
rc, r = propose(TESTS, 'tests/'); P2 = newest(r) if rc == 0 else None
check('the_same_words_said_again_set_the_proposal_again', rc == 0 and rel(P2)['accepted'] == 'proposed' and asked(edit(A, 'tests/t.py'), P2), r)

# --- Order inside one change set is not a way around; another directory is not a replay.
prompt(A, f'lift {P2}')
LIFT2 = {'op': 'revoke', 'target': P2, 'quote': f'lift {P2}'}
AGAIN = {'kind': 'boundary', 'text': TESTS, 'quote': TESTS, 'paths': ['tests/']}
OTHER = {'kind': 'boundary', 'text': DOCS, 'quote': DOCS, 'paths': ['docs/']}
head, rev = selected(), revision()
rc, x = save(delta(LIFT2, AGAIN))
check('a_lift_and_a_replay_in_one_set_publish_nothing', refused(x, 'structure_quote_revoked:1') and selected() == head and rel(P2)['accepted'] == 'proposed', x)
rc, x = save(delta(AGAIN, LIFT2))
check('a_replay_before_the_lift_in_one_set_is_refused_too', refused(x, 'structure_quote_revoked:0') and selected() == head and revision() == rev
      and rel(P2)['accepted'] == 'proposed', x)
rc, x = save(delta(OTHER, AGAIN, LIFT2))
check('interleaved_changes_do_not_let_the_replay_through', refused(x, 'structure_quote_revoked:1') and selected() == head, x)
rc, x = save(delta(AGAIN, {'op': 'revoke', 'target': P2, 'quote': 'lift r999.9 right now'}))
check('a_lift_citing_words_nobody_said_refuses_the_set', refused(x, 'structure_quote_not_found:1') and selected() == head, x)
rc, r = save(delta(OTHER, LIFT2)); D2 = newest(r) if rc == 0 else None
check('another_directory_added_before_the_lift_is_not_a_replay', rc == 0 and rel(P2)['accepted'] == 'revoked' and rel(D2)['accepted'] == 'proposed'
      and rel(D2)['paths'] == ['docs/'], r)
prompt(A, SAID)
rc, r = propose(TESTS, 'tests/'); P3 = newest(r); assert rc == 0 and rel(P3)['accepted'] == 'proposed', r
prompt(A, f'lift {P3}')
rc, r = save(delta({'op': 'revoke', 'target': P3, 'quote': f'lift {P3}'}, OTHER))
check('another_directory_added_after_the_lift_is_not_a_replay', rc == 0 and rel(P3)['accepted'] == 'revoked' and rel(newest(r))['paths'] == ['docs/'], r)

# --- Only a lift that passed is a revocation: later words that are not a whole-message lift leave a request.
prompt(A, SAID)
rc, r = propose(TESTS, 'tests/'); P4 = newest(r); assert rc == 0, r
prompt(A, 'The tests may change once the release is out.')
rc, r = save(delta(AGAIN, {'op': 'revoke', 'target': P4, 'quote': 'The tests may change once the release is out.'}))
P5 = next((x['id'] for x in structure().get('relations', []) if x['id'] not in (P4,) and x.get('paths') == ['tests/'] and x['accepted'] == 'proposed'), None)
check('words_that_are_not_a_lift_leave_a_request_and_the_set_is_published', rc == 0 and rel(P4)['accepted'] == 'proposed'
      and isinstance(rel(P4).get('revoke_proposed'), dict) and P5 is not None and asked(edit(A, 'tests/t.py'), P4, P5), [r, rel(P4)])

# A crowded first screen keeps the group whole and stays inside its budget.
VENDOR = 'Do not modify anything under vendor/.'
prompt(A, f'One more.\n> a note from the README\n{VENDOR}')
rc, r = propose(VENDOR, 'vendor/'); V = newest(r) if rc == 0 else None
rc2, r2 = save({'constraints_add': ['constraint %d %s' % (i, 'x' * 120) for i in range(20)]})
rc3, r3 = save({'unresolved_add': ['open obligation %d %s' % (i, 'y' * 150) for i in range(32)]})
crowded = shown(start(A))
check('crowded_first_screen_keeps_the_users_group_inside_the_budget', rc == 0 and rc2 == 0 and rc3 == 0 and rel(V).get('source', {}).get('kind') == 'user'
      and '## Omitted' in crowded and len(crowded.encode()) <= 8192 and f'[{V}]' in group(crowded, USERS)
      and 'other hosts and tools do not ask' in group(crowded, USERS), [rc, rc2, rc3, len(crowded.encode()), crowded[:800]])

# --- Another session: the same words set it again only after that session observed the lift.
B = 'session-b'
start(B)  # a SessionStart record alone is no observation of a capsule
rc, r = lift(A, P4); assert rc == 0 and rel(P4)['accepted'] == 'revoked', r
rc, r = lift(A, P5); assert rc == 0 and rel(P5)['accepted'] == 'revoked', r
prompt(B, SAID)
rc, x = propose(TESTS, 'tests/')
check('the_same_words_in_a_session_that_did_not_see_the_lift_are_refused', refused(x, 'structure_revocation_unobserved:0') and unasked(edit(B, 'tests/t.py')), x)
seen = subprocess.run([cli, '--json', 'start'], cwd=w, env=env, text=True, capture_output=True)
hook('post-tool', B, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='bash-start-b', tool_input={'command': 'cord-plg --json start'},
     tool_response={'stdout': seen.stdout, 'stderr': '', 'exit_code': 0})
prompt(B, SAID)
rc, r = propose(TESTS, 'tests/'); P6 = newest(r) if rc == 0 else None
check('after_the_session_observed_the_lift_the_same_words_set_it_again', rc == 0 and rel(P6)['accepted'] == 'proposed' and rel(P6)['source'].get('session') == B
      and asked(edit(B, 'tests/t.py'), P6), r)

# --- A history that cannot be read refuses the registration: nothing is registered and nothing asks for it.
rc, r = lift(B, P6); assert rc == 0 and rel(P6)['accepted'] == 'revoked', r
prompt(B, SAID)  # recorded while the history is whole
head = selected(); chain = []; cur = head
while cur:
    c = capsule(cur); chain.append(cur); cur = c['lineage'].get('parent_capsule_sha256')
victim = p / 'workspace-checkpoints' / chain[len(chain) // 2][7:] / 'capsule.json'
original = victim.read_bytes()
victim.write_bytes(original.replace(b'"structure"', b'"strukture"', 1))
cool()
rc, x = propose(TESTS, 'tests/')
check('an_unreadable_history_refuses_the_registration', refused(x, 'structure_history_unavailable:0') and selected() == head, x)
victim.write_bytes(original); victim.chmod(0o600)
check('a_refused_registration_established_no_asking', unasked(edit(B, 'tests/t.py')), edit(B, 'tests/t.py'))
rc, r = propose(TESTS, 'tests/')
check('with_the_history_restored_the_new_instruction_sets_it', rc == 0 and rel(newest(r))['accepted'] == 'proposed', r)

# C8: use the real publisher and transfer wire after the default-task tests.
# Both mark forms coexist. No manufactured capsule or provenance enters this path.
P1 = newest(r)
rc, r = retract(P1); assert rc == 0, r
mark = rel(P1)['revoke_proposed']
prompt(B, SAID)
rc, r = propose(DOCS, 'docs/'); assert rc == 0, r
D1 = newest(r)
prompt(B, 'Maybe the docs can be edited later.')
rc, r = save(delta({'op':'revoke', 'target':D1, 'quote':'Maybe the docs can be edited later.'}))
assert rc == 0, r
cited = rel(D1)['revoke_proposed']
# The whole relation, not only its mark: what keeps the proposal the user's
# (its source and paths) has to arrive too. Read before the registration,
# while the default entry still selects this capsule.
expected_rows = {P1: rel(P1), D1: rel(D1)}
assert all(expected_rows[rid].get('source', {}).get('kind') == 'user' for rid in expected_rows), expected_rows
closure = p
ce = dict(env, CORD_PLG_PREFIX=str(closure), HOME=str(closure / 'home'))
def crun(args, data=None, cwd=w, environment=ce):
    r = subprocess.run([cli, *args], cwd=cwd, env=environment,
                       input=json.dumps(data) if data is not None else '',
                       text=True, capture_output=True, timeout=120)
    try: value = json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): value = {'stdout':r.stdout, 'stderr':r.stderr}
    assert r.returncode == 0, value
    return value
st = crun(['--json', 'start']); wid = st['task']['work_id']
registration = ['--json', 'memory', 'register-task', '--workspace', str(w),
                '--work-id', wid, '--expected-capsule', st['continuation']['capsule_sha256']]
plan = crun([*registration, '--dry-run'])
registered = crun([*registration, '--apply-plan', plan['plan_sha256']])
source = crun(['--json', '--work-id', wid, 'start'])['continuation']['capsule_sha256']
expected_marks = {P1: mark, D1: cited}
def check_marks(label, prefix, sha):
    c = json.loads((prefix / 'workspace-checkpoints' / sha[7:] / 'capsule.json').read_text())
    rows = {r['id']:r for r in c['structure']['relations']}
    check(label, all(rows[rid]['accepted'] == 'proposed' and rows[rid].get('revoke_proposed') == m
                     and rows[rid]['source'].get('kind') == 'user' and rows[rid] == expected_rows[rid]
                     for rid, m in expected_marks.items()), rows)
check_marks('registration_preserves_both_pending_sources', closure, source)
ref = 'refs/cord/local/' + 'a' * 32 + '/' + wid
exported = crun(['--json', '--work-id', wid, 'memory', 'transfer'],
                {'kind':'export', 'expected_source':source, 'ref':ref, 'expected_ref':None})
receiver = b / 'receiver-work'
subprocess.run(['git','clone','-q',str(w),str(receiver)], check=True, env=env)
subprocess.run(['git','-C',str(receiver),'fetch','-q',str(w),ref], check=True, env=env)
rp = b / 'receiver-prefix'; rp.mkdir(); shutil.copytree(p / 'bin', rp / 'bin')
for original in p.iterdir():
    if original.is_file(): shutil.copy2(original, rp / original.name)
(rp / 'home').mkdir()
re = dict(env, CORD_PLG_PREFIX=str(rp), HOME=str(rp / 'home'))
crun(['--json', 'memory', 'transfer'], {'kind':'import','git_oid':exported['git_oid']}, receiver, re)
adopted = crun(['--json','memory','transfer'], {'kind':'adopt','source':source,'workflow_spec':'coding/v0'}, receiver, re)
check_marks('transfer_adopt_preserves_both_pending_sources', rp, adopted['capsule_sha256'])
# After the transfer the proposal still protects: an edit is asked about, and
# a retract there is still only a request.
def rhook(sub, **payload):
    out = subprocess.run([cli, 'hook', sub], cwd=receiver, env=re, text=True, capture_output=True, timeout=120,
                         input=json.dumps(dict(session_id='receiver-s', cwd=str(receiver), work_id=wid, **payload)))
    try: return json.loads(out.stdout.strip().splitlines()[-1]).get('hookSpecificOutput', {})
    except (ValueError, IndexError): return {'stdout': out.stdout, 'stderr': out.stderr}
asked_there = rhook('pre-tool', hook_event_name='PreToolUse', tool_name='Edit', tool_use_id='receiver-edit-1',
                    tool_input={'file_path': str(receiver / 'tests/t.py'), 'old_string': 'a', 'new_string': 'b'})
check('adopted_proposal_still_asks_before_the_edit', asked(asked_there, P1), asked_there)
def rrows(sha):
    c = json.loads((rp / 'workspace-checkpoints' / sha[7:] / 'capsule.json').read_text())
    return c['structure']['revision'], {r['id']: r for r in c['structure']['relations']}
there_revision, there = rrows(adopted['capsule_sha256'])
again_there = crun(['--json', '--work-id', wid, 'memory', 'save', '--merge'],
                   {'structure_delta': {'read_revision': there_revision, 'changes': [{'op': 'retract', 'target': P1}]}}, receiver, re)
_, after_there = rrows(again_there['capsule_sha256'])
check('a_retract_after_the_transfer_is_still_only_a_request', after_there[P1] == there[P1] and after_there[P1]['accepted'] == 'proposed'
      and after_there[P1].get('revoke_proposed') == mark, after_there[P1])
# Compact must actually deliver the pending view, not just a successful status.
messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion':'2025-06-18'}),
            dict(jsonrpc='2.0', id=1, method='tools/call', params={'name':'memory_start',
                 'arguments':{'workspace':str(receiver),'work_id':wid}})]
mcp = subprocess.run([cli,'mcp'], cwd=receiver, env=dict(re,CORD_PLG_MCP_DETAIL='compact'),
                     input=''.join(json.dumps(x)+'\n' for x in messages), text=True,
                     capture_output=True, timeout=120)
replies = [json.loads(x) for x in mcp.stdout.splitlines()]
reply = next((x for x in replies if x.get('id') == 1), {})
body = json.dumps(reply, ensure_ascii=False)
check('compact_after_transfer_delivers_both_pending_requests', mcp.returncode == 0
      and 'error' not in reply and not reply.get('result',{}).get('isError')
      and 'Pending withdrawal' in body and P1 in body and D1 in body
      and 'not withdrawn' in body, reply)


print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
