#!/bin/sh
# W7-c (task-structure contract, delivery): D2 unknowns are delivered by group.
# On a host whose compaction signal is observed (claude-code) only new or
# changed groups follow an instruction, with the decision view's own lines;
# a structure revision and a compaction still send the whole view; the first
# screen keeps every unknown; any other host keeps the whole-view rule.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/unknown-groups.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; DS="$BOX/dataset"; mkdir -p "$PREFIX/home" "$WORK/tests" "$WORK/src" "$DS" "$BOX/home-registered/.claude"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=deps\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
git -C "$W" init -q; git -C "$W" config user.email x@y; git -C "$W" config user.name x
printf 'a1\n' >"$W/src/a.py"; printf 'b1\n' >"$W/src/b.py"; printf 'c1\n' >"$W/src/c.py"; printf 'def test(): pass\n' >"$W/tests/test_x.py"
git -C "$W" add -A; git -C "$W" commit -qm base
printf 'id,label\n1,pos\n' >"$DS/train.csv"; printf 'id,label\n3,pos\n' >"$DS/holdout.csv"
# A user settings file with Cord's MessageDisplay hook registered (as the installer writes it).
printf '{"hooks":{"MessageDisplay":[{"matcher":"","hooks":[{"type":"command","command":"env CORD_PLG_HOST=claude-code %s/bin/cord-plg-native --prefix %s --mode hook hook message-display","timeout":10}]}]}}\n' "$PREFIX" "$PREFIX" >"$BOX/home-registered/.claude/settings.json"

bad=1
if python3 -B - "$BOX" "$W" "$DS" <<'PY'
import hashlib, json, os, re, subprocess, sys
from pathlib import Path

box, work, ds = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix / 'home'), CORD_PLG_HOST='claude-code')


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def run(args, payload, cwd=work):
    p = subprocess.run([cli, *args], cwd=cwd, env=env, input=payload, text=True,
                       capture_output=True, timeout=60)
    return p.stdout.strip()


def hook(sub, sid, **payload):
    return run(['hook', sub], json.dumps(dict(session_id=sid, cwd=str(work), **payload)))


def context(out):
    return json.loads(out)['hookSpecificOutput'].get('additionalContext', '') if out else ''


def save(fields, cwd=work):
    out = run(['--json', 'memory', 'save', '--merge'], json.dumps(fields), cwd)
    return json.loads(out.splitlines()[-1]) if out else {}


def screen(cwd=work):
    return run(['start', '--agent'], '', cwd)


def structure(cwd=work):
    r = json.loads(run(['--json', 'memory', 'report'], '', cwd) or '{}')
    return (r.get('result_part') or {}).get('structure') or {}


def line(text, rid):
    return next((l for l in text.splitlines() if f'[{rid}]' in l), '')


def token(text, rid, edge):
    m = re.search(re.escape(rid) + r'\] .*changed, now (sha256:[0-9a-f]{64}) \[' + re.escape(edge) + r'\]', text)
    return m.group(1) if m else None


def display(sid, delta, message):
    # The final user report through the MessageDisplay hook (registered host);
    # a redisplay of the same message id shows that message's report again.
    out = run(['hook', 'message-display'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='MessageDisplay',
              turn_id='t-' + message, message_id=message, index=0, final=True, delta=delta)))
    return json.loads(out)['hookSpecificOutput'].get('displayContent', '') if out else ''


def events(sid):
    return [json.loads(l) for l in (prefix / 'sessions' / sid / 'events.jsonl').read_text().splitlines() if l.strip()]


def pre_edit(sid, path):
    out = hook('pre-tool', sid, hook_event_name='PreToolUse', tool_name='Edit',
               tool_input={'file_path': str(work / path)})
    return json.loads(out)['hookSpecificOutput'] if out else {}


sid = 'deps-1'
run(['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
hook('user-prompt', sid, hook_event_name='UserPromptSubmit',
     prompt='Keep A consistent with src/a.py. Keep B consistent with src/b.py. C must stay fast.')
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='Do not modify tests/.')
saved = save({'objective': 'deps', 'stage': 'registering', 'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'A follows a.py', 'quote': 'Keep A consistent with src/a.py.', 'depends_on': ['src/a.py']},
    {'kind': 'requirement', 'text': 'B follows b.py', 'quote': 'Keep B consistent with src/b.py.', 'depends_on': ['src/b.py']},
    {'kind': 'requirement', 'text': 'C stays fast', 'quote': 'C must stay fast.'},
    {'kind': 'boundary', 'text': 'Tests stay unchanged', 'quote': 'Do not modify tests/.', 'paths': ['tests/']}]}})
