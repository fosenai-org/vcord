#!/bin/sh
# Registration keeps an ended relation whose setting words were recorded
# without a place, while the task holds several identical records of them, as
# ended history without the user's authority. Nobody is asked: the preview
# lists the relation and says why in one sentence, and the plan binds exactly
# what is kept. The retired decision line, command and records do nothing and
# open no approval. The old shapes are production-verified capsules edited as
# in registration-ended-history.sh; every source is a really recorded prompt.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/registration-history-decision.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=registration-history-decision\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
python3 -B - "$BOX" <<'PY'
import hashlib, json, os, shutil, subprocess, sys
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; cli = str(p / 'bin/cord-plg'); checks = []
store = p / 'workspace-checkpoints'
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
PASTE = '\n<pasted_content id="p1">\nnotes\n</pasted_content>'
AMBIGUOUS = 'task_registration_source_ambiguous'
UNAVAILABLE = 'task_registration_unplaced_history_unavailable'
MISMATCH = 'task_registration_plan_mismatch'
KEPT = 'ended_history_without_user_authority'

def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:600]), flush=True)

class World:
    """One workspace with its own default task; `sid` is its first session."""
    count = 0
    def __init__(self):
        World.count += 1
        self.w = b / f'work-{World.count}'; self.sid = f'session-{World.count}'; self.uses = 0
        self.w.mkdir()
        for args in (['init', '-q'], ['config', 'user.email', 't@example.invalid'], ['config', 'user.name', 't']):
            subprocess.run(['git', '-C', str(self.w), *args], check=True, env=env)
        (self.w / 'file').write_text('x\n')
        subprocess.run(['git', '-C', str(self.w), 'add', '-A'], check=True, env=env)
        subprocess.run(['git', '-C', str(self.w), 'commit', '-qm', 'fixture'], check=True, env=env)
        self.start(self.sid)
    def run(self, args, data=None):
        r = subprocess.run([cli, *args], cwd=self.w, env=env, input=json.dumps(data) if data is not None else '',
                           text=True, capture_output=True, timeout=120)
        try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
        except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
    def hook(self, sub, sid, **payload):
        return self.run(['hook', sub], dict(session_id=sid, cwd=str(self.w), **payload))
    def start(self, sid):
        return self.run(['start', '--hook'], dict(session_id=sid, cwd=str(self.w), hook_event_name='SessionStart', source='startup'))
    def prompt(self, text, sid=None):
        self.hook('user-prompt', sid or self.sid, hook_event_name='UserPromptSubmit', prompt=text)
    def save(self, data):
        rc, reply = self.run(['--json', 'memory', 'save', '--merge'], data)
        assert rc == 0 and reply.get('result') == 'pass', reply
        return reply['capsule_sha256']
    def begin(self):
        """The first save: an objective and a structure with nothing the user said."""
        return self.save({'objective': 'registration fixture', 'structure_delta': {'read_revision': 0, 'changes': [
            {'kind': 'suggestion', 'text': 'fixture note'}]}})
    def selected(self):
        return self.run(['--json', 'start'])[1].get('continuation', {}).get('capsule_sha256')
    def revision(self):
        return capsule(self.selected()).get('structure', {}).get('revision', 0)
    def change(self, *changes):
        return self.save({'structure_delta': {'read_revision': self.revision(), 'changes': list(changes)}})
    def events(self, sid=None):
        path = p / 'sessions' / (sid or self.sid) / 'events.jsonl'
        return [json.loads(line) for line in path.read_text().splitlines()]
    def append(self, record, sid=None):
        """A record an earlier version wrote, appended as that version did."""
        with (p / 'sessions' / (sid or self.sid) / 'events.jsonl').open('a') as handle:
            handle.write(json.dumps(dict({'ts': '2026-11-22T00:00:00Z'}, **record), ensure_ascii=False) + '\n')
    def said(self, text, sid=None):
        """Digest of the recorded prompt `text`."""
        return next(e['sha256'] for e in self.events(sid) if e.get('text') == text and e.get('sha256'))
    def receipt(self, sha, sid=None, response=None):
        """The host reports an accepted memory_save that published `sha`."""
        self.uses += 1
        self.hook('post-tool', sid or self.sid, hook_event_name='PostToolUse', tool_use_id=f'save-{self.uses}',
                  tool_name='mcp__cord-memory__memory_save', tool_input={'stage_note': 'x'},
                  tool_response=response or {'result': 'pass', 'capsule_sha256': sha})
    def reshape(self, edit):
        """Replace the selected capsule by one edited into an older shape."""
        current = self.selected(); shape = capsule(current); edit(shape)
        raw = (json.dumps(shape, ensure_ascii=False, sort_keys=True, separators=(',', ':')) + '\n').encode()
        sha = 'sha256:' + hashlib.sha256(raw).hexdigest()
        leaf = store / sha[7:] / 'capsule.json'
        leaf.parent.mkdir(mode=0o700, exist_ok=True); leaf.write_bytes(raw); leaf.chmod(0o600)
        for f in store.rglob('*.json'):
            try: v = json.loads(f.read_text())
            except (ValueError, OSError): continue
            if isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == current:
                v.update(capsule_sha256=sha, capsule_path=str(leaf)); f.write_text(json.dumps(v) + '\n'); f.chmod(0o600)
        assert self.selected() == sha, (self.selected(), sha)
        return sha
    def preview(self, lang='en'):
        st = self.run(['--json', 'start'])[1]
        rc, reply = self.run(['--lang', lang, '--json', 'memory', 'register-task', '--workspace', str(self.w), '--work-id', st['task']['work_id'],
                              '--expected-capsule', st['continuation']['capsule_sha256'], '--dry-run'])
        return dict(reply, exit=rc)
    def apply(self, plan, head=None):
        rc, reply = self.run(registration(self, head or self.selected()) + ['--apply-plan', plan])
        return dict(reply, exit=rc)

