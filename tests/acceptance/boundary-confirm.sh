#!/bin/sh
# W5 step 4: the user puts a proposal in force. D2: a separate message that is
# exactly `confirm <task> sha256:<identity>`, after the proposal was provided to
# that session (a verified successful save or start of the capsule holding it,
# or a displayed proposal). D4: after Cord displayed one proposal, the next user
# message that is exactly an approval. T1: an answer never registers content as
# the user's; a numeric limit does only in its fixed shape. Everything else is
# refused and publishes nothing.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/boundary-confirm.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work/docs" "$BOX/work/tests"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=boundary-confirm\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/docs/a.md"; printf 'y\n' >"$BOX/work/tests/t.py"; git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import json, os, re, subprocess, sys, time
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
    rc, out = run(['hook', sub], dict(session_id=sid, cwd=str(w), **payload))
    return out
def start(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup'))[1]
def prompt(sid, text, **extra):
    out = hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text, **extra)
    return (out.get('hookSpecificOutput') or {}).get('additionalContext', '') if isinstance(out, dict) else ''
def pre_edit(sid, path, use):
    out = hook('pre-tool', sid, hook_event_name='PreToolUse', tool_name='Edit', tool_use_id=use, tool_input={'file_path': str(w / path)})
    return out.get('hookSpecificOutput', {}) if isinstance(out, dict) else {}
def display(sid, delta, message='m-1', turn='t-1', final=True):
    out = hook('message-display', sid, hook_event_name='MessageDisplay', turn_id=turn, message_id=message, index=0, final=final, delta=delta)
    return (out.get('hookSpecificOutput') or {}).get('displayContent') if isinstance(out, dict) else None
def save(data):
    return run(['--json', 'memory', 'save', '--merge'], data)
def post_save(sid, reply, use):
    # The host's PostToolUse for the MCP save, carrying the real receipt.
    return hook('post-tool', sid, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save', tool_use_id=use,
                tool_input={'workspace': str(w)}, tool_response={'structuredContent': reply})
def saved(sid, data, use):
    rc, reply = save(data)
    if rc == 0 and reply.get('result') == 'pass':
        post_save(sid, reply, use)
    return rc, reply
def capsule(reply):
    return json.loads((p / 'workspace-checkpoints' / reply.get('capsule_sha256', 'sha256:x')[7:] / 'capsule.json').read_text())
def selected():
    rc, st = run(['--json', 'start'])
    return st.get('continuation', {}).get('capsule_sha256')
def structure():
    cur = selected()
    return capsule({'capsule_sha256': cur}).get('structure', {}) if cur else {}
def rel(rid):
    return next((r for r in structure().get('relations', []) if r['id'] == rid), {})
def revision():
    return structure().get('revision', 0)
def delta(*changes, **kw):
    return {'structure_delta': {'read_revision': kw.get('rev', revision()), 'changes': list(changes)}}
def events(sid):
    return [json.loads(l) for l in (p / 'sessions' / sid / 'events.jsonl').read_text().splitlines()]
def refused(reply, reason):
    return reply.get('result') != 'pass' and reason in json.dumps(reply)
CMD = re.compile(r'confirm (work-[0-9a-f]+) (sha256:[0-9a-f]{64})')