check('registered', saved.get('result') == 'pass')
def prompt(sid, text):
    return context(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text))
def last_delivery(sid):
    d = [e for e in events(sid) if e.get('kind') == 'structure_delivered']
    return d[-1] if d else {}
full0 = prompt(sid, 'Go.')
# P1: after a full delivery, a resource change sends only the new group, with the view's own line.
(work / 'src/a.py').write_text('a2\n')
inc = prompt(sid, 'Next.')
check('P1_incremental_lists_only_the_changed_relation', '[r1.1]' in inc and '[r1.2]' not in inc and '[r1.4]' not in inc and 'new unknown or recheck group' in inc)
check('P1_record_says_incremental', (last_delivery(sid).get('unknown_groups') or {}).get('mode') == 'incremental')
# P2: nothing new, nothing sent.
check('P2_unchanged_not_resent', prompt(sid, 'Again.') == '')
# P3: the same resource changing again is delivered again.
(work / 'src/a.py').write_text('a3\n')
check('P3_changed_again_redelivers', '[r1.1]' in prompt(sid, 'More.'))
# P4: an unrelated undeclared relation turning unknown is its own new group (r1.3 after code moves).
(work / 'src/c.py').write_text('c2\n')
p4 = prompt(sid, 'Code moved.')
check('P4_other_groups_not_repeated', '[r1.1]' not in p4)
# P4b: r1.3 (undeclared) turned unknown with the first code move in P1; a later
# basis move stays quiet (codex §35.3), so nothing at all is sent here.
check('P4b_pre_undeclared_was_provided', 'not declared' in line(inc, 'r1.3'))
check('P4b_undeclared_basis_move_stays_quiet', p4 == '')
# P5: a structure revision still re-sends the whole view (other structure changes are not swallowed).
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='D must be documented.')
s2 = save({'structure_delta': {'read_revision': 1, 'changes': [{'kind': 'requirement', 'text': 'D documented', 'quote': 'D must be documented.'}]}})
full = prompt(sid, 'After revision.')
check('P5_revision_resends_full_view', s2.get('result') == 'pass' and '[r1.2]' in full and '[r1.4]' in full)
# P6: compaction resends the whole view, unknowns included.
hook('pre-compact', sid, hook_event_name='PreCompact', trigger='auto')
after = prompt(sid, 'After compaction.')
check('P6_compaction_resends_full_view_with_unknowns', '[r1.1]' in after and '[r1.2]' in after and 'needs recheck' in line(after, 'r1.1'))
# P7: the current-state first screen still lists every unknown.
scr = screen()
check('P7_first_screen_keeps_all_unknowns', 'needs recheck' in line(scr, 'r1.1'))
check('P7b_first_screen_keeps_the_undeclared_unknown', 'not declared' in line(scr, 'r1.3'))
# P9 (F2b): a reason that goes away is said once, without claiming completion.
(work / 'src/a.py').write_text('a1\n')
rec = prompt(sid, 'Restored a.')
check('P9_recovery_is_said', 'went away' in rec and '[r1.1]' in rec and 'Recovered' in rec)
check('P9_recovery_recorded', 'r1.1' in ((last_delivery(sid).get('unknown_groups') or {}).get('recovered') or []))
check('P9_recovery_said_once', prompt(sid, 'Still restored.') == '')
# P10 (S1): a delivery whose record fails is sent again with the next instruction.
(work / 'src/b.py').write_text('b9\n')
ev = prefix / 'sessions' / sid / 'events.jsonl'
mode = ev.stat().st_mode
ev.chmod(0o444)
count = lambda: sum(1 for e in events(sid) if e.get('kind') == 'structure_delivered')
before_fail = count()
try:
    failed = prompt(sid, 'Record fails.')
finally:
    ev.chmod(mode)
check('P10_fault_injected_record_not_written', count() == before_fail)
check('P10_notice_still_shown_when_record_fails', '[r1.2]' in failed)
again2 = prompt(sid, 'Record works.')
check('P10_failed_record_is_sent_again', '[r1.2]' in again2 and count() == before_fail + 1)
check('P10_then_quiet', '[r1.2]' not in prompt(sid, 'After record.'))
# P11 (F1): in a crowded structure the changed relation is sent although the
# whole view leaves it out, and it is not silenced afterwards.
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='\n'.join(
    [f'Extra rule {i} must keep its long and detailed description intact for review, including every listed edge case and message.' for i in range(10)]
    + ['Keep E consistent with src/e.py.']))
