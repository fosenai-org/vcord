#!/bin/sh
# SR-6b-2a: a settlement proposal. The agent proposes that a group of
# requirements in force be settled (their one-time matter is done); Cord
# shows it to the user for consent; the agent can withdraw it whole; the user's
# own agreeing words, said after the group was shown, put the whole group out
# of force (SR-6b-2b). Black-box, on the route users run.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/structure-settle.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work/docs"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=structure-settle\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/docs/a.md"; git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import hashlib, json, os, shutil, subprocess, sys
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
store = p / 'workspace-checkpoints'
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:700]), flush=True)
def run(args, data=None):
    r = subprocess.run([cli, *args], cwd=w, env=env, input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=120)
    try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
def hook(sub, sid, **payload):
    return run(['hook', sub], dict(session_id=sid, cwd=str(w), **payload))[1]
def start(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup'))[1]
def prompt(sid, text, **extra):
    hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text, **extra)
def display(sid, delta, message, turn='t-1', final=True, **extra):
    named = {k: v for k, v in dict(message_id=message, turn_id=turn).items() if v is not None}
    out = hook('message-display', sid, hook_event_name='MessageDisplay', index=0, final=final, delta=delta, **named, **extra)
    return (out.get('hookSpecificOutput') or {}).get('displayContent') if isinstance(out, dict) else None
def save(data, work=None):
    return run(['--json'] + (['--work-id', work] if work else []) + ['memory', 'save', '--merge'], data)
def capsule(sha):
    return json.loads((store / sha[7:] / 'capsule.json').read_text())
def selected(work=None):
    return run(['--json'] + (['--work-id', work] if work else []) + ['start'])[1].get('continuation', {}).get('capsule_sha256')
def structure(work=None):
    cur = selected(work)
    return capsule(cur).get('structure', {}) if cur else {}
def rel(rid, work=None):
    return next((r for r in structure(work).get('relations', []) if r['id'] == rid), {})
def marks(work=None):
    return {r['id']: r['settle_proposed'] for r in structure(work).get('relations', []) if 'settle_proposed' in r and r['accepted'] != 'revoked'}
def delta(*changes, work=None):
    return {'structure_delta': {'read_revision': structure(work).get('revision', 0), 'changes': list(changes)}}
def events(sid, kind=None):
    all_ = [json.loads(l) for l in (p / 'sessions' / sid / 'events.jsonl').read_text().splitlines()]
    return [e for e in all_ if kind is None or e.get('kind') == kind]
def refused(reply, reason):
    return reply.get('result') != 'pass' and reason in json.dumps(reply)
def member(rid, item=None, basis=None):
    m = {'target': rid, 'item': item or f'{rid} was done on 11-17'}
    if basis: m['basis'] = basis
    return m
def propose(*members):
    return {'op': 'settle_propose', 'reason': 'done', 'members': [m if isinstance(m, dict) else member(m) for m in members]}
RETRACT = {'op': 'settle_retract'}
def label():
    ms = marks()
    i = next(iter(ms.values()))['instance'] if ms else None
    return f"s{i['revision']}.{i['index']}" if i else None
def find(value, key):
    if isinstance(value, dict):
        if key in value: return value[key]
        for v in value.values():
            r = find(v, key)
            if r is not None: return r
    if isinstance(value, list):
        for v in value:
            r = find(v, key)
            if r is not None: return r
    return None
def details(work=None, sha=None):
    sha = sha or selected(work)
    if sha is None: return None, {'no_selected_capsule': work}
    rc, out = run(['--json'] + (['--work-id', work] if work else []) + ['memory', 'details', '--field', 'structure', '--capsule', sha])
    return find(out, 'settlement'), out
def elsewhere(view):
    return ((view or {}).get('recorded_elsewhere') or {}).get('records') or []
def state():
    # The latest record of the pending proposal, wherever it is: navigation,
    # never what the caller's own session was shown.
    s, _ = details()
    return (elsewhere(s) or [{}])[-1].get('state') if s else None
def reshape(change):
    # A capsule as an older or partial writer left it: the selected capsule
    # with `change` applied, stored whole and selected in its place.
    head = selected(); shape = capsule(head); change(shape)
    data = (json.dumps(shape, ensure_ascii=False, sort_keys=True, separators=(',', ':')) + '\n').encode()
    other = 'sha256:' + hashlib.sha256(data).hexdigest()
    leaf = store / other[7:] / 'capsule.json'
    leaf.parent.mkdir(mode=0o700, exist_ok=True); leaf.write_bytes(data); leaf.chmod(0o600)
    moved = 0
    for f in store.rglob('*.json'):
        try: v = json.loads(f.read_text())
        except (ValueError, OSError): continue
        if isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == head:
            v.update(capsule_sha256=other, capsule_path=str(leaf)); f.write_text(json.dumps(v) + '\n'); f.chmod(0o600); moved += 1
    return moved, head

sid = 'settle-main'
start(sid)
WORDS = ['Install it once.', 'Run the batch once.', 'Always check CI before a merge.', 'Publish the note once.', 'Never touch docs/.']
for text in WORDS: prompt(sid, text)
# A save that continues no checkpoint has no place a proposal could be born at.
rc, x = save({'objective': 'fresh', 'structure_delta': {'read_revision': 0, 'changes': [propose('r1.1')]}})
check('a_first_save_cannot_propose_a_settlement', (refused(x, 'structure_settle_task_unresolved:0') or refused(x, 'structure_settle_parent_required:0')) and selected() is None, x)
rc, r = save({'objective': 'settle fixture', **delta(
    {'kind': 'requirement', 'text': 'install once', 'quote': WORDS[0]},
    {'kind': 'requirement', 'text': 'one batch', 'quote': WORDS[1]},
    {'kind': 'requirement', 'text': 'check CI before every merge', 'quote': WORDS[2]},
    {'kind': 'requirement', 'text': 'publish the note', 'quote': WORDS[3]},
    {'kind': 'boundary', 'text': 'never touch docs', 'quote': WORDS[4]},
    {'kind': 'requirement', 'text': 'agent reading one'},
    {'kind': 'requirement', 'text': 'agent reading two'},
    {'kind': 'requirement', 'text': 'agent reading three'},
    {'kind': 'requirement', 'text': 'agent reading four'},
    {'kind': 'requirement', 'text': 'agent reading five'},
    {'kind': 'requirement', 'text': 'agent reading six'},
    {'kind': 'requirement', 'text': 'agent reading seven'})})
R = ['r1.1', 'r1.2', 'r1.3', 'r1.4']; BOUNDARY = 'r1.5'; P = ['r1.6', 'r1.7', 'r1.8', 'r1.9', 'r1.10', 'r1.11', 'r1.12']
check('fixture_requirements_in_force', rc == 0 and all(rel(i).get('accepted') == 'accepted' for i in R + [BOUNDARY]) and all(rel(i).get('accepted') == 'proposed' for i in P), r)