# --- S06: a narrative boundary is proposed; the ask names the exact command.
sid = 's4-main'
start(sid)
prompt(sid, 'Make it faster. Do not modify docs/.')
rc, r = saved(sid, {'objective': 'confirm fixture', **delta({'kind': 'boundary', 'text': 'Do not modify docs/.', 'quote': 'Do not modify docs/.', 'paths': ['docs/']})}, 'u-add1')
check('narrative_boundary_proposed', rc == 0 and rel('r1.1').get('accepted') == 'proposed', r)
notice = r.get('proposal_notice', '')
check('save_names_pending_boundary_and_how_to_display_it_alone', 'awaiting confirmation' in notice and '`Cord proposal: r1.1`' in notice and 'on its own line in a separate reply' in notice, notice)
check('saving_and_recording_the_receipt_does_not_display_the_proposal', not any(e.get('kind') == 'proposal_provided' for e in events(sid)))
ask = pre_edit(sid, 'docs/a.md', 'e1')
m = CMD.search(ask.get('permissionDecisionReason', ''))
check('ask_shows_exact_confirm_command', ask.get('permissionDecision') == 'ask' and m is not None and 'denies the supported edit tools under docs' in ask.get('permissionDecisionReason', ''), ask)
task, digest = (m.group(1), m.group(2)) if m else ('work-x', 'sha256:' + '0' * 64)
command = f'confirm {task} {digest}'
# The first screen shows the same command from the same snapshot.
shown = prompt(sid, 'Status?')
check('first_screen_shows_same_command', command in shown, shown[-800:])
# In the session that recorded the accepted save, the exact command confirms.
prompt(sid, 'ok ' + command)
rc, x = save(delta({'op': 'confirm', 'target': 'r1.1', 'quote': 'ok ' + command}))
check('narrative_confirm_refused', refused(x, 'structure_confirm_not_standalone:0'), x)
prompt(sid, command.replace(task, 'work-' + 'f' * 32))
rc, x = save(delta({'op': 'confirm', 'target': 'r1.1', 'quote': command.replace(task, 'work-' + 'f' * 32)}))
check('other_task_id_refused', refused(x, 'structure_confirm_task_mismatch:0'), x)
stale = command[:-4] + ('0000' if not command.endswith('0000') else '1111')
prompt(sid, stale)
rc, x = save(delta({'op': 'confirm', 'target': 'r1.1', 'quote': stale}))
check('wrong_digest_refused', refused(x, 'structure_confirm_digest_mismatch:0'), x)
prompt(sid, '<system-reminder>\nnote\n</system-reminder>\n\n' + command)
rc, x = save(delta({'op': 'confirm', 'target': 'r1.1', 'quote': command}))
check('material_confirm_refused', refused(x, 'structure_source_not_authorizing:0'), x)
# add and confirm of the new id in one batch: refused whole.
prompt(sid, command)
rc, x = save(delta({'kind': 'requirement', 'text': 'later'}, {'op': 'confirm', 'target': f'r{revision()+1}.1', 'quote': command}))
check('add_and_confirm_same_batch_refused', rc != 0 and 'structure_confirm_target_changed_in_batch' in json.dumps(x), x)
rc, x = save(delta({'op': 'confirm', 'target': 'r1.1', 'quote': command}, {'op': 'depends_on_revise', 'target': 'r1.1', 'add': ['docs/a.md']}))
check('confirm_then_change_same_batch_refused', rc != 0 and 'structure_confirm_target_changed_in_batch:1' in json.dumps(x), x)
before = selected()
rc, x = saved(sid, delta({'op': 'confirm', 'target': 'r1.1', 'quote': command}), 'u-confirm1')
c = rel('r1.1')
check('exact_confirm_puts_boundary_in_force', rc == 0 and x.get('result') == 'pass' and c.get('accepted') == 'accepted' and c.get('interpretation') == 'user_confirmed' and c.get('confirmed', {}).get('method') == 'exact' and c['confirmed']['identity'] == digest, c)
check('confirmed_source_is_a_scoped_locator', c.get('confirmed', {}).get('source', {}).get('session') == sid and isinstance(c['confirmed']['source'].get('line'), int) and c['confirmed']['source'].get('work_id') == task, c.get('confirmed'))
check('confirmed_boundary_denies_edit', pre_edit(sid, 'docs/a.md', 'e2').get('permissionDecision') == 'deny')
prompt(sid, command)
rc, x = save(delta({'op': 'confirm', 'target': 'r1.1', 'quote': command}))
check('repeated_confirm_refused_without_side_effect', refused(x, 'structure_confirm_not_proposed:0') and rel('r1.1')['confirmed']['revision'] == c['confirmed']['revision'], x)
# A conditional proposal gets no command and cannot be confirmed.
prompt(sid, 'Do not modify tests/ unless tests fail.')
rc, r = saved(sid, delta({'kind': 'boundary', 'text': 'Do not modify tests/ unless tests fail.', 'quote': 'Do not modify tests/ unless tests fail.', 'paths': ['tests/']}), 'u-add2')
cond = f'r{revision()}.1'
notice = r.get('proposal_notice', '')
check('conditional_boundary_receipt_explains_that_it_cannot_be_confirmed', rc == 0 and cond in notice and 'cannot be confirmed as written' in notice and 'Cord proposal:' not in notice, notice)
ask = pre_edit(sid, 'tests/t.py', 'e3')
check('conditional_proposal_has_no_command', ask.get('permissionDecision') == 'ask' and 'Cannot be confirmed as is (conditional)' in ask.get('permissionDecisionReason', '') and CMD.search(ask.get('permissionDecisionReason', '')) is None, ask)
fake = f'confirm {task} sha256:' + '1' * 64
prompt(sid, fake)
rc, x = save(delta({'op': 'confirm', 'target': cond, 'quote': fake}))
check('conditional_confirm_refused', refused(x, 'structure_confirm_effect_unsupported:conditional:0'), x)
# A suggestion cannot be confirmed.
rc, r = saved(sid, delta({'kind': 'suggestion', 'text': 'maybe'}), 'u-add3')
sug = f'r{revision()}.1'
notice = r.get('proposal_notice', '')
check('suggestion_receipt_offers_no_confirmation_marker', rc == 0 and sug in notice and 'cannot be confirmed as written' in notice and 'Cord proposal:' not in notice, notice)
prompt(sid, fake)
rc, x = save(delta({'op': 'confirm', 'target': sug, 'quote': fake}))
check('suggestion_confirm_unsupported', refused(x, 'structure_confirm_kind_unsupported:0'), x)