(work / 'src/e.py').write_text('e1\n')
rev_now = structure().get('revision')
crowd = save({'structure_delta': {'read_revision': rev_now, 'changes': [
    {'kind': 'requirement', 'text': f'Extra rule {i} must keep its long and detailed description intact for review, including every listed edge case and message.',
     'quote': f'Extra rule {i} must keep its long and detailed description intact for review, including every listed edge case and message.'} for i in range(10)]
    + [{'kind': 'requirement', 'text': 'E follows e.py', 'quote': 'Keep E consistent with src/e.py.', 'depends_on': ['src/e.py']}]}})
check('P11_crowded_structure_saved', crowd.get('result') == 'pass')
after_crowd = prompt(sid, 'After crowd.')
late = next((l.split('[', 1)[1].split(']', 1)[0] for l in screen().splitlines() if 'E follows e.py' in l and '[' in l), None)
(work / 'src/e.py').write_text('e2\n')
only = prompt(sid, 'E changed.')
check('P11_pre_whole_view_leaves_it_out', late is not None and f'[{late}]' not in after_crowd and 'not shown' in after_crowd)
check('P11_new_group_in_crowded_view_is_sent', late is not None and f'[{late}]' in only and 'src/e.py' in line(only, late) and 'changed' in line(only, late))
check('P11_notice_within_budget', len(only.encode()) <= 1500)
quiet = prompt(sid, 'Quiet now.')
check('P11_not_repeated_after', late is not None and f'[{late}]' not in quiet and 'error' not in quiet.lower())
# P12: four long requirements on four files change at once, then recover at
# once; every notice stays within 1500 UTF-8 bytes, each relation is sent and
# said recovered exactly once, the record says only what the text said.
names = [f'src/m{i}.py' for i in range(4)]
for n in names:
    (work / n).write_text('m1\n')
longtext = ['要求 %d：必须与 %s 的规格保持完全一致，包括每一个边界条件、错误码和日志格式，' % (i, n) + '细节' * 40 for i, n in enumerate(names)]
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='\n'.join(longtext))
rev_now = structure().get('revision')
many = save({'structure_delta': {'read_revision': rev_now, 'changes': [
    {'kind': 'requirement', 'text': t, 'quote': t, 'depends_on': [n]} for t, n in zip(longtext, names)]}})
check('P12_saved', many.get('result') == 'pass')
prompt(sid, '保存之后。')
ids = [l.split('[', 1)[1].split(']', 1)[0] for l in screen().splitlines() if '必须与 src/m' in l and '[' in l]
for n in names:
    (work / n).write_text('m2\n')
seen = []; sizes = []
for k in range(6):
    t = prompt(sid, '继续第 %d 次。' % k)
    sizes.append(len(t.encode()))
    seen += [i for i in ids if f'[{i}]' in t and 'Recovered' not in t and '已恢复' not in t]
    if t == '':
        break
check('P12_pre_needs_more_than_one_notice', sum(1 for x in sizes if x) >= 2)
check('P12_changed_each_sent_once', len(ids) == 4 and sorted(seen) == sorted(ids))
for n in names:
    (work / n).write_text('m1\n')
said = []; recorded = []
for k in range(6):
    t = prompt(sid, '恢复后第 %d 次。' % k)
    sizes.append(len(t.encode()))
    said += [i for i in ids if f'[{i}]' in t]
    rec_now = (last_delivery(sid).get('unknown_groups') or {}).get('recovered') or []
    if t:
        recorded += [i for i in rec_now if i in ids]
        check('P12_record_only_what_text_said_%d' % k, all(f'[{i}]' in t for i in rec_now))
    if t == '':
        break
check('P12_recovered_each_said_once', sorted(said) == sorted(ids) and sorted(recorded) == sorted(ids))
check('P12_every_notice_within_budget', sizes and max(sizes) <= 1500)
# A second workspace keeps these structures small enough to save.
work = box / 'work-b'
work.mkdir()
for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
    subprocess.run(['git', '-C', str(work), *args], check=True)