def capsule(sha):
    return json.loads((store / sha[7:] / 'capsule.json').read_text())
def relation(shape, rid):
    return next(r for r in shape['structure']['relations'] if r['id'] == rid)
def registration(world, capsule_sha, wid=None):
    return ['--json', 'memory', 'register-task', '--workspace', str(world.w), '--work-id', wid or task_of(world),
            '--expected-capsule', capsule_sha]
def task_of(world):
    return world.run(['--json', 'start'])[1]['task']['work_id']
def refused(reply, reason, relation=None, role='set'):
    at = reply.get('diagnosis') or {}
    return (reply.get('exit', 1) != 0 and reply.get('result') == 'failed' and reply.get('reason') == reason
            and (relation is None or (at.get('relation'), at.get('role')) == (relation, role)))
def kept(reply, *members):
    """Ready, keeping exactly these relations, with the one sentence that says why."""
    shown = reply.get('unplaced_history') or {}
    bound = (reply.get('registration') or {}).get('unplaced_history') or {}
    return bool(reply.get('exit', 1) == 0 and reply.get('result') == 'ready' and set(shown) == {'members', 'why'}
            and shown['members'] == list(members) and bound.get('members') == list(members)
            and str(bound.get('identity', '')).startswith('sha256:') and set(bound) == {'identity', 'members'}
            and isinstance(shown['why'], str) and shown['why'].strip()
            and all(m in reply.get(KEPT, []) for m in members) and 'history_decision' not in json.dumps(reply))
def keeps_nothing(reply):
    return (reply.get('exit', 1) == 0 and reply.get('result') == 'ready' and 'unplaced_history' not in reply
            and 'unplaced_history' not in (reply.get('registration') or {}))