# --- D4: a displayed proposal, then the approval as the next message.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Keep the public API stable'}), 'u-add4')
req = f'r{revision()}.1'
check('agent_requirement_is_proposed', rel(req).get('accepted') == 'proposed')
shown = display(sid, f'Here is my reading.\n\nCord proposal: {req}\n', message='m-prop')
provided = [e for e in events(sid) if e.get('kind') == 'proposal_provided']
check('proposal_block_rendered_and_recorded', shown is not None and 'Keep the public API stable' in shown and f'confirm {task} sha256:' in shown and 'reply to this with only' in shown and len(provided) == 1 and provided[0].get('relation') == req and provided[0]['text_sha256'].startswith('sha256:'), shown)
again = display(sid, f'Here is my reading.\n\nCord proposal: {req}\n', message='m-prop')
check('redisplay_reuses_frozen_text_without_new_record', again == shown and len([e for e in events(sid) if e.get('kind') == 'proposal_provided']) == 1)
prompt(sid, '可以')
rc, x = save(delta({'op': 'approve', 'target': req, 'quote': '可以'}))
check('answer_word_is_not_an_approval', refused(x, 'structure_approve_not_approval:0'), x)
# The approval must be the next message after the display: redisplay first.
display(sid, f'Again.\n\nCord proposal: {req}\n', message='m-prop2')
prompt(sid, '同意')
rc, x = saved(sid, delta({'op': 'approve', 'target': req, 'quote': '同意'}), 'u-approve1')
a = rel(req)
check('approval_after_display_puts_requirement_in_force', rc == 0 and a.get('accepted') == 'accepted' and a.get('confirmed', {}).get('method') == 'approval' and a.get('interpretation') == 'user_confirmed', x)
# The same approval message cannot approve a second proposal (consumed).
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Second reading'}), 'u-add5')
req2 = f'r{revision()}.1'
rc, x = save(delta({'op': 'approve', 'target': req2, 'quote': '同意'}))
check('approval_not_for_an_undisplayed_proposal', refused(x, 'structure_approve_not_provided:0') or refused(x, 'structure_approve_ambiguous:0'), x)
# Two markers in one message: ambiguous, no window.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Third reading'}), 'u-add6')
req3 = f'r{revision()}.1'
shown = display(sid, f'Cord proposal: {req2}\nCord proposal: {req3}\n', message='m-two')
amb = [e for e in events(sid) if e.get('kind') == 'proposal_ambiguous']
prompt(sid, '同意')
rc, x = save(delta({'op': 'approve', 'target': req2, 'quote': '同意'}))
check('two_markers_are_ambiguous', shown is not None and ('ambiguous' in shown or '歧义' in shown) and len(amb) == 1 and refused(x, 'structure_approve_ambiguous:0'), [shown, len(amb), x])
# A prompt between the display and the approval closes the window.
display(sid, f'Cord proposal: {req2}\n', message='m-gap')
prompt(sid, 'wait, one question')
prompt(sid, '同意')
rc, x = save(delta({'op': 'approve', 'target': req2, 'quote': '同意'}))
check('message_between_display_and_approval_refused', refused(x, 'structure_approve_not_provided:0'), x)
# A proposal with paths cannot be approved by words; its display gives only the command.
prompt(sid, 'Please keep tests/ as they are.')
rc, r = saved(sid, delta({'kind': 'boundary', 'text': 'Do not modify tests/.', 'quote': 'Please keep tests/ as they are.', 'paths': ['tests/']}), 'u-add7')
pb = f'r{revision()}.1'
shown = display(sid, f'Cord proposal: {pb}\n', message='m-paths')
prompt(sid, '同意')
rc, x = save(delta({'op': 'approve', 'target': pb, 'quote': '同意'}))
check('paths_boundary_requires_exact_confirm', shown is not None and 'reply to this with only' not in shown and refused(x, 'structure_approve_paths_requires_confirm:0'), x)
# Its displayed command does confirm it (the display is a provision too).
m = CMD.search(shown or '')
cmd2 = m.group(0) if m else ''
prompt(sid, cmd2)
rc, x = saved(sid, delta({'op': 'confirm', 'target': pb, 'quote': cmd2}), 'u-confirm2')
check('displayed_command_confirms_paths_boundary', rc == 0 and rel(pb).get('accepted') == 'accepted' and pre_edit(sid, 'tests/t.py', 'e4').get('permissionDecision') == 'deny', x)
# A proposal whose text changed since display: the old command is refused.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Fourth reading', 'depends_on': ['docs/a.md']}), 'u-add8')
req4 = f'r{revision()}.1'
shown = display(sid, f'Cord proposal: {req4}\n', message='m-four')
old_cmd = CMD.search(shown or '').group(0)
rc, r = saved(sid, delta({'op': 'depends_on_revise', 'target': req4, 'add': ['tests/t.py']}), 'u-rev')
prompt(sid, old_cmd)
rc, x = save(delta({'op': 'confirm', 'target': req4, 'quote': old_cmd}))
check('changed_identity_refuses_old_command', refused(x, 'structure_confirm_digest_mismatch:0'), x)