# --- A. Proposing, and what refuses the whole proposal.
before = selected()
for name, change, reason in [
    ('a_boundary_is_not_settled', propose('r1.1', BOUNDARY), 'structure_settle_member_ineligible:0'),
    ('a_proposal_is_not_settled', propose('r1.1', P[0]), 'structure_settle_member_ineligible:0'),
    ('a_member_named_twice_is_refused', propose('r1.1', 'r1.1'), 'structure_settle_member_repeated:0'),
    ('more_than_eight_members_are_refused', propose(*['r1.1'] * 9), 'structure_settle_members_invalid:0'),
    ('a_member_without_its_matter_is_refused', {'op': 'settle_propose', 'reason': 'done', 'members': [{'target': 'r1.1'}, member('r1.2')]}, 'structure_settle_item_missing:0'),
]:
    rc, x = save(delta(change))
    check(name, refused(x, reason) and selected() == before and not marks(), x)
rc, x = save(delta({'op': 'revoke', 'target': 'r1.4', 'quote': 'never said that'}, propose('r1.1')))
check('a_refused_set_leaves_no_mark', rc != 0 and selected() == before and not marks(), x)
rc, x = save(delta(propose('r1.2', member('r1.1', basis={'kind': 'instruction', 'quote': WORDS[0]}))))
ms = marks(); first_instance = ms.get('r1.1', {}).get('instance')
check('a_proposal_marks_its_members_and_nothing_leaves_force', rc == 0 and set(ms) == {'r1.1', 'r1.2'} and first_instance == ms['r1.2']['instance']
      and first_instance.get('parent') == before and all(rel(i).get('accepted') == 'accepted' and rel(i).get('applicable') is not False for i in R), [x, ms])
said = ms.get('r1.1', {}).get('basis') or {}
check('an_instruction_basis_is_the_located_record', said.get('session') == sid and isinstance(said.get('line'), int) and said.get('quote') == WORDS[0]
      and said.get('prompt_sha256', '').startswith('sha256:'), said)
rc, x = save(delta(propose('r1.3')))
check('one_group_at_a_time', refused(x, 'structure_settle_group_pending:0'), x)

# --- E (first part). A details read has no session the host vouches for; and
# nothing was shown anywhere yet.
view, raw = details()
check('details_have_no_session_of_their_own', view is not None and view.get('group') == label() and view.get('members') == ['r1.1', 'r1.2'] and view.get('whole') is True
      and view['provision'] == {'state': 'no_session', 'window': 'closed'} and view['recorded_elsewhere'].get('state') == 'read' and elsewhere(view) == [], raw)

# --- C. The block Cord shows for consent.
first_label = label()
shown = display(sid, f'These look done.\n\nCord settlement: {first_label}\n', message='m-s1')
provided = events(sid, 'settlement_provided')
check('the_block_shows_each_member_and_what_agreeing_means', shown is not None and '[r1.1] install once' in shown and '[r1.2] one batch' in shown
      and 'r1.1 was done on 11-17' in shown and 'not checked' in shown and WORDS[0] in shown and 'No basis that can be looked up' in shown
      and 'the 2 requirement(s) below stop being in force, all together' in shown and 'Cord has not judged' in shown, shown)
TASK = (provided[0].get('instance') or {}).get('task', {}).get('work_id') if provided else None
check('the_block_shows_both_ways_to_agree', shown is not None and provided and 'Reply with only "approve"' in shown
      and f"`confirm settlement {TASK} {provided[0].get('identity')}`" in shown and 'no other reply settles anything' in shown, shown)
check('the_display_is_recorded_as_shown_for_consent', len(provided) == 1 and provided[0].get('stage') == 'consent' and provided[0].get('rule') == 'cord-settle/v1'
      and provided[0].get('group') == first_label and provided[0].get('instance') == first_instance and provided[0].get('members') == ['r1.1', 'r1.2']
      and provided[0].get('identity', '').startswith('sha256:'), provided)
first_identity = provided[0].get('identity') if provided else None
again = display(sid, f'These look done.\n\nCord settlement: {first_label}\n', message='m-s1')
check('a_redisplay_shows_the_same_text_and_records_nothing', again == shown and len(events(sid, 'settlement_provided')) == 1, again)
view, raw = details()
pv = (elsewhere(view) or [{}])[-1]
check('details_say_where_a_display_was_recorded_and_not_that_the_caller_saw_it', (view or {}).get('provision') == {'state': 'no_session', 'window': 'closed'}
      and len(elsewhere(view)) == 1 and pv.get('state') == 'provided' and pv.get('stage') == 'consent' and pv.get('session') == sid and isinstance(pv.get('line'), int), raw)
check('details_tell_the_agent_what_to_show_and_what_to_save', (view or {}).get('identity') == first_identity and (view or {}).get('show') == f'Cord settlement: {first_label}'
      and ((view or {}).get('agree') or {}).get('op') == 'settle' and ((view or {}).get('agree') or {}).get('group') == first_identity
      and (view or {}).get('withdraw') == {'op': 'settle_retract'}, view)
none = display(sid, 'Cord settlement: s999.0\n', message='m-none')
refusals = events(sid, 'settlement_not_provided')
check('a_label_that_is_not_pending_is_not_provided', none is not None and 'not provided' in none
      and len(events(sid, 'settlement_provided')) == 1 and not events(sid, 'settlement_incomplete')
      and len(refusals) == 1 and refusals[0].get('group') == 's999.0' and refusals[0].get('reason') == 'not_pending' and 'identity' not in refusals[0], [none, refusals])
none2 = display(sid, 'Cord settlement: s999.0\n', message='m-none')
check('a_refused_marker_shown_again_records_nothing_more', none2 == none and len(events(sid, 'settlement_not_provided')) == 1, none2)

# --- D (first part). A label is not what a group is agreed by, and an
# approval after another display agrees to nothing.
prompt(sid, 'approve')
before = selected()
rc, x = save(delta({'op': 'settle', 'group': first_label, 'quote': 'approve'}))
check('a_label_is_not_what_a_group_is_agreed_by', refused(x, 'structure_settle_digest_mismatch:0') and selected() == before
      and all(rel(i).get('accepted') == 'accepted' and rel(i).get('applicable') is not False for i in R), x)
rc, x = save(delta({'op': 'settle', 'group': first_identity, 'quote': 'approve'}))
check('an_approval_after_another_display_settles_nothing', refused(x, 'structure_settle_not_provided:0') and selected() == before
      and set(marks()) == {'r1.1', 'r1.2'}, x)

# --- B. Which proposal it is.
rc, x = save(delta({'kind': 'suggestion', 'text': 'an unrelated note'}))
shown2 = display(sid, f'Again.\n\nCord settlement: {first_label}\n', message='m-s2')
latest = events(sid, 'settlement_provided')[-1]
check('an_unrelated_save_changes_neither_instance_nor_identity', rc == 0 and marks().get('r1.1', {}).get('instance') == first_instance
      and latest.get('message_id') == 'm-s2' and latest.get('identity') == first_identity, [x, latest])