def ended(times=7, words='批准', count=1, revoke='revoke', in_force=False, revoked_as='user', revoke_quote=None,
          revoke_place=True, revoke_said=1, also=None):
    """`count` relations set by `words`, said `times` times, recorded without a place; then revoked
    by a later instruction of the user's as an older save would have recorded it. `revoke_place`
    is the place the revoke records (True: where it was said; False: none; a dict: those fields).
    `also` is another change made from the revoking words in the same save."""
    world = World(); world.words = words
    world.prompt(words)
    world.begin()
    added = world.change(*[{'kind': 'requirement', 'text': f'Agreed plan {n}', 'quote': words, 'depends_on': []}
                           for n in range(count)])
    world.rids = [r['id'] for r in capsule(added)['structure']['relations'][-count:]]
    def unplace(shape):
        for rid in world.rids:
            source = relation(shape, rid)['source']; source.pop('session', None); source.pop('line', None)
    world.first = world.reshape(unplace)
    for _ in range(times - 1):
        world.prompt(words)
    if in_force:
        world.save({'next': 'still in force'})
        return world
    later = 'Add one more day.'
    for _ in range(revoke_said):
        world.prompt(later)
    if also:
        world.change(dict(also, quote=later))
        world.also = capsule(world.selected())['structure']['relations'][-1]['id']
    else:
        world.save({'next': 'revoked'})
    line = next(n for n, e in enumerate(world.events(), 1) if e.get('text') == later)
    def end(shape):
        for rid in world.rids:
            row = relation(shape, rid); row['accepted'] = 'revoked'
            source = {'kind': revoked_as, 'quote': revoke_quote or later, 'prompt_sha256': world.said(later)}
            if revoke_place is True:
                source.update(session=world.sid, line=line)
            elif revoke_place:
                source.update(revoke_place)
            row['revoked'] = {'revision': shape['structure']['revision'], 'op': revoke, 'source': source}
    world.reshape(end)
    return world
def display(world, text, sid=None, message='m-1', final=True, index=0):
    out = world.hook('message-display', sid or world.sid, hook_event_name='MessageDisplay', index=index, final=final,
                     delta=text, message_id=message, turn_id='t-1')[1]
    return (out.get('hookSpecificOutput') or {}).get('displayContent') or '' if isinstance(out, dict) else ''
def records(world, kind, sid=None):
    return [e for e in world.events(sid) if e.get('kind') == kind]
def retired(identity):
    return f'Cord registration: {identity}\n'
def proposal_world():
    """A plain task with one requirement the agent proposed: `rid`."""
    world = World(); world.begin()
    world.prompt('Please look at the tests.')
    sha = world.change({'kind': 'requirement', 'text': 'Keep the public API stable'})
    world.receipt(sha)
    world.rid = capsule(sha)['structure']['relations'][-1]['id']
    return world
def approved(world, words='同意'):
    """The user says `words`; the agent registers them as the approval of `rid`."""
    world.prompt(words)
    rc, reply = world.run(['--json', 'memory', 'save', '--merge'], {'structure_delta': {
        'read_revision': world.revision(), 'changes': [{'op': 'approve', 'target': world.rid, 'quote': words}]}})
    if rc == 0 and reply.get('result') == 'pass':
        world.receipt(reply['capsule_sha256'])
    return rc == 0 and relation(capsule(world.selected()), world.rid).get('accepted') == 'accepted', reply
SOME = 'sha256:' + 'a' * 64

# --- 1. Seven records of the same words, an ordinary revoke, nobody asked: kept, nothing rewritten.
world = ended()
rid = world.rids[0]; head = world.selected(); raw = (store / head[7:] / 'capsule.json').read_bytes()
ready = world.preview()
check('an_ended_relation_with_unplaced_words_is_kept_without_the_users_command', kept(ready, rid), ready)
check('previewing_moves_nothing', world.selected() == head and (store / head[7:] / 'capsule.json').read_bytes() == raw)
why = (ready.get('unplaced_history') or {}).get('why', '')
check('the_receipt_says_why_in_one_sentence', "without the user's authority" in why and 'cannot be told apart' in why
      and why.rstrip('.').count('.') == 0, why)
text = json.dumps(ready, ensure_ascii=False)
check('the_receipt_carries_none_of_the_words_or_places', '批准' not in text and 'Agreed plan' not in text and world.sid not in text
      and '"line"' not in json.dumps(ready.get('unplaced_history')) and '"line"' not in json.dumps(ready['registration'].get('unplaced_history')), ready)