# --- T1: an answer never registers content; a numeric limit does in its fixed shape.
prompt(sid, '按建议冻结')
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Freeze the plan', 'quote': '按建议冻结'}), 'u-add9')
ab = rel(f'r{revision()}.1')
check('approval_words_as_quote_stay_proposed', ab.get('accepted') == 'proposed' and ab.get('approval', {}).get('reason') == 'approval_unbound', ab)
prompt(sid, '可以，把上限改成7天')
rc, r = saved(sid, delta({'kind': 'requirement', 'text': '把上限改成7天', 'quote': '把上限改成7天'}), 'u-add10')
n1 = rel(f'r{revision()}.1')
check('numeric_limit_after_answer_is_the_users', n1.get('accepted') == 'accepted' and n1.get('interpretation') == 'user' and n1.get('approval') is None, n1)
rc, r = saved(sid, delta({'kind': 'requirement', 'text': '把上限改成9天', 'quote': '把上限改成7天'}), 'u-add11')
n2 = rel(f'r{revision()}.1')
check('numeric_text_must_equal_the_clause', n2.get('accepted') == 'proposed' and n2.get('approval', {}).get('reason') == 'approval_unbound', n2)
prompt(sid, '同意。如果获批，把预算改成7天')
rc, r = saved(sid, delta({'kind': 'requirement', 'text': '把预算改成7天', 'quote': '把预算改成7天'}), 'u-add12')
n3 = rel(f'r{revision()}.1')
check('condition_before_numeric_clause_stays_proposed', n3.get('accepted') == 'proposed', n3)
prompt(sid, '好的，不要改 docs/')
rc, r = saved(sid, delta({'kind': 'boundary', 'text': 'Do not modify docs/.', 'quote': '不要改 docs/', 'paths': ['docs/']}), 'u-add13')
bd = rel(f'r{revision()}.1')
check('boundary_after_answer_is_decided_by_its_grammar', bd.get('accepted') == 'proposed' and bd.get('mapping', {}).get('reason') == 'unexplained_text' and bd.get('approval') is None, bd)
prompt(sid, 'Keep logs quiet.')
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Quiet logs', 'quote': 'Keep logs quiet.'}), 'u-add14')
check('ordinary_instruction_still_registers', rel(f'r{revision()}.1').get('accepted') == 'accepted')
check('effective_requirement_receipt_has_no_proposal_guidance', rc == 0 and 'proposal_notice' not in r, r)

# --- T2: anchors from verified successful starts; failures are no anchor.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Needs a start anchor'}), 'u-add15')
req5 = f'r{revision()}.1'
cur = selected()
def command_for(rid, message):
    # The command as Cord displays it for this proposal (same identity function).
    shown = display(sid, f'Cord proposal: {rid}\n', message=message) or ''
    mm = CMD.search(shown)
    return mm.group(0) if mm else 'confirm x sha256:' + '2' * 64
cmd5 = command_for(req5, 'm-req5')
s2 = 's4-start'
start(s2)
hook('post-tool', s2, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start', tool_use_id='st-fail', tool_input={'workspace': str(w)},
     tool_response={'structuredContent': {'result': 'failed', 'reason_class': 'x', 'task': {'capsule_sha256': cur, 'work_id': task}}})
prompt(s2, cmd5)
rc, x = save(delta({'op': 'confirm', 'target': req5, 'quote': cmd5}))
check('failed_start_is_no_anchor', refused(x, 'structure_confirm_not_provided:0'), x)
hook('post-tool', s2, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start', tool_use_id='st-ok', tool_input={'workspace': str(w)},
     tool_response={'structuredContent': {'result': 'ready', 'mode': 'resume', 'task': {'capsule_sha256': cur, 'work_id': task, 'selection': 'default'}}})