rc, x = save(delta({'op': 'settle_retract', 'target': 'r1.1'}))
check('one_member_cannot_be_withdrawn_alone', rc != 0 and set(marks()) == {'r1.1', 'r1.2'}, x)
rc, x = save(delta(RETRACT))
check('the_group_is_withdrawn_whole_and_stays_in_force', rc == 0 and not marks() and all(rel(i).get('accepted') == 'accepted' for i in R) and details()[0] is None, x)
rc, x = save(delta(propose('r1.2', member('r1.1', basis={'kind': 'instruction', 'quote': WORDS[0]}))))
second_label = label()
display(sid, f'Once more.\n\nCord settlement: {second_label}\n', message='m-s3')
latest = events(sid, 'settlement_provided')[-1]
stale = display(sid, f'Old one.\n\nCord settlement: {first_label}\n', message='m-s4')
check('withdrawn_and_proposed_again_is_another_proposal', rc == 0 and second_label != first_label and marks()['r1.1']['instance'] != first_instance
      and latest.get('group') == second_label and latest.get('identity') not in (None, first_identity)
      and stale is not None and 'not provided' in stale and events(sid, 'settlement_provided')[-1].get('message_id') == 'm-s3', [second_label, latest, stale])
rc, x = save(delta(RETRACT, propose('r1.2', member('r1.1', basis={'kind': 'instruction', 'quote': WORDS[0]}))))
third = marks().get('r1.1', {}).get('instance', {})
check('withdrawn_and_proposed_in_one_set_differs_by_its_index', rc == 0 and third.get('index') == 1 and third.get('revision') == structure().get('revision') and label() == f"s{third.get('revision')}.1", [x, third])

# Two callbacks in a fresh session, with the second group actually pending.
def split_groups(session, message, second_turn):
    start(session)
    pending = label()
    first = display(session, 'Cord settlement: s999.0', message=message, turn='split')
    second = display(session, f'Cord settlement: {pending}', message=message, turn=second_turn)
    repeated = display(session, f'Cord settlement: {pending}', message=message, turn=second_turn)
    ambiguous = events(session, 'settlement_ambiguous')
    return (pending and 'not provided' in (first or '') and 'ambiguous' in (second or '')
            and repeated == second and len(ambiguous) == 1
            and set(ambiguous[0].get('groups', [])) == {pending, 's999.0'}
            and not events(session, 'settlement_provided'))

check('split_groups_with_one_missing_turn_are_ambiguous', split_groups('split-turn', 'same-message', None))
check('split_groups_without_message_ids_are_ambiguous', split_groups('split-unnamed', None, 'split'))

# --- D. Ambiguity and the natural approval window.
group = label()
amb = display(sid, f'Both.\n\nCord proposal: {P[0]}\n\nCord settlement: {group}\n', message='m-a1')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_proposal_and_a_settlement_in_one_message_are_ambiguous', amb is not None and 'ambiguous' in amb and len([e for e in events(sid, 'settlement_ambiguous') if e.get('message_id') == 'm-a1']) == 1
      and not [e for e in events(sid, 'proposal_provided') if e.get('message_id') == 'm-a1'] and rc != 0 and rel(P[0]).get('accepted') == 'proposed', [amb, x])
check('details_say_ambiguous', state() == 'ambiguous', details()[1])
amb2 = display(sid, f'Two.\n\nCord settlement: {group}\n\nCord settlement: s999.0\n', message='m-a2')
check('two_groups_in_one_message_are_ambiguous', amb2 is not None and 'ambiguous' in amb2 and not [e for e in events(sid, 'settlement_provided') if e.get('message_id') == 'm-a2'], amb2)
part = display(sid, f'First part.\n\nCord settlement: {group}\n', message='m-a3')
rest = display(sid, f'Second part.\n\nCord proposal: {P[0]}\n', message='m-a3')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_message_shown_in_parts_is_ambiguous_once_both_kinds_arrive', part is not None and 'settlement proposal' in part and rest is not None and 'ambiguous' in rest
      and rc != 0 and rel(P[0]).get('accepted') == 'proposed' and state() == 'ambiguous', [part, rest, x])
# A marker that cannot be provided was still shown. In one message, before or
# after a proposal, it makes the message ambiguous; in a later message it
# closes the window the proposal opened.
bad = display(sid, 'First part.\n\nCord settlement: s999.0\n', message='m-a4')
rest = display(sid, f'Second part.\n\nCord proposal: {P[0]}\n', message='m-a4')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_refused_settlement_marker_then_a_proposal_in_one_message_is_ambiguous', bad is not None and 'not provided' in bad and rest is not None and 'ambiguous' in rest
      and not [e for e in events(sid, 'proposal_provided') if e.get('message_id') == 'm-a4'] and rc != 0 and rel(P[0]).get('accepted') == 'proposed', [bad, rest, x])
first = display(sid, f'First part.\n\nCord proposal: {P[0]}\n', message='m-a5')
bad = display(sid, 'Second part.\n\nCord settlement: s999.0\n', message='m-a5')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_proposal_then_a_refused_settlement_marker_in_one_message_is_ambiguous', first is not None and P[0] in first and bad is not None and 'ambiguous' in bad
      and rc != 0 and rel(P[0]).get('accepted') == 'proposed', [first, bad, x])
display(sid, f'My reading.\n\nCord proposal: {P[0]}\n', message='m-p5')
display(sid, 'And this.\n\nCord settlement: s999.0\n', message='m-p6')
prompt(sid, 'approve')
before = selected()
rc, x = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_refused_settlement_marker_closes_the_window_an_earlier_proposal_opened', refused(x, 'structure_approve_not_provided:0') and selected() == before
      and rel(P[0]).get('accepted') == 'proposed', x)
# A proposal is shown alone, then another message shows the group: the next
# approval approves neither.
display(sid, f'My reading.\n\nCord proposal: {P[0]}\n', message='m-p1')
display(sid, f'And these.\n\nCord settlement: {group}\n', message='m-p2')
prompt(sid, 'approve')
before = selected()
rc, x = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_group_shown_closes_the_window_an_earlier_proposal_opened', refused(x, 'structure_approve_not_provided:0') and selected() == before
      and rel(P[0]).get('accepted') == 'proposed' and set(marks()) == {'r1.1', 'r1.2'} and rel('r1.1').get('applicable') is not False, x)
display(sid, f'My reading.\n\nCord proposal: {P[1]}\n', message='m-p3')
prompt(sid, '<task-notification>\n<task-id>b1</task-id>\n<summary>Monitor event: "progress"</summary>\n</task-notification>')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[1], 'quote': 'approve'}))
check('a_notification_closes_the_window', refused(x, 'structure_approve_not_provided:0') and rel(P[1]).get('accepted') == 'proposed', x)
display(sid, f'My reading.\n\nCord proposal: {P[2]}\n', message='m-p4')
hook('post-tool', sid, hook_event_name='PostToolUse', tool_name='Read', tool_use_id='u-read', tool_input={'file_path': str(w / 'docs/a.md')}, tool_response='x')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[2], 'quote': 'approve'}))
check('a_tool_result_does_not_close_the_window', rc == 0 and rel(P[2]).get('accepted') == 'accepted', x)
# A callback that does not say which message it is cannot be told apart from
# another display of its turn. Between two instructions a settlement marker
# and a proposal are then one ambiguous message: in either order, when only
# one of the two is unnamed, and when the proposal is shown again.
BADMARK = 'A marker.\n\nCord settlement: s999.0\n'; PROP = f'My reading.\n\nCord proposal: {P[1]}\n'
def pair(first, second, again=False):
    a = display(sid, first[0], message=first[1]); b = display(sid, second[0], message=second[1])
    c = display(sid, second[0], message=second[1]) if again else None
    prompt(sid, 'approve')
    before = selected()
    rc, x = save(delta({'op': 'approve', 'target': P[1], 'quote': 'approve'}))
    return rc != 0 and selected() == before and rel(P[1]).get('accepted') == 'proposed', [a, b, c, x]