check('the_preview_can_be_repeated', world.preview().get('plan_sha256') == ready.get('plan_sha256') and world.selected() == head)
wid = task_of(world)
before = {sha: (store / sha[7:] / 'capsule.json').read_bytes() for sha in (head, world.first)}
done = world.apply(ready['plan_sha256'], head)
after = world.run(['--json', '--work-id', wid, 'start'])[1].get('continuation', {}).get('capsule_sha256')
check('the_kept_history_is_published_whole', done['exit'] == 0 and done.get('result') == 'pass' and after is not None
      and all((store / sha[7:] / 'capsule.json').read_bytes() == data for sha, data in before.items())
      and capsule(after)['structure']['relations'] == capsule(head)['structure']['relations'], [done, after])
proof = store / 'registration-proofs/v1' / ready['plan_sha256'][7:] / 'proof.json'
claim = json.loads(proof.read_text()) if proof.exists() else {}
check('the_proof_binds_what_was_kept', claim.get('unplaced_history') == ready['registration']['unplaced_history']
      and 'history_decision' not in claim and '批准' not in json.dumps(claim, ensure_ascii=False), claim)
rc, again = world.run([*registration(world, head, wid), '--apply-plan', ready['plan_sha256']])
later = world.run(['--json', '--work-id', wid, 'start'])[1].get('continuation', {}).get('capsule_sha256')
check('publishing_again_makes_no_second_head', rc == 0 and again.get('result') == 'pass' and later == after, [rc, again, later, after])

world = ended(); world.prompt('请继续。')
zh = world.preview(lang='zh')
check('the_receipt_says_why_in_the_users_language', kept(zh, world.rids[0]) and '没有用户授权' in zh['unplaced_history']['why'], zh)
plain = World(); plain.begin()
nothing = plain.preview()
check('a_registration_that_keeps_nothing_keeps_the_previous_encoding', keeps_nothing(nothing)
      and 'history_decision' not in json.dumps(nothing) and nothing.get(KEPT) == [], nothing)

# --- 2. What was retired does nothing: the command in either language, a plain approval, old records.
world = ended(); plan = world.preview(); identity = plan['registration']['unplaced_history']['identity']
world.prompt(f'保留登记历史 {task_of(world)} {identity}')
world.prompt(f'keep registration history {task_of(world)} {identity}')
check('the_retired_command_in_either_language_changes_nothing', kept(world.preview(), world.rids[0])
      and world.preview().get('plan_sha256') == plan['plan_sha256'], world.preview())
world.prompt('同意')
check('a_plain_approval_changes_nothing', world.preview().get('plan_sha256') == plan['plan_sha256'], world.preview())
world.prompt(f'keep registration history {task_of(world)} {identity}' + PASTE)
check('a_command_carrying_material_changes_nothing', world.preview().get('plan_sha256') == plan['plan_sha256'], world.preview())
other = world.sid + '-other'; world.start(other)
world.prompt(f'保留登记历史 {task_of(world)} {identity}', other)
check('a_command_in_another_session_changes_nothing', world.preview().get('plan_sha256') == plan['plan_sha256'], world.preview())
world.append({'kind': 'tool', 'name': 'Bash', 'task_id': task_of(world),
              'registration_decision': {'identity': identity, 'members': [{'relation': world.rids[0], 'first_save': world.first,
                                        'revoked_by': world.selected(), 'records': 7}]}})
world.append({'kind': 'registration_decision_provided', 'channel': 'display', 'level': 'provided', 'stage': 'consent',
              'identity': identity, 'message_id': 'm-old', 'turn_id': 't-old', 'index': 0, 'final': True,
              'rule': 'registration-history-decision/v1', 'layout': 1, 'task_id': task_of(world)})
world.append({'kind': 'registration_display_plain', 'message_id': 'm-old', 'turn_id': 't-old', 'index': 1, 'final': True})
world.prompt(f'keep registration history {task_of(world)} {identity}')
check('old_consent_records_and_the_command_after_them_change_nothing', world.preview().get('plan_sha256') == plan['plan_sha256']
      and 'history_decision' not in json.dumps(world.preview()), world.preview())
pw = proposal_world()
pw.append({'kind': 'registration_decision_provided', 'channel': 'display', 'level': 'provided', 'stage': 'consent',
           'identity': SOME, 'message_id': 'm-old', 'turn_id': 't-1', 'index': 0, 'final': True,
           'rule': 'registration-history-decision/v1', 'layout': 1, 'task_id': task_of(pw)})