(work / 'src').mkdir()
(work / 'src/q.py').write_text('q1\n')
subprocess.run(['git', '-C', str(work), 'add', '-A'], check=True)
subprocess.run(['git', '-C', str(work), 'commit', '-qm', 'base'], check=True)
sid3 = 'deps-b'
run(['start', '--hook'], json.dumps(dict(session_id=sid3, cwd=str(work), hook_event_name='SessionStart', source='startup')))
# P13 (F1b): a line that mentions an omitted relation does not deliver it.
pad = ' It must keep every documented field, order and message exactly as specified in the shared design.' * 3
texts = [f'First rule mentions [r1.4] for context.{pad}'] + [f'Rule {i} follows src/q.py.{pad}' for i in (2, 3, 4)]
hook('user-prompt', sid3, hook_event_name='UserPromptSubmit', prompt='\n'.join(texts))
f1 = save({'objective': 'f1b', 'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': t, 'quote': t, 'depends_on': ['src/q.py']} for t in texts]}}, cwd=work)
check('P13_saved', f1.get('result') == 'pass')
(work / 'src/q.py').write_text('q2\n')
first = prompt(sid3, 'Go on.')
own = lambda text, rid: any(l.lstrip().startswith(f'- [{rid}]') for l in text.splitlines())
check('P13_pre_view_mentions_but_omits_r1_4', '[r1.4]' in first and not own(first, 'r1.4'))
rec_first = last_delivery(sid3).get('unknown_groups') or {}
first_ids = [r for g in rec_first.get('groups') or [] for r in g.get('relations') or []]
check('P13_full_record_only_shown_members', 'r1.4' not in first_ids and all(own(first, r) for r in first_ids))
later = ''.join(prompt(sid3, 'Next %d.' % k) for k in range(4))
check('P13_omitted_member_sent_later', own(later, 'r1.4'))
# P14: sixteen relations of one group recover at once and are said over
# several notices, each exactly once; records follow the text.
more = [f'Clause {i} holds for src/q.py.' for i in range(16)]
hook('user-prompt', sid3, hook_event_name='UserPromptSubmit', prompt='\n'.join(more))
rv = structure(cwd=work).get('revision')
f2 = save({'structure_delta': {'read_revision': rv, 'changes': [
    {'kind': 'requirement', 'text': t, 'quote': t, 'depends_on': ['src/q.py']} for t in more]}}, cwd=work)
check('P14_saved', f2.get('result') == 'pass')
''.join(prompt(sid3, 'Drain %d.' % k) for k in range(8))
(work / 'src/q.py').write_text('q3\n')
''.join(prompt(sid3, 'Changed %d.' % k) for k in range(8))
ids16 = [l.lstrip()[3:].split(']', 1)[0] for l in screen(cwd=work).splitlines() if 'holds for src/q.py' in l and l.lstrip().startswith('- [')]
(work / 'src/q.py').write_text('q2\n')
said = []; rounds = 0; sizes = []
for k in range(10):
    t = prompt(sid3, 'Back %d.' % k)
    if not t:
        break
    rounds += 1; sizes.append(len(t.encode()))
    recd = (last_delivery(sid3).get('unknown_groups') or {}).get('recovered') or []
    check('P14_record_matches_text_%d' % k, all(f'[{i}]' in t for i in recd))
    said += [i for i in recd if i in ids16]
check('P14_pre_sixteen', len(ids16) == 16)
check('P14_recovery_spans_rounds', rounds >= 2)
check('P14_each_recovered_once', sorted(said) == sorted(ids16))
check('P14_within_budget', sizes and max(sizes) <= 1500)
work = box / 'work'
# P8: a host without an observed compaction signal keeps the earlier rule (whole view on any unknown change).
env['CORD_PLG_HOST'] = 'codex'
sid2 = 'deps-codex'
run(['start', '--hook'], json.dumps(dict(session_id=sid2, cwd=str(work), hook_event_name='SessionStart', source='startup')))
prompt(sid2, 'Hi.')
(work / 'src/b.py').write_text('b2\n')
cx = prompt(sid2, 'Changed b.')
check('P8_codex_keeps_whole_view_on_unknown_change', '[r1.2]' in cx and '[r1.4]' in cx and 'new unknown or recheck group' not in cx)
check('P8_codex_record_has_no_group_mode', 'unknown_groups' not in last_delivery(sid2))
print('summary pass=%d failed=%d' % (sum(checks), len(checks) - sum(checks)))
sys.exit(0 if all(checks) else 1)
PY
then bad=0; fi