kept_closed, seen = pair((BADMARK, None), (PROP, None), again=True)
check('a_refused_marker_then_a_proposal_without_message_ids_is_ambiguous', kept_closed and 'ambiguous' in (seen[1] or '') and 'ambiguous' in (seen[2] or ''), seen)
kept_closed, seen = pair((PROP, None), (BADMARK, None))
check('a_proposal_then_a_refused_marker_without_message_ids_is_ambiguous', kept_closed and 'ambiguous' in (seen[1] or ''), seen)
kept_closed, seen = pair((BADMARK, 'm-n1'), (PROP, None))
check('a_named_marker_and_an_unnamed_proposal_are_ambiguous', kept_closed and 'ambiguous' in (seen[1] or ''), seen)
kept_closed, seen = pair((BADMARK, None), (PROP, 'm-n2'))
check('an_unnamed_marker_and_a_named_proposal_are_ambiguous', kept_closed and 'ambiguous' in (seen[1] or ''), seen)
# Control: two messages that each say which they are stay two messages.
display(sid, BADMARK, message='m-n3')
alone = display(sid, f'My reading.\n\nCord proposal: {P[3]}\n', message='m-n4')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[3], 'quote': 'approve'}))
check('a_named_proposal_after_a_named_refused_marker_is_approved', alone is not None and 'ambiguous' not in alone and rc == 0 and rel(P[3]).get('accepted') == 'accepted', [alone, x])
# A marker displayed while the session's binding cannot be used was shown and
# belongs to no task. The window the session had open is closed: also once
# the binding works again, the proposal is shown again before it is approved.
display(sid, PROP, message='m-u1')
head = selected()
def points_at_head(path):
    try: v = json.loads(path.read_text())
    except (ValueError, OSError): return False
    return isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == head
pointers = [x for x in store.rglob('*.json') if points_at_head(x)]
for x in pointers: x.rename(x.with_suffix('.hold'))
try: lost = display(sid, BADMARK, message='m-u2')
finally:
    for x in pointers: x.with_suffix('.hold').rename(x)
prompt(sid, 'approve')
before = selected()
rc, x = save(delta({'op': 'approve', 'target': P[1], 'quote': 'approve'}))
unbound = events(sid, 'display_unbound')
check('a_marker_shown_while_the_binding_is_unusable_closes_the_window', len(pointers) >= 1 and lost is not None and 'shown again' in lost and len(unbound) == 1
      and unbound[0].get('message_id') == 'm-u2' and not [e for e in events(sid) if e.get('message_id') == 'm-u2' and e.get('kind', '').startswith('settlement_')]
      and refused(x, 'structure_approve_not_provided:0') and selected() == before and rel(P[1]).get('accepted') == 'proposed', [len(pointers), lost, unbound, x])
display(sid, PROP, message='m-u3')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[1], 'quote': 'approve'}))
check('shown_again_once_the_binding_works_the_proposal_is_approved', rc == 0 and rel(P[1]).get('accepted') == 'accepted', x)
# A turn id that only one of two callbacks carries does not split a message:
# not one both name, and not one neither names (in either order, shown again).
def shown(target): return f'My reading.\n\nCord proposal: {target}\n'
def stays_proposed(target):
    prompt(sid, 'approve')
    before = selected()
    rc, x = save(delta({'op': 'approve', 'target': target, 'quote': 'approve'}))
    return rc != 0 and selected() == before and rel(target).get('accepted') == 'proposed', x
d1 = display(sid, BADMARK, message='m-t1'); d2 = display(sid, shown(P[0]), message='m-t1', turn=None)
kept_closed, x = stays_proposed(P[0])
check('one_message_id_and_a_turn_id_only_one_callback_carries_is_one_message', kept_closed and 'ambiguous' in (d2 or ''), [d1, d2, x])
d1 = display(sid, shown(P[0]), message=None, turn=None); d2 = display(sid, BADMARK, message=None); d3 = display(sid, shown(P[0]), message=None, turn=None)
kept_closed, x = stays_proposed(P[0])
check('no_message_id_and_a_turn_id_only_one_callback_carries_is_one_message', kept_closed and 'ambiguous' in (d2 or '') and 'ambiguous' in (d3 or ''), [d1, d2, d3, x])
# Controls: two turns that are both known and differ are two messages, and a
# host notification ends the stretch for the display as it does for the save.
display(sid, BADMARK, message=None, turn='t-8')
alone = display(sid, shown(P[4]), message=None, turn='t-9')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[4], 'quote': 'approve'}))
check('unnamed_displays_of_two_known_turns_are_two_messages', 'ambiguous' not in (alone or 'ambiguous') and rc == 0 and rel(P[4]).get('accepted') == 'accepted', [alone, x])
display(sid, BADMARK, message=None)
prompt(sid, '<task-notification>\n<task-id>b2</task-id>\n<summary>Monitor event: "progress"</summary>\n</task-notification>')
alone = display(sid, shown(P[5]), message=None)
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[5], 'quote': 'approve'}))
check('a_notification_ends_the_stretch_for_the_display_too', 'ambiguous' not in (alone or 'ambiguous') and rc == 0 and rel(P[5]).get('accepted') == 'accepted', [alone, x])

# --- F. A group that is no longer whole.
prompt(sid, 'lift r1.2')
rc, x = save(delta({'op': 'revoke', 'target': 'r1.2', 'quote': 'lift r1.2'}))
broken = display(sid, f'Still these.\n\nCord settlement: {group}\n', message='m-b1')
view, raw = details()
check('a_group_that_lost_a_member_is_not_provided', rc == 0 and rel('r1.2').get('accepted') == 'revoked' and 'settle_proposed' not in rel('r1.2')
      and broken is not None and 'no longer whole' in broken and not [e for e in events(sid, 'settlement_provided') if e.get('message_id') == 'm-b1']
      and view is not None and view.get('whole') is False, [x, broken, raw])
rest = display(sid, f'And my reading.\n\nCord proposal: {P[0]}\n', message='m-b1')
prompt(sid, 'approve')
rc1, x1 = save(delta({'op': 'approve', 'target': P[0], 'quote': 'approve'}))
check('a_broken_group_then_a_proposal_in_one_message_is_ambiguous', rest is not None and 'ambiguous' in rest and rc1 != 0 and rel(P[0]).get('accepted') == 'proposed'
      and [e.get('reason') for e in events(sid, 'settlement_not_provided') if e.get('message_id') == 'm-b1'] == ['not_whole'], [rest, x1])
rc, x = save(delta(RETRACT, propose(member('r1.3', item='CI passed on the last merge', basis={'kind': 'backing'}))))
group = label()
backed = display(sid, f'This one.\n\nCord settlement: {group}\n', message='m-b2')
check('a_broken_group_is_withdrawn_and_the_next_proposed_at_once', rc == 0 and set(marks()) == {'r1.3'} and details()[0].get('whole') is True, x)
check('a_check_that_is_not_on_record_is_not_called_a_basis', backed is not None and 'No basis that can be looked up: the proposal names a recorded check and none can be read now (none)' in backed, backed)
# Which check stands behind the requirement, and its state now, are part of
# what was shown: another check in the same state is another identity, and so
# is the same check once it no longer holds.
def backed_as(globs, message):
    rc, x = save({'stage_note': 'evidence ' + message, 'backed_by': [{'relation': 'r1.3', 'paths': {'unchanged': globs}}]})
    text = display(sid, f'This one.\n\nCord settlement: {group}\n', message=message)
    return rc, text, events(sid, 'settlement_provided')[-1]