ok, reply = approved(pw)
check('an_old_consent_record_opens_no_approval', not ok and 'structure_approve_not_provided' in json.dumps(reply), reply)

# --- 3. Not ended by a recorded revoke of the user's, or not only the user's words: nothing is kept.
for label, options in (('a_relation_in_force_is_not_kept', dict(in_force=True)),
                       ('an_end_that_is_not_a_revoke_is_not_kept', dict(revoke='retract'))):
    world = ended(**options)
    check(label, refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended(in_force=True)
def drop(shape):
    shape['structure']['relations'] = [r for r in shape['structure']['relations'] if r['id'] not in world.rids]
world.save({'next': 'gone'}); world.reshape(drop)
check('a_relation_that_only_left_the_head_is_not_kept', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended()
def confirm(shape):
    row = relation(shape, world.rids[0]); row['confirmed'] = {'revision': shape['structure']['revision'], 'source': dict(row['source'])}
world.reshape(confirm)
check('a_confirmed_relation_is_not_kept', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended(words='批准' + PASTE)
check('words_of_unknown_origin_are_not_kept', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended(revoked_as='material')
check('a_revoke_from_material_is_not_the_users', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended(revoke_quote='Add two more days.')
check('a_revoke_whose_quote_its_words_do_not_hold_keeps_nothing', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended()
def other_fault(shape):
    shape['structure']['relations'].append({'id': 'r98.1', 'kind': 'requirement', 'text': 'x', 'accepted': 'accepted',
        'source': {'kind': 'user', 'quote': 'x', 'prompt_sha256': 'sha256:' + hashlib.sha256(b'never said').hexdigest()}})
world.reshape(other_fault)
fault = world.preview()
check('another_refusal_comes_first_and_lists_nothing_kept', refused(fault, 'task_registration_source_missing', 'r98.1')
      and 'unplaced_history' not in fault and world.rids[0] not in json.dumps(fault), fault)
world = ended()
def in_force_too(shape):
    row = dict(relation(capsule(world.first), world.rids[0]), id='r98.2', accepted='accepted'); row.pop('revoked', None)
    shape['structure']['relations'].append(row)
world.reshape(in_force_too)
check('the_same_words_in_force_elsewhere_stay_ambiguous', refused(world.preview(), AMBIGUOUS, 'r98.2'), world.preview())
world = ended()
def other_role(shape):
    row = relation(shape, world.rids[0]); source = {k: v for k, v in row['source'].items()}
    row['depends_on'] = [{'id': 'e1', 'path': 'file', 'reviewed': {'revision': shape['structure']['revision'], 'source': source}}]
world.reshape(other_role)
check('another_role_resting_on_the_words_is_not_kept', refused(world.preview(), AMBIGUOUS, world.rids[0], 'dependency_reviewed'), world.preview())
world = ended()
world.append(dict(next(e for e in world.events() if e.get('text') == world.words), kind='host_notification'))
check('a_record_of_the_words_that_is_not_the_users_keeps_nothing', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())

# --- 4. A cancellation, its words and what else they said.
world = ended()
check('a_cancellation_with_nothing_after_it_is_kept', kept(world.preview(), world.rids[0])
      and [r['id'] for r in capsule(world.selected())['structure']['relations'] if r.get('kind') == 'requirement'] == world.rids, world.preview())
world = ended(also={'kind': 'requirement', 'text': 'Plan one more day', 'depends_on': []})
ready = world.preview()
check('a_message_that_ends_one_item_and_sets_an_unrelated_one_judges_each_alone', kept(ready, world.rids[0])
      and world.also not in ready.get(KEPT, []) and relation(capsule(world.selected()), world.also)['accepted'] == 'accepted', ready)
world = ended(revoke_place=False)
check('a_revoke_without_a_place_found_once_is_kept', kept(world.preview(), world.rids[0]), world.preview())
world = ended(revoke_place=False, revoke_said=2)
check('a_revoke_without_a_place_said_twice_keeps_nothing', refused(world.preview(), AMBIGUOUS, world.rids[0]), world.preview())
world = ended(revoke_place={'session': 'session-1'})
check('a_revoke_with_half_a_place_keeps_nothing', refused(world.preview(), AMBIGUOUS, world.rids[0]) and 'unplaced_history' not in world.preview(), world.preview())
world = ended(revoke_place={'session': 'elsewhere', 'line': 1})
check('a_revoke_with_a_wrong_place_keeps_nothing', refused(world.preview(), AMBIGUOUS, world.rids[0]) and 'unplaced_history' not in world.preview(), world.preview())

# --- 5. What is kept is of this head, these members and these records; the plan is of what is kept.
world = ended(); late = world.sid + '-late'; world.start(late)
seen = world.selected(); plan = world.preview()
world.prompt('Unrelated words.', late)
check('unrelated_words_do_not_change_the_plan', kept(plan, world.rids[0]) and world.preview().get('plan_sha256') == plan['plan_sha256'], world.preview())
world.prompt(world.words, late)
held = world.apply(plan['plan_sha256'], seen); again = world.preview()
check('another_record_of_the_words_at_the_same_head_voids_the_plan', held['exit'] != 0 and held.get('reason') == MISMATCH
      and world.selected() == seen and kept(again, world.rids[0]) and again['plan_sha256'] != plan['plan_sha256'], [held, again])
world = ended(times=1); other = world.sid + '-other'; world.start(other); world.prompt(world.words, other)
seen = world.selected(); plan = world.preview()
shutil.rmtree(p / 'sessions' / other)
held = world.apply(plan['plan_sha256'], seen); again = world.preview()
check('a_record_lost_at_the_same_head_voids_the_plan', kept(plan, world.rids[0]) and held['exit'] != 0 and held.get('reason') == MISMATCH
      and world.selected() == seen and keeps_nothing(again) and world.rids[0] not in again.get(KEPT, []), [plan, held, again])
world = ended(times=2); seen = world.selected(); plan = world.preview()
world.append(dict(next(e for e in world.events() if e.get('text') == world.words), kind='host_notification'))
held = world.apply(plan['plan_sha256'], seen)
check('a_record_that_is_not_the_users_at_the_same_head_voids_the_plan', kept(plan, world.rids[0]) and held['exit'] != 0
      and held.get('result') == 'failed' and world.selected() == seen, [plan, held])
world = ended(); plan = world.preview()
world.save({'next': 'moved on'})
moved = world.preview()
check('another_head_is_another_plan', kept(plan, world.rids[0]) and kept(moved, world.rids[0])
      and moved['registration']['unplaced_history']['identity'] != plan['registration']['unplaced_history']['identity'], moved)

# --- 6. One registration keeps at most eight such relations, all of them or none.
world = ended(times=3, count=8)
check('eight_members_are_kept_together', kept(world.preview(), *sorted(world.rids)), world.preview())
world = ended(times=3, count=9)
nine = world.preview()
check('nine_members_are_refused_whole', refused(nine, UNAVAILABLE) and 'next' in nine and 'unplaced_history' not in nine
      and not any(r in json.dumps(nine) for r in world.rids), nine)

# --- 7. The retired `Cord registration:` line: a notice, never a provision, and beside another marker the
# whole message is ambiguous, in whichever order or part it comes.
world = ended(); plan = world.preview(); identity = plan['registration']['unplaced_history']['identity']
text = display(world, f'Here is what registration needs.\n\n{retired(identity)}', message='m-alone')
check('a_retired_marker_is_replaced_by_a_notice_and_provides_nothing',
      'no longer needs your decision' in text and identity not in text and not records(world, 'registration_decision_provided')
      and [e.get('reason') for e in records(world, 'registration_decision_withheld')] == ['retired']
      and world.preview().get('plan_sha256') == plan['plan_sha256'], text)
world.prompt('请继续。')
text = display(world, retired(identity), message='m-zh')
check('the_notice_is_in_the_users_language', '登记不再需要你的决定，这一行没有作用。' in text, text)
half = len('Cord registr')
parts = [display(world, retired(identity)[:half], message='m-split', final=False, index=0),
         display(world, retired(identity)[half:], message='m-split', final=True, index=1)]
check('a_retired_marker_split_between_parts_is_not_a_marker', parts == ['', ''] and len(records(world, 'registration_decision_withheld')) == 2, parts)

pw = proposal_world(); display(pw, f'Cord proposal: {pw.rid}\n', message='m-ok')
check('a_proposal_shown_alone_opens_its_approval', approved(pw)[0])
CASES = {
    'a_retired_marker_before_a_proposal_in_one_message_opens_no_approval': [(retired(SOME) + 'Cord proposal: {rid}\n', 0, True)],
    'a_retired_marker_after_a_proposal_in_one_message_opens_no_approval': [('Cord proposal: {rid}\n' + retired(SOME), 0, True)],
    'a_retired_marker_in_an_earlier_part_voids_a_later_proposal': [(retired(SOME), 0, False), ('Cord proposal: {rid}\n', 1, True)],
    'a_retired_marker_in_a_later_part_voids_an_earlier_proposal': [('Cord proposal: {rid}\n', 0, False), (retired(SOME), 1, True)],
    'a_second_proposal_in_a_later_part_makes_the_message_ambiguous': [('Cord proposal: {rid}\n', 0, False), ('Cord proposal: r1.9\n', 1, True)],
}
for name, shown in CASES.items():
    pw = proposal_world()
    outs = [display(pw, text.format(rid=pw.rid), message='m-mixed', index=index, final=final) for text, index, final in shown]
    ok, reply = approved(pw)
    check(name, not ok and 'structure_approve_' in json.dumps(reply)
          and any(e.get('message_id') == 'm-mixed' for e in records(pw, 'proposal_ambiguous')), [outs, reply])
UNNAMED = {
    'a_retired_marker_and_a_later_proposal_in_unnamed_parts_open_no_approval': [(retired(SOME), 0, False), ('Cord proposal: {rid}\n', 1, True)],
    'a_proposal_and_a_later_retired_marker_in_unnamed_parts_open_no_approval': [('Cord proposal: {rid}\n', 0, False), (retired(SOME), 1, True)],
}
for name, shown in UNNAMED.items():
    pw = proposal_world()
    outs = [display(pw, text.format(rid=pw.rid), message=None, index=index, final=final) for text, index, final in shown]
    ok, reply = approved(pw)
    check(name, not ok and 'structure_approve_' in json.dumps(reply) and records(pw, 'proposal_ambiguous'), [outs, reply])
pw = proposal_world()
outs = [display(pw, retired(SOME), message='m-one'), display(pw, f'Cord proposal: {pw.rid}\n', message='m-two')]
check('a_retired_marker_in_another_named_message_leaves_a_proposal_open', approved(pw)[0] and not records(pw, 'proposal_ambiguous'), outs)
pw = proposal_world()
outs = [display(pw, 'Introduction.\n', message='m-plain', index=0, final=False),
        display(pw, f'Cord proposal: {pw.rid}\n', message='m-plain', index=1, final=False),
        display(pw, 'That is all.\n', message='m-plain', index=2, final=True)]
check('plain_text_before_and_after_a_proposal_keeps_it', approved(pw)[0], outs)
pw = proposal_world()
outs = [display(pw, 'Cord prop', message='m-cut', final=False, index=0), display(pw, f'osal: {pw.rid}\n', message='m-cut', final=True, index=1)]
ok, reply = approved(pw)
check('a_proposal_marker_split_between_parts_provides_nothing', not ok and not records(pw, 'proposal_provided'), [outs, reply])
def settle_world():
    """A task whose one requirement the user set is proposed as settled: `group` is its marker label."""
    world = World(); world.prompt('Install it once.')
    sha = world.save({'objective': 'settlement fixture', 'structure_delta': {'read_revision': 0, 'changes': [
        {'kind': 'requirement', 'text': 'install once', 'quote': 'Install it once.'}]}})
    world.rid = capsule(sha)['structure']['relations'][0]['id']
    sha = world.change({'op': 'settle_propose', 'reason': 'done', 'members': [{'target': world.rid, 'item': 'install completed'}]})
    instance = relation(capsule(sha), world.rid)['settle_proposed']['instance']
    world.group = f"s{instance['revision']}.{instance['index']}"
    return world
def settled(world, message):
    """The user approves right after; the agent settles the group shown in `message`."""
    shown = [e.get('identity') for e in records(world, 'settlement_provided') if e.get('message_id') == message]
    world.prompt('approve')
    rc, reply = world.run(['--json', 'memory', 'save', '--merge'], {'structure_delta': {'read_revision': world.revision(),
        'changes': [{'op': 'settle', 'group': shown[-1] if shown else SOME, 'quote': 'approve'}]}})
    return relation(capsule(world.selected()), world.rid).get('applicable') is False, reply
sw = settle_world(); marker = f'Cord settlement: {sw.group}\n'
both = display(sw, retired(SOME) + marker, message='m-settle')
ok, reply = settled(sw, 'm-settle')
check('a_retired_marker_beside_a_pending_settlement_provides_nothing', 'ambiguous' in both and not ok
      and not records(sw, 'settlement_provided') and records(sw, 'settlement_ambiguous'), [both, reply])
ORDERS = {
    'a_settlement_shown_alone_after_a_mixed_message_can_be_settled': (['A', 'B'], True),
    'a_mixed_message_shown_again_closes_the_window_a_later_settlement_opened': (['A', 'B', 'A'], False),
    'a_settlement_shown_again_can_be_settled': (['B', 'B'], True),
}
for name, (order, expect) in ORDERS.items():
    sw = settle_world(); marker = f'Cord settlement: {sw.group}\n'
    for message in order:
        display(sw, retired(SOME) + marker if message == 'A' else marker, message=message)
    ambiguous = len(records(sw, 'settlement_ambiguous'))
    ok, reply = settled(sw, 'B')
    check(name, ok == expect and ambiguous == order.count('A'), [order, ambiguous, reply])
sw = settle_world(); marker = f'Cord settlement: {sw.group}\n'
for message in ['A', 'B', 'A', 'A']:
    display(sw, retired(SOME) + marker if message == 'A' else marker, message=message)
ok, reply = settled(sw, 'B')
check('a_mixed_message_shown_twice_in_a_row_records_its_ambiguity_once', not ok and len(records(sw, 'settlement_ambiguous')) == 2, reply)

# Shared windows: a report shown again counts once, a failed report is recorded, a display without its task closes.
world = ended(times=3); identity = world.preview()['registration']['unplaced_history']['identity']
old = display(world, 'Cord report:\n', message='report-old')
display(world, retired(identity), message='m-between')
replay = display(world, 'Cord report:\n', message='report-old')
check('a_report_shown_again_after_a_retired_marker_counts_once', old and replay == old and len(records(world, 'report_delivered')) == 1, [old, replay])
display(world, retired(identity), message='m-before-failure')
bad = p / 'sessions' / 'synthetic-unreadable-session'
bad.symlink_to(p / 'home', target_is_directory=True)
try: failed = display(world, 'Cord report:\n', message='failed')
finally: bad.unlink()
check('a_report_that_failed_after_a_retired_marker_is_recorded', failed and any(e.get('notice_id') == 'report_generation_failed' for e in world.events())
      and len(records(world, 'report_delivered')) == 1, failed)
pw = proposal_world(); display(pw, f'Cord proposal: {pw.rid}\n', message='m-shown')
head = pw.selected(); held = []
for path in store.rglob('*.json'):
    try: v = json.loads(path.read_text())
    except (ValueError, OSError): continue
    if isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == head: held.append(path)
for path in held: path.rename(path.with_suffix('.held'))
try: lost = display(pw, retired(SOME), message='stale')
finally:
    for path in held: path.with_suffix('.held').rename(path)
ok, reply = approved(pw)
check('a_display_that_lost_its_task_closes_the_window', held and lost and not ok
      and any(e.get('kind') == 'display_unbound' and e.get('message_id') == 'stale' for e in pw.events()), [lost, reply])


print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if checks and all(checks) else 1)
PY