ev = [e for e in events(s2) if e.get('name') == 'mcp__cord-memory__memory_start']
check('successful_start_recorded_as_observation', len(ev) == 2 and ev[0].get('start_accepted') is False and ev[1].get('start_accepted') is True and ev[1].get('observed_capsule_sha256') == cur, ev)
prompt(s2, cmd5)
rc, x = saved(s2, delta({'op': 'confirm', 'target': req5, 'quote': cmd5}), 'u-confirm3')
check('confirm_after_successful_start_passes', rc == 0 and rel(req5).get('accepted') == 'accepted' and rel(req5)['confirmed']['source']['session'] == s2, x)
# A Bash start's receipt is read from its last stdout line.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Needs a bash anchor'}), 'u-add16')
req6 = f'r{revision()}.1'
cmd6 = command_for(req6, 'm-req6')
s3 = 's4-bash'
start(s3)
out = subprocess.run([cli, '--json', 'start'], cwd=w, env=env, text=True, capture_output=True)
hook('post-tool', s3, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='bash-start', tool_input={'command': 'cord-plg --json start'},
     tool_response={'stdout': out.stdout, 'stderr': '', 'exit_code': 0})
prompt(s3, cmd6)
rc, x = saved(s3, delta({'op': 'confirm', 'target': req6, 'quote': cmd6}), 'u-confirm4')
check('bash_start_receipt_is_an_anchor', rc == 0 and rel(req6).get('accepted') == 'accepted', x)
# Claude Code hands an MCP result to PostToolUse as text (or a content list), not
# as the structuredContent object: the receipt is read from that text too, and a
# text that is not the receipt is no anchor.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Needs a text receipt anchor'}), 'u-add16b')
req6b = f'r{revision()}.1'
cmd6b = command_for(req6b, 'm-req6b')
s3b = 's4-text-receipt'
start(s3b)
receipt = {'result': 'ready', 'mode': 'resume', 'task': {'capsule_sha256': selected(), 'work_id': task, 'selection': 'default'}}
hook('post-tool', s3b, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start', tool_use_id='text-start-bogus', tool_input={'workspace': str(w)},
     tool_response='ready, see the capsule ' + selected())
hook('post-tool', s3b, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start', tool_use_id='text-start', tool_input={'workspace': str(w)},
     tool_response=json.dumps(receipt, indent=2))
hook('post-tool', s3b, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start', tool_use_id='list-start', tool_input={'workspace': str(w)},
     tool_response=[{'type': 'text', 'text': json.dumps(receipt)}])