rc_a, text_a, rec_a = backed_as(['src1/**'], 'm-k1')
rc_b, text_b, rec_b = backed_as(['src2/**'], 'm-k2')
check('another_check_in_the_same_state_is_another_identity', rc_a == 0 and rc_b == 0 and 'unchanged src1/**), state now current' in (text_a or '')
      and 'unchanged src2/**), state now current' in (text_b or '') and rec_a.get('message_id') == 'm-k1' and rec_b.get('message_id') == 'm-k2'
      and rec_a.get('identity') != rec_b.get('identity') and marks().get('r1.3', {}).get('instance') == rec_a.get('instance') == rec_b.get('instance'), [text_a, text_b])
again = display(sid, f'This one.\n\nCord settlement: {group}\n', message='m-k3')
same = events(sid, 'settlement_provided')[-1]
(w / 'src2').mkdir(); (w / 'src2/a.txt').write_text('changed\n')
subprocess.run(['git', '-C', str(w), 'add', '-A'], check=True); subprocess.run(['git', '-C', str(w), 'commit', '-qm', 'touch src2'], check=True)
after = display(sid, f'This one.\n\nCord settlement: {group}\n', message='m-k4')
moved_on = events(sid, 'settlement_provided')[-1]
check('the_same_check_in_another_state_is_another_identity', same.get('message_id') == 'm-k3' and same.get('identity') == rec_b.get('identity')
      and moved_on.get('message_id') == 'm-k4' and 'state now failed' in (after or '') and moved_on.get('identity') not in (None, rec_b.get('identity')), [again, after])

# --- C (last part). A group too large to show whole is not shown cut.
long_words = [f'Do one-time matter number {i} once.' for i in range(8)]
for text in long_words: prompt(sid, text)
rc, x = save(delta(RETRACT))
for i in range(8):
    rc_i, x_i = save(delta({'kind': 'requirement', 'text': f'第{i}件一次性事项：' + '办理完毕后即告结束。' * 45, 'quote': long_words[i]}))
    if rc_i: rc, x = rc_i, x_i
big = [r['id'] for r in structure()['relations'] if r['text'].startswith('第')]
rc2, x2 = save(delta(propose(*big)))
group = label()
cut = display(sid, f'All of these.\n\nCord settlement: {group}\n', message='m-big')
inc = events(sid, 'settlement_incomplete')
check('a_group_too_large_to_show_is_recorded_incomplete_and_not_provided', rc == 0 and rc2 == 0 and len(big) == 8 and cut is not None and 'display budget' in cut
      and len(inc) == 1 and inc[0].get('group') == group and not [e for e in events(sid, 'settlement_provided') if e.get('message_id') == 'm-big'], [x, x2, cut])
check('details_say_incomplete', state() == 'incomplete', details()[1])
save(delta(RETRACT))

# --- G. Fidelity.
# An explicit task, so that it can be forked.
rc, made = run(['--json', 'start', '--new-task'])
task = made.get('work_id')
save({'objective': 'PARENT_TASK', 'constraints': [], 'stage': 's', 'unresolved': [], 'evidenceRefs': [], 'next': 'n'}, work=task)
family = 'settle-family'
start(family)
for text in ['Ship the build once.', 'Tag the release once.', 'Post the notes once.']: prompt(family, text, work_id=task)
rc0, x0 = save(delta({'kind': 'requirement', 'text': 'ship once', 'quote': 'Ship the build once.'}, {'kind': 'requirement', 'text': 'tag once', 'quote': 'Tag the release once.'},
                     {'kind': 'requirement', 'text': 'post once', 'quote': 'Post the notes once.'}, work=task), work=task)
ids = [r['id'] for r in structure(task).get('relations', []) if r['accepted'] == 'accepted']
rc, x = save(delta(propose(*ids[:2]), work=task), work=task)
parent_head = selected(task)
rc1, forked = run(['--json', '--work-id', task, 'memory', 'fork'], {'kind': 'fork', 'expected_parent': parent_head})
child = forked.get('work_id')
child_view, child_raw = details(work=child) if child else (None, forked)
inherited = marks(work=child) if child else {}
rc2, x2 = save(delta(RETRACT, work=child), work=child) if child else (1, {})
rc3, x3 = save(delta(propose(ids[2]), work=child), work=child) if child and len(ids) == 3 else (1, {})
check('a_forked_task_sees_no_pending_group_before_any_save', rc0 == 0 and rc == 0 and len(ids) == 3 and details(work=task)[0] is not None and child not in (None, task)
      and set(inherited) == set(ids[:2]) and child_view is None and refused(x2, 'structure_settle_none_pending:0')
      and rc3 == 0 and set(marks(work=child)) == {ids[2]} and set(marks(work=task)) == set(ids[:2]), [x0, x, forked, child_raw, x2, x3])
# Consent given in the parent is the parent's. A child forked with the marks
# cannot use it, in the parent's session or in its own; the parent then
# settles and the child keeps the requirements in force; a child forked after
# that inherits them settled and cannot bring them back into force.
def label_of(work):
    i = next(iter(marks(work=work).values()))['instance']
    return f"s{i['revision']}.{i['index']}"
rc1, forked = run(['--json', '--work-id', task, 'memory', 'fork'], {'kind': 'fork', 'expected_parent': selected(task)})
child2 = forked.get('work_id')
display(family, f'Both are done.\n\nCord settlement: {label_of(task)}\n', message='m-fork', work_id=task)
shown_p = [e for e in events(family, 'settlement_provided') if e.get('message_id') == 'm-fork']
ident_p = shown_p[-1].get('identity') if shown_p else None
prompt(family, 'approve', work_id=task)
before_child = selected(child2)
agree = {'op': 'settle', 'group': ident_p, 'quote': 'approve'}
rc2, x2 = save(delta(agree, work=child2), work=child2)
start('settle-child'); prompt('settle-child', 'approve', work_id=child2)
rc3, x3 = save(delta(agree, work=child2), work=child2)
check('a_child_cannot_use_the_consent_its_parent_was_given', rc1 == 0 and child2 not in (None, task, child) and ident_p and rc2 != 0 and rc3 != 0
      and refused(x2, 'structure_quote_not_found:0') and refused(x3, 'structure_settle_group_not_pending:0')
      and selected(child2) == before_child and all(rel(i, child2).get('applicable') is True for i in ids[:2]), [forked, ident_p, x2, x3])
rc4, x4 = save(delta(agree, work=task), work=task)
check('the_parent_settling_leaves_the_child_in_force', rc4 == 0 and all(rel(i, task).get('applicable') is False and (rel(i, task).get('inapplicable_reason') or {}).get('code') == 'settled' for i in ids[:2])
      and selected(child2) == before_child and all(rel(i, child2).get('applicable') is True for i in ids[:2]), [x4, rel(ids[0], task), rel(ids[0], child2)])
# The child proposes the same two itself: its group is its own, and the
# parent's consent is still not consent to it.
rc7, x7 = save(delta(propose(*ids[:2]), work=child2), work=child2)
before_child = selected(child2)
prompt('settle-child', 'approve', work_id=child2)
rc8, x8 = save(delta(agree, work=child2), work=child2)
check('a_childs_own_group_is_not_agreed_by_the_parents_consent', rc7 == 0 and set(marks(work=child2)) == set(ids[:2]) and rc8 != 0 and 'structure_settle_' in json.dumps(x8)
      and selected(child2) == before_child and all(rel(i, child2).get('applicable') is True for i in ids[:2]), [x7, x8])
rc5, forked = run(['--json', '--work-id', task, 'memory', 'fork'], {'kind': 'fork', 'expected_parent': selected(task)})
child3 = forked.get('work_id')
prompt(family, 'Drop ship once.', work_id=child3)
before3 = selected(child3)
rc6, x6 = save(delta({'op': 'revoke', 'target': ids[0], 'quote': 'Drop ship once.'}, work=child3), work=child3)
screen3 = subprocess.run([cli, '--work-id', child3, 'start', '--agent'], cwd=w, env=env, text=True, capture_output=True, timeout=120).stdout if child3 else ''
check('a_child_forked_after_inherits_the_requirements_settled', rc5 == 0 and child3 not in (None, task, child, child2) and structure(child3).get('format') == 'settle/v1'
      and all(rel(i, child3).get('applicable') is False and (rel(i, child3).get('inapplicable_reason') or {}).get('group') == ident_p for i in ids[:2])
      and refused(x6, 'structure_target_settled:0') and selected(child3) == before3
      and f'[{ids[0]}]' not in screen3 and f'[{ids[2]}]' in screen3, [forked, rel(ids[0], child3), x6, screen3[-500:]])
rc, x = save(delta(propose('r1.1', 'r1.3')))
# A writer that kept only some of the marks leaves no smaller valid group.
def drop_one(shape):
    for r in shape['structure']['relations']:
        if r['id'] == 'r1.3': r.pop('settle_proposed')
moved, _ = reshape(drop_one)
view, raw = details()
half = display(sid, f'Half.\n\nCord settlement: {label()}\n', message='m-half')
rc, x = save(delta(RETRACT, propose('r1.1')))
check('a_group_with_only_some_of_its_marks_is_not_whole', moved >= 1 and selected() is not None and view is not None and view.get('whole') is False and view.get('members') == ['r1.1']
      and half is not None and 'no longer whole' in half and rc == 0 and details()[0].get('whole') is True, [moved, raw, half, x])

# A requirement an older writer recorded without saying it is applicable is
# not a member, and a group holding one is not whole.
def unsaid(shape):
    for r in shape['structure']['relations']:
        if r['id'] == 'r1.1': r.pop('applicable')
moved, _ = reshape(unsaid)
view, raw = details()
old = display(sid, f'Old shape.\n\nCord settlement: {label()}\n', message='m-old')
rc, x = save(delta(RETRACT))
before = selected()
rc2, x2 = save(delta(propose('r1.1')))
check('a_requirement_not_recorded_as_applicable_is_not_a_member', moved >= 1 and 'applicable' not in rel('r1.1') and view is not None and view.get('whole') is False
      and old is not None and 'no longer whole' in old and rc == 0 and refused(x2, 'structure_settle_member_ineligible:0') and selected() == before and not marks(), [moved, raw, old, x, x2])
rc, x = save(delta(propose('r1.4')))
check('fixture_a_group_is_pending_again', rc == 0 and set(marks()) == {'r1.4'}, x)

# A marker displayed for another task that is known to be another is not this
# task's message: this task's proposal, shown alone, is approved.
rc_new, made = run(['--json', 'start', '--new-task'])
other = made.get('work_id')
rc_other, _ = save({'objective': 'another task', 'stage': 'other', 'next': 'wait'}, work=other)
prompt(sid, 'go on')  # a new stretch: this task's own earlier previews are not in it
theirs = display(sid, BADMARK, message=None, work_id=other)
ours = display(sid, shown(P[6]), message=None)
prompt(sid, 'approve')
rc, x = save(delta({'op': 'approve', 'target': P[6], 'quote': 'approve'}))
check('another_tasks_marker_is_not_this_tasks_message', rc_new == 0 and rc_other == 0 and other and 'ambiguous' not in (ours or 'ambiguous')
      and rc == 0 and rel(P[6]).get('accepted') == 'accepted', [other, rc_new, rc_other, theirs, ours, x])

# --- G. Agreeing (SR-6b-2b). One group is pending: r1.4.
def first_screen():
    return subprocess.run([cli, 'start', '--agent'], cwd=w, env=env, text=True, capture_output=True, timeout=120).stdout
def consent_block(message):
    out = display(sid, f'This one is done.\n\nCord settlement: {label()}\n', message=message)
    rec = [e for e in events(sid, 'settlement_provided') if e.get('message_id') == message]
    return out, (rec[-1].get('identity') if rec else None)
def unchanged(target, before):
    return selected() == before and rel(target).get('applicable') is not False and 'inapplicable_reason' not in (rel(target) or {'inapplicable_reason': 1}) or (selected() == before and rel(target).get('inapplicable_reason') is None)
prompt(sid, 'next')
check('fixture_one_group_pending_before_agreeing', set(marks()) == {'r1.4'} and '[r1.4]' in first_screen(), marks())
block, ident = consent_block('m-g1')
# Words that are neither an approval nor the command settle nothing.
prompt(sid, 'fine by me')
before = selected()
rc, x = save(delta({'op': 'settle', 'group': ident, 'quote': 'fine by me'}))
check('words_that_are_not_an_approval_settle_nothing', refused(x, 'structure_settle_not_approval:0') and unchanged('r1.4', before), x)
# An approval that is not the message right after the display settles nothing.
prompt(sid, 'approve')
rc, x = save(delta({'op': 'settle', 'group': ident, 'quote': 'approve'}))
check('an_approval_that_does_not_follow_the_display_settles_nothing', refused(x, 'structure_settle_not_provided:0') and unchanged('r1.4', before), x)
# Another identity than the group has now.
block, ident = consent_block('m-g2')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'settle', 'group': 'sha256:' + '0' * 64, 'quote': 'approve'}))
check('another_identity_than_the_groups_settles_nothing', refused(x, 'structure_settle_digest_mismatch:0') and unchanged('r1.4', before), x)
# Shown for consent, then the very next message approves: the group is settled.
block, ident = consent_block('m-g3')
prompt(sid, 'approve')
rc, x = save(delta({'op': 'settle', 'group': ident, 'quote': 'approve'}))
done = rel('r1.4'); why = done.get('inapplicable_reason') or {}
check('an_approval_right_after_the_display_settles_the_group', rc == 0 and done.get('accepted') == 'accepted' and done.get('applicable') is False
      and why.get('code') == 'settled' and why.get('group') == ident and why.get('method') == 'approval' and why.get('source', {}).get('quote') == 'approve'
      and 'settle_proposed' not in done and structure().get('format') == 'settle/v1' and not marks(), [x, done])