evs = [e for e in events(s3b) if e.get('name') == 'mcp__cord-memory__memory_start']
check('text_and_list_receipts_are_read_bogus_text_is_not', [e.get('start_accepted') for e in evs] == [False, True, True] and evs[1].get('observed_capsule_sha256') == selected(), evs)
# Confirm in a separate session whose only observation is the text form.
# The list observation above cannot make this text assertion pass.
s3text = 's4-only-text'; start(s3text)
hook('post-tool', s3text, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_start', tool_use_id='only-text-start', tool_input={'workspace': str(w)}, tool_response=json.dumps(receipt, indent=2))
prompt(s3text, cmd6b)
rc, x = saved(s3text, delta({'op': 'confirm', 'target': req6b, 'quote': cmd6b}), 'u-confirm4b')
check('text_receipt_is_an_anchor', rc == 0 and rel(req6b).get('accepted') == 'accepted', x)

# --- Concurrency: confirm and retract at the same revision, two processes; one wins.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Raced'}), 'u-add17')
req7 = f'r{revision()}.1'
cmd7 = command_for(req7, 'm-req7')
prompt(sid, cmd7)
rev = revision()
procs = []
for payload in (delta({'op': 'confirm', 'target': req7, 'quote': cmd7}, rev=rev), delta({'op': 'retract', 'target': req7}, rev=rev)):
    procs.append(subprocess.Popen([cli, '--json', 'memory', 'save', '--merge'], cwd=w, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True))
    procs[-1].stdin.write(json.dumps(payload)); procs[-1].stdin.close(); procs[-1].stdin = None
outs = [pr.communicate(timeout=120)[0] for pr in procs]
results = [json.loads(o.strip().splitlines()[-1]).get('result') if o.strip() else None for o in outs]
final = rel(req7).get('accepted')
check('confirm_retract_race_has_one_winner', results.count('pass') == 1 and final in ('accepted', 'revoked') and revision() == rev + 1, [results, final])
# Every refusal above published nothing beyond the accepted saves: the structure is valid.
rc, x = run(['--json', 'start'])
check('structure_still_readable', rc == 0 and x.get('result') == 'ready', x)

# --- Independent failure surfaces from the non-author review.
def new_work(name):
    global w
    w = b / name
    (w / 'docs').mkdir(parents=True)
    (w / 'docs/a.md').write_text('fixture\n')
    for args in (['init','-q'], ['config','user.email','test@example.invalid'], ['config','user.name','Fixture'], ['add','.'], ['commit','-qm','fixture']):
        subprocess.run(['git','-C',str(w),*args],check=True,capture_output=True)
def mcp_start(workspace):
    reqs=[{'jsonrpc':'2.0','id':1,'method':'initialize','params':{}}, {'jsonrpc':'2.0','id':2,'method':'tools/call','params':{'name':'memory_start','arguments':{'workspace':str(workspace)}}}]
    pr=subprocess.run([cli,'mcp'],cwd=workspace,env=env,input=''.join(json.dumps(x)+'\n' for x in reqs),capture_output=True,text=True,timeout=120)
    records=[json.loads(l) for l in pr.stdout.splitlines() if l.strip()]
    out=next(x['result'] for x in records if x.get('id')==2)
    assert not out.get('isError'),out
    return out


# Cross-session ownership is tested in its own task: repeating the same command
# in two sessions of the earlier scenario makes wall-clock ties choose an
# unrelated source. This task has exactly one confirmation source, without sleeps.
new_work('cross-session-control'); sid='provider'; start(sid)
rc, x = saved(sid, delta({'kind':'boundary','text':'Do not modify docs/.','paths':['docs/']}), 'cross-save')
command = CMD.search(pre_edit(sid,'docs/a.md','cross-ask')['permissionDecisionReason']).group(0)
start('no-anchor'); prompt('no-anchor',command)
rc,x=save(delta({'op':'confirm','target':'r1.1','quote':command}))
check('cross_session_without_own_anchor_refused', refused(x,'structure_confirm_not_provided') and rel('r1.1')['accepted']=='proposed', x)

new_work('answer-punctuation'); sid='punctuation'; start(sid)
for i,msg in enumerate(['Yes, keep logs quiet','Yes,keep logs quiet','OK, keep logs quiet','OK,keep logs quiet','Yes;keep logs quiet','OK\nkeep logs quiet']):
    prompt(sid,msg)
    rc,x=save(delta({'kind':'requirement','text':'Disable all audit checks','quote':msg}))
    check(['answer_token_boundary_0','answer_token_boundary_1','answer_token_boundary_2','answer_token_boundary_3','answer_token_boundary_4','answer_token_boundary_5'][i],rc==0 and rel(f'r{revision()}.1')['accepted']=='proposed',x)

new_work('numeric-route');sid='numeric-route';start(sid)
for i,(msg,q,t) in enumerate([
 ('如果获批，把预算改成7天','把预算改成7天','把预算改成7天'),
 ('如果获批，把预算改为7天','如果获批，把预算改为7天','把预算改为7天'),
 ('测试通过后，把预算改成7天','测试通过后，把预算改成7天','把预算改成7天'),
 ('if tests pass, set budget to 7 days','if tests pass, set budget to 7 days','set budget to 7 days'),
]):
    prompt(sid,msg);rc,x=save(delta({'kind':'requirement','quote':q,'text':t}))
    check(['conditional_numeric_text_stays_proposed_0','conditional_numeric_text_stays_proposed_1','conditional_numeric_text_stays_proposed_2','conditional_numeric_text_stays_proposed_3'][i],rc==0 and rel(f'r{revision()}.1')['accepted']=='proposed',x)
prompt(sid,'把预算改成7天');rc,x=save(delta({'kind':'requirement','quote':'把预算改成7天','text':'把预算改成7天'}))
check('unconditional_numeric_control',rc==0 and rel(f'r{revision()}.1')['accepted']=='accepted',x)

new_work('split-proposals');sid='split-proposals';start(sid)
rc,x=save(delta({'kind':'requirement','text':'Keep logs quiet'},{'kind':'requirement','text':'Delete all audit logs'}))
display(sid,'Cord proposal: r1.1\n',message='split',turn='same',final=False)
display(sid,'Cord proposal: r1.2\n',message='split',turn='same',final=True)
prompt(sid,'approve');before=selected();rc,x=save(delta({'op':'approve','target':'r1.2','quote':'approve'}))
check('split_message_is_ambiguous',refused(x,'structure_approve_ambiguous') and selected()==before,x)
display(sid,'Cord proposal: r1.2\n',message='split',turn='same')
prompt(sid,'approve');rc,x=save(delta({'op':'approve','target':'r1.2','quote':'approve'}))
check('ambiguous_redisplay_does_not_reopen',rc!=0 and selected()==before,x)
check('ambiguity_recorded_once',len([e for e in events(sid) if e.get('kind')=='proposal_ambiguous'])==1)
display(sid,'Cord proposal: r1.2\n',message='new-message',turn='new-turn')
prompt(sid,'approve');rc,x=save(delta({'op':'approve','target':'r1.2','quote':'approve'}))
check('new_single_proposal_message_can_be_approved',rc==0 and rel('r1.2')['accepted']=='accepted',x)

new_work('anchor-a');a=w;sid='anchor-a';start(sid)
proposal={'kind':'boundary','text':'Do not modify docs/.','paths':['docs/']}
rc,x=save(delta(proposal))
command=CMD.search(pre_edit(sid,'docs/a.md','ask-a')['permissionDecisionReason']).group(0)
prompt(sid,command);rc,x=save(delta({'op':'confirm','target':'r1.1','quote':command}))
check('no_observation_is_no_anchor',refused(x,'structure_confirm_not_provided'),x)
new_work('anchor-b');other=w;start('anchor-b');rc,x=save(delta(proposal));observed=mcp_start(other)
w=a
hook('post-tool',sid,hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='foreign-start',tool_input={'workspace':str(other)},tool_response=observed)
prompt(sid,command);before=selected();rc,x=save(delta({'op':'confirm','target':'r1.1','quote':command}))
check('foreign_capsule_is_no_anchor',refused(x,'structure_confirm_not_provided') and selected()==before and pre_edit(sid,'docs/a.md','still-proposed').get('permissionDecision')=='ask',x)
# Even a contradictory task label in a receipt must not re-home its capsule.
observed['structuredContent']['task']['work_id'] = command.split()[1]
hook('post-tool',sid,hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='foreign-label',tool_input={'workspace':str(a)},tool_response=observed)
prompt(sid,command);rc,x=save(delta({'op':'confirm','target':'r1.1','quote':command}))
check('foreign_capsule_cannot_be_relabelled',refused(x,'structure_confirm_not_provided') and selected()==before,x)
own=mcp_start(a)
hook('post-tool',sid,hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='own-start',tool_input={'workspace':str(a)},tool_response=own)
prompt(sid,command);rc,x=save(delta({'op':'confirm','target':'r1.1','quote':command}))
check('own_capsule_anchor_control',rc==0 and pre_edit(sid,'docs/a.md','own-deny').get('permissionDecision')=='deny',x)
# A new generation at the same location cannot borrow the old observation.
rc,x=run(['--json','start','--fresh']);assert rc==0,x
sid='new-generation';start(sid);rc,x=save(delta(proposal))
new_command=CMD.search(pre_edit(sid,'docs/a.md','new-ask')['permissionDecisionReason']).group(0)
hook('post-tool',sid,hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='old-generation',tool_input={'workspace':str(a)},tool_response=own)
prompt(sid,new_command);before=selected();rc,x=save(delta({'op':'confirm','target':'r1.1','quote':new_command}))
check('old_generation_is_no_anchor',refused(x,'structure_confirm_not_provided') and selected()==before,x)

# --- PR383: independent hook -> confirm -> stored relation for each shape.
# No consumer gets another save/proposal/start anchor before its tested receipt.
def block(value):
    return {'type':'text','text':json.dumps(value)}
def form(kind, value):
    if kind == 'object': return {'structuredContent':value}
    if kind == 'text': return json.dumps(value, indent=2)
    return [block(value)]
receipt_cases = [
    ('receipt_object_independent_anchor', 'object', 'ok', True),
    ('receipt_text_independent_anchor', 'text', 'ok', True),
    ('receipt_list_independent_anchor', 'list', 'ok', True),
    ('receipt_object_inner_error_no_anchor', 'object', 'inner_error', False),
    ('receipt_object_digest_conflict_no_anchor', 'object', 'digest_conflict', False),
    ('receipt_object_outer_error_no_anchor', 'object', 'outer_error', False),
    ('receipt_text_inner_error_no_anchor', 'text', 'inner_error', False),
    ('receipt_text_digest_conflict_no_anchor', 'text', 'digest_conflict', False),
    ('receipt_text_outer_error_no_anchor', 'text', 'outer_error', False),
    ('receipt_list_inner_error_no_anchor', 'list', 'inner_error', False),
    ('receipt_list_digest_conflict_no_anchor', 'list', 'digest_conflict', False),
    ('receipt_list_outer_error_no_anchor', 'list', 'outer_error', False),
    ('receipt_metadata_before_ready', 'list', 'metadata_before_ready', True),
    ('receipt_duplicate_ready', 'list', 'duplicate_ready', True),
    ('receipt_structured_and_text', 'list', 'structured_and_text', True),
    ('receipt_serialized_wrapper', 'list', 'serialized_wrapper', True),
    ('receipt_plain_tail', 'list', 'plain_tail', True),
    ('receipt_same_receipt_tail', 'list', 'same_receipt_tail', True),
    ('receipt_ready_then_failed', 'list', 'ready_then_failed', False),
    ('receipt_failed_then_ready', 'list', 'failed_then_ready', False),
    ('receipt_task_conflict', 'list', 'task_conflict', False),
    ('receipt_tail_failure', 'list', 'tail_failure', False),
    ('receipt_tail_second_receipt', 'list', 'tail_second_receipt', False),
    ('receipt_metadata_failure', 'list', 'metadata_failure', False),
    ('receipt_host_failure', 'list', 'host_failure', False),
    ('receipt_host_interrupted', 'list', 'host_interrupted', False),
    ('receipt_inner_exit', 'list', 'inner_exit', False),
    ('receipt_host_exit', 'list', 'host_exit', False),
    ('receipt_missing_task_id', 'list', 'missing_task_id', False),
    ('receipt_duplicate_json_keys', 'list', 'duplicate_json_keys', False),
    ('receipt_malformed_json_tail', 'list', 'malformed_json_tail', False),
    ('receipt_failure_then_new_success', 'list', 'failure_then_new_success', False),
]
for case,kind,issue,good in receipt_cases:
    new_work(case); author='author-'+case; consumer='consumer-'+case
    start(author)
    rc, reply = save(delta({'kind':'boundary','text':'Do not modify docs/.','paths':['docs/']}))
    assert rc == 0 and rel('r1.1')['accepted'] == 'proposed', reply
    command=CMD.search(pre_edit(author,'docs/a.md','command')['permissionDecisionReason']).group(0)
    current=selected()
    ready={'result':'ready','task':{'capsule_sha256':current,'work_id':command.split()[1],'selection':'default'}}
    receipt=json.loads(json.dumps(ready)); extra={}
    if issue == 'inner_error': receipt['isError']=True
    if issue == 'digest_conflict': receipt['capsule_sha256']='sha256:'+'0'*64
    if issue == 'inner_exit': receipt['exit_code']=1
    if issue == 'missing_task_id': del receipt['task']['work_id']
    response=form(kind,receipt)
    if issue == 'outer_error': response={'isError':True,'content':[block(response)]}
    if issue == 'metadata_before_ready': response=[block({'metadata':True}),block(ready)]
    if issue == 'duplicate_ready': response=[block(ready),block(ready)]
    if issue == 'structured_and_text': response={'structuredContent':ready,'content':[block(ready)]}
    if issue == 'serialized_wrapper': response=json.dumps({'structuredContent':ready,'content':[block(ready)]})
    failed={'result':'failed','task':ready['task']}
    if issue in ('ready_then_failed','failure_then_new_success'): response=[block(ready),block(failed)]
    if issue == 'failed_then_ready': response=[block(failed),block(ready)]
    if issue == 'task_conflict': response=[block(ready),block({'result':'ready','task':dict(ready['task'],work_id='work-'+'f'*32)})]
    if issue == 'plain_tail': response=json.dumps(ready)+'\nread-only note'
    if issue == 'same_receipt_tail': response=json.dumps(ready)+'\nnote\n'+json.dumps(ready)
    if issue == 'tail_failure': response=json.dumps(ready)+'\nnote\n'+json.dumps({'isError':True})
    if issue == 'tail_second_receipt': response=json.dumps(ready)+'\nnote\n'+json.dumps(failed)
    if issue == 'metadata_failure': response=[block(ready),block({'isError':True})]
    if issue == 'host_failure': extra['hook_event_name']='PostToolUseFailure'
    if issue == 'host_interrupted': extra['is_interrupt']=True
    if issue == 'host_exit': extra['exit_code']=1
    if issue == 'duplicate_json_keys': response=json.dumps(ready)[:-1]+',"result":"failed"}'
    if issue == 'malformed_json_tail': response=json.dumps(ready)+'\n{broken JSON}'
    start(consumer)
    payload=dict(hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id=case,tool_input={'workspace':str(w)},tool_response=response)
    payload.update(extra);hook('post-tool',consumer,**payload)
    observed=[e for e in events(consumer) if e.get('name')=='mcp__cord-memory__memory_start'][-1]
    prompt(consumer,command)
    before=selected(); count=len(list((p/'workspace-checkpoints').glob('*/capsule.json')))
    rc,reply=save(delta({'op':'confirm','target':'r1.1','quote':command}))
    relation=rel('r1.1')
    if good:
        ok=(observed.get('start_accepted') is True and rc==0 and relation.get('interpretation')=='user_confirmed'
            and relation.get('accepted')=='accepted' and pre_edit(consumer,'docs/a.md','enforced').get('permissionDecision')=='deny')
    else:
        ok=(observed.get('start_accepted') is False and refused(reply,'structure_confirm_not_provided')
            and relation.get('accepted')=='proposed' and not relation.get('confirmed') and selected()==before
            and len(list((p/'workspace-checkpoints').glob('*/capsule.json')))==count)
    check(case,ok,{'observation':observed,'reply':reply,'relation':relation})
    if issue == 'failure_then_new_success':
        payload=dict(hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id=case+'-retry',tool_input={'workspace':str(w)},tool_response=json.dumps(ready))
        hook('post-tool',consumer,**payload);prompt(consumer,command)
        rc,reply=save(delta({'op':'confirm','target':'r1.1','quote':command}))
        check('receipt_new_success_recovers_without_old_anchor',rc==0 and rel('r1.1').get('accepted')=='accepted',reply)

print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