screen = first_screen()
ctx = json.dumps(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='What is in force now?'), ensure_ascii=False)
check('a_settled_requirement_is_not_shown_as_in_force', '[r1.4]' not in screen and 'r1.4' not in ctx and '[r1.3]' in screen and details()[0] is None, [screen[-600:], ctx[-300:]])
# It is not revoked on top of being settled, and its words can be said again.
prompt(sid, 'Drop the note requirement.')
before = selected()
rc, x = save(delta({'op': 'revoke', 'target': 'r1.4', 'quote': 'Drop the note requirement.'}))
check('a_settled_requirement_is_not_revoked', refused(x, 'structure_target_settled:0') and selected() == before and rel('r1.4').get('accepted') == 'accepted', x)
prompt(sid, WORDS[3])
rc, x = save(delta({'kind': 'requirement', 'text': 'publish the note', 'quote': WORDS[3]}))
again = [r for r in structure().get('relations', []) if r.get('text') == 'publish the note']
check('the_same_words_register_a_new_requirement', rc == 0 and len(again) == 2 and again[0].get('applicable') is False and again[1].get('applicable') is True
      and again[1]['id'] != 'r1.4' and again[1].get('accepted') == 'accepted', [[(r['id'], r.get('accepted'), r.get('applicable')) for r in again], rc, x.get('reason')])
# The exact command settles a group that was shown earlier, with other
# messages in between; and names one group only.
rc, x = save(delta(propose(member('r1.3', item='CI was checked for the last merge'))))
block, ident2 = consent_block('m-g4')
prompt(sid, 'What does that mean?')
command = f'confirm settlement {TASK} {ident2}'
prompt(sid, command)
rc2, x2 = save(delta({'op': 'settle', 'group': ident2, 'quote': command}))
why = rel('r1.3').get('inapplicable_reason') or {}
check('the_exact_command_settles_a_group_shown_earlier', rc == 0 and block is not None and command in block and rc2 == 0
      and rel('r1.3').get('applicable') is False and why.get('method') == 'exact' and why.get('group') == ident2, [x, x2, block])
# Registration reads the originals behind what was settled: both groups, one
# agreed by an approval and one by the command, qualify as they are. With the
# display behind the command turned into an earlier version's preview, the
# task is not registered; with the record as it was, it qualifies again.
def register():
    st = run(['--json', 'start'])[1]
    return run(['--json', '--work-id', st['task']['work_id'], 'memory', 'register-task', '--workspace', str(w),
                '--expected-capsule', st['continuation']['capsule_sha256'], '--dry-run'])
rc, plan = register()
journal = p / 'sessions' / sid / 'events.jsonl'
kept = journal.read_bytes(); rows = kept.splitlines(keepends=True)
at = max(i for i, row in enumerate(rows) if b'"settlement_provided"' in row and b'"m-g4"' in row)
old = rows[at].replace(b'"stage":"consent"', b'"stage":"preview"').replace(b'"rule":"cord-settle/v1"', b'"rule":"cord-settle-preview/v1"')
journal.write_bytes(b''.join(rows[:at] + [old] + rows[at + 1:]))
rc2, x2 = register()
journal.write_bytes(kept)
rc3, x3 = register()
check('registration_qualifies_a_settlement_by_the_consent_behind_it', rc == 0 and plan.get('plan_sha256') and old != rows[at]
      and refused(x2, 'task_registration_observation_missing') and rc3 == 0 and x3.get('plan_sha256'), [plan, x2, x3])
target = again[1]['id']
rc, x = save(delta(propose(member(target, item='the note went out'))))
block, ident3 = consent_block('m-g5')
before = selected()
rc2, x2 = save(delta({'op': 'settle', 'group': ident3, 'quote': command}))
check('a_command_for_one_group_settles_no_other', rc == 0 and ident3 not in (None, ident2) and refused(x2, 'structure_settle_digest_mismatch:0')
      and selected() == before and rel(target).get('applicable') is True, [x, x2])
rc, x = save(delta({'op': 'settle', 'group': ident2, 'quote': command}))
check('words_that_settled_a_group_are_not_used_again', rc != 0 and selected() == before and rel(target).get('applicable') is True, x)
rc, x = save(delta(RETRACT))
check('a_group_shown_for_consent_can_still_be_withdrawn_whole', rc == 0 and not marks() and rel(target).get('applicable') is True, x)
rc, x = save(delta(propose(member(target, item='the note went out'))))
check('fixture_a_group_is_pending_for_the_last_part', rc == 0 and set(marks()) == {target}, x)
# A display an earlier version recorded was a preview: it is not consent.
# Neither an approval right after it nor the command its digest would make
# settles anything, and the same message shown again is recorded anew.
block, ident4 = consent_block('m-g6')
journal = p / 'sessions' / sid / 'events.jsonl'
rows = journal.read_bytes().splitlines(keepends=True)
at = max(i for i, row in enumerate(rows) if b'"settlement_provided"' in row and b'"m-g6"' in row)
old = rows[at].replace(b'"stage":"consent"', b'"stage":"preview"').replace(b'"rule":"cord-settle/v1"', b'"rule":"cord-settle-preview/v1"')
journal.write_bytes(b''.join(rows[:at] + [old] + rows[at + 1:]))
kind = [(e.get('stage'), e.get('rule')) for e in events(sid, 'settlement_provided') if e.get('message_id') == 'm-g6']
check('fixture_the_display_is_an_earlier_versions_preview', ident4 and old != rows[at] and kind == [('preview', 'cord-settle-preview/v1')], kind)
prompt(sid, 'approve')
before = selected()
rc, x = save(delta({'op': 'settle', 'group': ident4, 'quote': 'approve'}))
check('an_approval_after_an_earlier_versions_preview_settles_nothing', refused(x, 'structure_settle_not_provided:0') and unchanged(target, before), x)
command4 = f'confirm settlement {TASK} {ident4}'
prompt(sid, command4)
rc, x = save(delta({'op': 'settle', 'group': ident4, 'quote': command4}))
check('the_command_for_an_earlier_versions_preview_settles_nothing', refused(x, 'structure_settle_not_provided:0') and unchanged(target, before), x)
block, again4 = consent_block('m-g6')
kind = [(e.get('stage'), e.get('rule')) for e in events(sid, 'settlement_provided') if e.get('message_id') == 'm-g6']
check('a_preview_is_not_reused_when_its_message_is_shown_again', kind == [('preview', 'cord-settle-preview/v1'), ('consent', 'cord-settle/v1')]
      and again4 == ident4 and selected() == before and set(marks()) == {target}, kind)

# --- H. A full set makes room (SR-6b-2b). Two requirements are settled:
# r1.4 first, r1.3 later. Fill the set with requirements in force.
def in_set(): return [r for r in structure().get('relations', []) if r.get('accepted') != 'revoked']
def history(rid): return run(['--json', 'memory', 'history', '--relation', rid])[1].get('trail') or {}
n = 0
while len(in_set()) < 64 and n < 80:
    batch = []
    for _ in range(min(8, 64 - len(in_set()))):
        n += 1; words = f'Standing rule number {n}.'; prompt(sid, words)
        batch.append({'kind': 'requirement', 'text': f'standing rule {n}', 'quote': words})
    rc, x = save(delta(*batch))
    if rc != 0: break
ids = {r['id'] for r in in_set()}
check('fixture_the_set_is_full_with_two_settled', len(in_set()) == 64 and {'r1.4', 'r1.3'} <= ids and rc == 0, [len(in_set()), x.get('reason')])
prompt(sid, 'One more standing rule.')
before = selected()
rc, x = save(delta({'kind': 'requirement', 'text': 'one more rule', 'quote': 'One more standing rule.'}))
now = {r['id'] for r in in_set()}; left = structure().get('last_change', {}).get('changes', [{}])[0]
check('a_full_set_lets_the_oldest_settled_requirement_leave', rc == 0 and len(in_set()) == 64 and 'r1.4' not in now and 'r1.3' in now
      and left.get('op') == 'settled_left' and left.get('id') == 'r1.4' and (ids - now) == {'r1.4'} and structure().get('format') == 'settle/v1', [x.get('reason'), left, sorted(ids - now)])
trail = history('r1.4')
check('what_left_the_snapshot_is_settled_in_the_history_not_revoked', trail.get('state') == 'settled' and trail.get('current') is False
      and (trail.get('settled') or {}).get('source', {}).get('quote') == 'approve' and (trail.get('settled') or {}).get('method') == 'approval'
      and any('settled' in c for c in trail.get('changes', [])), trail)
prompt(sid, 'And another standing rule.')
rc, x = save(delta({'kind': 'requirement', 'text': 'another rule', 'quote': 'And another standing rule.'}))
now2 = {r['id'] for r in in_set()}
check('the_format_stays_after_the_last_settled_record_left', rc == 0 and 'r1.3' not in now2 and not [r for r in in_set() if r.get('applicable') is False and (r.get('inapplicable_reason') or {}).get('code') == 'settled']
      and structure().get('format') == 'settle/v1' and history('r1.3').get('state') == 'settled', [x.get('reason'), structure().get('format')])
prompt(sid, 'A rule too many.')
before = selected()
rc, x = save(delta({'kind': 'requirement', 'text': 'too many', 'quote': 'A rule too many.'}))
check('a_full_set_with_nothing_settled_refuses', refused(x, 'structure_overflow') and selected() == before and len(in_set()) == 64, x)

# --- E (last part). Records that cannot be read, and no session at all.
log = p / 'sessions' / sid / 'events.jsonl'
kept = log.read_bytes()
log.write_bytes(kept + b'{"kind": "prompt", broken\n')
view, raw = details()
unreadable = (view or {}).get('recorded_elsewhere', {})
log.write_bytes(kept)
check('details_say_unverifiable_when_the_records_cannot_be_read', unreadable.get('state') == 'unverifiable' and (view or {}).get('provision') == {'state': 'no_session', 'window': 'closed'}, raw)
shutil.move(str(p / 'sessions'), str(b / 'sessions-away'))
view, raw = details()
nowhere = view or {}
# The read above made an empty store where the sessions were: the originals go
# back to their own path, not inside it.
shutil.rmtree(p / 'sessions', ignore_errors=True)
shutil.move(str(b / 'sessions-away'), str(p / 'sessions'))
check('details_say_no_session_when_the_task_has_none', nowhere.get('provision') == {'state': 'no_session', 'window': 'closed'} and elsewhere(nowhere) == [], raw)
check('fixture_the_sessions_are_back_where_they_were', log.read_bytes() == kept and not (p / 'sessions' / 'sessions-away').exists())

# --- Registration reads what a settlement rests on and what was shown for it.
# A group resting on an instruction qualifies while that instruction is still
# the user's located original; a settled record that states another matter
# than the one pending and shown does not qualify.
if marks(): save(delta(RETRACT))
free = next(r['id'] for r in structure()['relations'] if r['kind'] == 'requirement' and r['accepted'] == 'accepted'
            and r.get('applicable') is True and 'revoke_proposed' not in r)
said = 'The last matter is finished for good.'
prompt(sid, said)
rc, x = save(delta(propose(member(free, basis={'kind': 'instruction', 'quote': said}))))
block, ident_last = consent_block('m-reg')
prompt(sid, 'approve')
rc2, x2 = save(delta({'op': 'settle', 'group': ident_last, 'quote': 'approve'}))
rc3, plan = register()
check('registration_qualifies_a_settlement_resting_on_an_instruction', rc == 0 and rc2 == 0 and rel(free).get('applicable') is False
      and rel(free)['inapplicable_reason']['basis'].get('kind') == 'instruction' and rc3 == 0 and plan.get('plan_sha256'), [x, x2, plan])
kept = log.read_bytes(); rows = kept.splitlines(keepends=True)
at = [i for i, row in enumerate(rows) if json.loads(row).get('text') == said]
ev = json.loads(rows[at[0]]); ev['kind'] = 'notification'
log.write_bytes(b''.join(rows[:at[0]] + [(json.dumps(ev) + '\n').encode()] + rows[at[0] + 1:]))
rc, x = register()
log.write_bytes(kept)
rc2, x2 = register()
check('registration_refuses_a_settlement_whose_instruction_is_no_longer_the_users_original', len(at) == 1 and refused(x, 'task_registration_source_missing')
      and not x.get('plan_sha256') and rc2 == 0 and x2.get('plan_sha256'), [x, x2])
def another_matter(c):
    next(r for r in c['structure']['relations'] if r['id'] == free)['inapplicable_reason']['item'] = 'A different matter, never displayed'
moved, real = reshape(another_matter)
forged = selected()
rc, x = register()
for f in store.rglob('*.json'):
    try: v = json.loads(f.read_text())
    except (ValueError, OSError): continue
    if isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == forged:
        v.update(capsule_sha256=real, capsule_path=str(store / real[7:] / 'capsule.json')); f.write_text(json.dumps(v) + '\n'); f.chmod(0o600)
rc2, x2 = register()
check('registration_refuses_a_settled_matter_that_was_not_the_one_pending_and_shown', moved > 0 and forged != real
      and refused(x, 'task_registration_settlement_invalid') and not x.get('plan_sha256') and selected() == real and rc2 == 0 and x2.get('plan_sha256'), [x, x2])

# Display first, then change a member's dependency. Restore its displayed
# identity earlier in the same save as the consent. Registration sees the
# same relation as settlement, even though the parent still has the edge.
words = 'Deliver the registration example once.'
prompt(sid, words)
created, receipt = save(delta({'kind': 'requirement', 'text': words, 'quote': words}))
target = next(r['id'] for r in structure()['relations'] if r['text'] == words)
proposed, _ = save(delta(propose(target)))
block, identity = consent_block('registration-after-revision')
added, _ = save(delta({'op': 'depends_on_revise', 'target': target, 'add': ['docs/a.md']}))
edge = rel(target)['depends_on'][0]['id']
prompt(sid, 'approve')
completed, result = save(delta({'op': 'depends_on_revise', 'target': target, 'remove': [edge]},
                               {'op': 'settle', 'group': identity, 'quote': 'approve'}))
registered, plan = register()
check('registration_accepts_the_member_as_it_was_settled_in_the_batch',
      created == proposed == added == completed == registered == 0 and block and identity
      and rel(target)['inapplicable_reason']['group'] == identity and not rel(target)['depends_on']
      and plan.get('plan_sha256'), [receipt, result, plan])

print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
