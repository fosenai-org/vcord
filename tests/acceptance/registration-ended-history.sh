#!/bin/sh
# Registration keeps two kinds of older history without granting them
# anything: a relation set by words that now read as of unknown origin and
# later lifted by the user, and a repeated source whose original
# position was recorded. Histories no save writes today
# are production-verified capsules edited into the old shape, as in
# structure-source-fallback.sh; every source is a really recorded prompt.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/registration-ended-history.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=registration-ended-history\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
python3 -B - "$BOX" <<'PY'
import hashlib, json, os, subprocess, sys
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; cli = str(p / 'bin/cord-plg'); checks = []
store = p / 'workspace-checkpoints'
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
PASTE = '\n<pasted_content id="p1">\nnotes\n</pasted_content>'
UNVERIFIABLE = 'task_registration_source_unverifiable'
AMBIGUOUS = 'task_registration_source_ambiguous'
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
    def preview(self):
        st = self.run(['--json', 'start'])[1]
        rc, reply = self.run(['--json', 'memory', 'register-task', '--workspace', str(self.w), '--work-id', st['task']['work_id'],
                              '--expected-capsule', st['continuation']['capsule_sha256'], '--dry-run'])
        return dict(reply, exit=rc)

def capsule(sha):
    return json.loads((store / sha[7:] / 'capsule.json').read_text())
def relation(shape, rid):
    return next(r for r in shape['structure']['relations'] if r['id'] == rid)
def ready(reply, kept=()):
    return (reply.get('exit', 0) == 0 and reply.get('result') == 'ready'
            and reply.get(KEPT) == list(kept))
def refused(reply, reason, relation=None, role='set'):
    """Refused for `reason`; with `relation`, while reading that role of it."""
    at = reply.get('diagnosis') or {}
    return (reply.get('exit', 1) != 0 and reply.get('result') == 'failed' and reply.get('reason') == reason
            and (relation is None or (at.get('relation'), at.get('role')) == (relation, role)))

def old_relation(world, rid, words, quote):
    return {'id': rid, 'kind': 'requirement', 'text': quote,
            'source': {'kind': 'user', 'quote': quote, 'prompt_sha256': world.said(words)},
            'target': None, 'scope': None, 'paths': None, 'accepted': 'accepted', 'applicable': True,
            'inapplicable_reason': None, 'stale_reasons': [], 'since_revision': 99, 'depends_on': [], 'next_edge': 0}

def unknown_origin(words=None, times=1, relations=('r99.1',), confirmed=False):
    """A task whose `relations` were set, as the user's, by words that carry pasted material."""
    world = World(); quote = 'Report after every slice.'; world.words = quote + PASTE if words is None else words
    for _ in range(times):
        world.prompt(world.words)
    world.begin()
    def edit(shape):
        shape['structure']['revision'] = 99
        for rid in relations:
            row = old_relation(world, rid, world.words, quote)
            if confirmed:
                row['confirmed'] = {'revision': 99, 'source': dict(row['source'])}
            shape['structure']['relations'].append(row)
    world.reshape(edit)
    return world
def lift(world, rid='r99.1'):
    """The user's own whole message, through today's save."""
    world.prompt(f'lift {rid}')
    return world.change({'op': 'revoke', 'target': rid, 'quote': f'lift {rid}'})
def recorded_lift(world, text, rid='r99.1', sid=None, op='revoke'):
    """A revocation today's save refuses, recorded as an older save would have left it."""
    if sid: world.start(sid)
    world.prompt(text, sid)
    world.save({'next': 'recorded lift'})
    line = next(n for n, e in enumerate(world.events(sid), 1) if e.get('text') == text)
    def edit(shape):
        row = relation(shape, rid); row['accepted'] = 'revoked'
        row['revoked'] = {'revision': shape['structure']['revision'], 'op': op, 'source': {
            'kind': 'user', 'quote': text, 'prompt_sha256': world.said(text, sid), 'session': sid or world.sid, 'line': line}}
    return world.reshape(edit)
def rewrite_events(world, edit, sid=None):
    path = p / 'sessions' / (sid or world.sid) / 'events.jsonl'
    rows = world.events(sid)
    for row in rows: edit(row)
    path.write_text(''.join(json.dumps(row, ensure_ascii=False) + '\n' for row in rows))

# --- 1. Words of unknown origin, then the user's own lift: kept as history, never as authority.
world = unknown_origin()
head = world.selected()
check('unknown_origin_in_force_is_refused', refused(world.preview(), UNVERIFIABLE), world.preview())
check('a_refused_preview_leaves_the_selected_head', world.selected() == head)
lifted_head = lift(world)
before = relation(capsule(lifted_head), 'r99.1')
lifted = world.preview()
check('unknown_origin_lifted_by_the_user_is_kept_as_history', ready(lifted, kept=['r99.1']), lifted)
check('the_kept_relation_still_says_how_it_was_recorded',
      before['source']['kind'] == 'user' and before['accepted'] == 'revoked'
      and relation(capsule(world.selected()), 'r99.1') == before, before)
again = world.change({'kind': 'requirement', 'text': 'Report after every slice.', 'quote': 'Report after every slice.', 'depends_on': []})
renewed = capsule(again)['structure']['relations'][-1]
check('the_old_words_grant_nothing_when_cited_again', renewed['source'].get('kind') != 'user', renewed)

# --- 2. What the exception does not cover: the original, or the lift, does not qualify.
world = unknown_origin(); recorded_lift(world, 'lift r99.1')
check('a_recorded_lift_is_kept_like_a_saved_one', ready(world.preview(), kept=['r99.1']), world.preview())
world = unknown_origin(); recorded_lift(world, 'ok, lift r99.1 then')
check('a_lift_inside_prose_keeps_nothing', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(); recorded_lift(world, 'lift r99.1' + PASTE)
check('a_lift_carrying_material_keeps_nothing', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(); recorded_lift(world, 'lift r99.2')
check('a_lift_of_another_relation_keeps_nothing', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(); recorded_lift(world, 'lift r99.1', op='retract')
check('an_end_that_is_not_a_revoke_keeps_nothing', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(words='<task-notification>\nReport after every slice.\n</task-notification>'); recorded_lift(world, 'lift r99.1')
check('a_notification_is_not_kept', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(); lift(world)
rewrite_events(world, lambda row: row.update(truncated=True) if row.get('text') == world.words else None)
check('a_cut_original_is_not_kept', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(times=2); recorded_lift(world, 'lift r99.1')
check('an_original_recorded_twice_is_not_kept', refused(world.preview(), AMBIGUOUS, 'r99.1'), world.preview())
world = unknown_origin(); lift(world); world.prompt(world.words)
check('an_original_said_again_after_the_lift_is_not_kept', refused(world.preview(), AMBIGUOUS, 'r99.1'), world.preview())
world = unknown_origin(); lift(world)
def forget(shape):
    relation(shape, 'r99.1')['source']['prompt_sha256'] = 'sha256:' + hashlib.sha256(b'never said').hexdigest()
    relation(shape, 'r99.1')['source'].pop('session', None); relation(shape, 'r99.1')['source'].pop('line', None)
world.reshape(forget)
check('a_missing_original_is_not_kept', refused(world.preview(), 'task_registration_source_missing', 'r99.1'), world.preview())
def elsewhere(lift_ts):
    """The lift said in another session; `lift_ts(set time)` is the time recorded with it."""
    world = unknown_origin(); other = world.sid + '-other'
    recorded_lift(world, 'lift r99.1', sid=other)
    said = '2026-01-01T12:00:00Z'
    rewrite_events(world, lambda row: row.update(ts=said) if row.get('text') == world.words else None)
    rewrite_events(world, lambda row: row.update(ts=lift_ts(said)) if row.get('text') == 'lift r99.1' else None, other)
    return world.preview()
later = lambda ts: ts[:11] + '23:59:59Z'
reply = elsewhere(later)
check('a_lift_elsewhere_at_a_later_recorded_time_is_kept', ready(reply, kept=['r99.1']), reply)
for label, lift_ts in (
    ('a_lift_in_the_same_second_elsewhere_keeps_nothing', lambda ts: ts),
    ('a_lift_time_with_an_offset_orders_nothing', lambda ts: later(ts)[:-1] + '+09:00'),
    ('a_lift_time_with_fractions_orders_nothing', lambda ts: later(ts)[:-1] + '.5Z'),
    ('a_lift_without_a_time_orders_nothing', lambda ts: ''),
):
    reply = elsewhere(lift_ts)
    check(label, refused(reply, UNVERIFIABLE, 'r99.1'), reply)

# --- 3. Decided per relation: nothing borrows the kept history.
for label, order in (('shared_words_are_judged_for_the_other_relation', ('r99.1', 'r99.2')),
                     ('shared_words_are_judged_in_either_order', ('r99.2', 'r99.1'))):
    world = unknown_origin(relations=order); lift(world)
    check(label, refused(world.preview(), UNVERIFIABLE, 'r99.2'), world.preview())
world = unknown_origin(confirmed=True); recorded_lift(world, 'lift r99.1')
check('a_confirmed_relation_is_not_kept', refused(world.preview(), UNVERIFIABLE, 'r99.1'), world.preview())
world = unknown_origin(); lift(world)
def also_pending(shape):
    row = relation(shape, 'r99.1'); row['revoke_proposed'] = {'revision': shape['structure']['revision'], 'source': dict(row['source'])}
world.reshape(also_pending)
check('kept_words_do_not_serve_another_role_of_the_relation',
      refused(world.preview(), UNVERIFIABLE, 'r99.1', 'revoke_proposed'), world.preview())
world = unknown_origin(); lift(world)
def set_again(shape):
    shape['structure']['relations'].append(old_relation(world, 'r99.3', world.words, 'Report after every slice.'))
world.save({'next': 'later'}); world.reshape(set_again)
check('the_same_words_set_again_are_not_kept', refused(world.preview(), UNVERIFIABLE, 'r99.3'), world.preview())

# --- 4. Repeated short words require the original position.
def repeated(words='批准', earlier=1, receipt='first', elsewhere=False, half=False, positioned=False, later_count=6):
    world = World()
    for _ in range(earlier):
        world.prompt(words)
    world.begin()
    if words == '批准':
        added = world.change({'kind': 'requirement', 'text': 'Agreed plan', 'quote': words, 'depends_on': []})
        world.rid = capsule(added)['structure']['relations'][-1]['id']
        def unplace(shape):
            source = relation(shape, world.rid)['source']
            source.pop('line', None)
            if not half: source.pop('session', None)
        world.first = added if positioned else world.reshape(unplace)
    else:
        world.rid = 'r99.1'; world.save({'next': 'before'})
        def add(shape):
            shape['structure']['revision'] = 99
            row = old_relation(world, world.rid, words, '批准')
            if positioned:
                line = next(i for i, e in enumerate(world.events(), 1) if e.get('text') == words)
                row['source'].update(session=world.sid, line=line)
            shape['structure']['relations'].append(row)
        world.first = world.reshape(add)
    if receipt == 'first': world.receipt(world.first)
    if receipt == 'failed': world.receipt(world.first, response={'result': 'failed', 'capsule_sha256': world.first})
    if elsewhere:
        world.start(world.sid + '-other')
        for n in range(40):
            world.prompt(f'filler {n}', world.sid + '-other')
        world.prompt(words, world.sid + '-other')
        assert len(world.events(world.sid + '-other')) > len(world.events())
    for _ in range(later_count):
        world.prompt(words)
    later = world.save({'next': 'later'})
    if receipt == 'later': world.receipt(later)
    return world
unpositioned = repeated()
receipt_only = unpositioned.preview()
check('the_first_save_receipt_alone_leaves_repeated_words_ambiguous', refused(receipt_only, AMBIGUOUS, unpositioned.rid), receipt_only)
world = repeated(positioned=True)
placed = world.preview()
check('repeated_words_with_their_original_position_are_accepted', ready(placed), placed)
check('an_ordinary_requirement_is_not_a_confirmation', placed.get('confirmation_references') == 0, placed)
for n, path in enumerate(sorted((p / 'sessions').rglob('*')) + sorted(store.rglob('capsule.json'))):
    os.utime(path, (1_600_000_000 + 997 * (n % 13), 1_600_000_000 + 997 * (n % 13)))
moved = world.preview()
still_ambiguous = unpositioned.preview()
check('file_times_do_not_place_anything', ready(moved) and refused(still_ambiguous, AMBIGUOUS, unpositioned.rid), [moved, still_ambiguous])

# --- 5. No witness, or more than one record it could mean: still ambiguous.
for label, options in (
    ('no_receipt_leaves_the_source_ambiguous', dict(receipt=None)),
    ('a_receipt_for_a_later_save_places_nothing', dict(receipt='later')),
    ('a_refused_save_is_not_a_receipt', dict(receipt='failed')),
    ('two_records_before_the_receipt_stay_ambiguous', dict(earlier=2)),
    ('a_record_in_another_session_stays_ambiguous', dict(elsewhere=True)),
):
    world = repeated(**options)
    check(label, refused(world.preview(), AMBIGUOUS, world.rid), world.preview())
for label, front in (('a_placed_source_is_not_borrowed_by_a_later_relation', False),
                     ('a_placed_source_is_not_borrowed_in_the_other_order', True)):
    world = repeated(positioned=True)
    def share(shape):
        rows = shape['structure']['relations']; other = dict(relation(shape, world.rid), id='r98.1')
        other['source'] = {k: v for k, v in other['source'].items() if k not in ('session', 'line')}
        rows.insert(0 if front else len(rows), other)
    world.reshape(share)
    check(label, refused(world.preview(), AMBIGUOUS, 'r98.1'), world.preview())
world = repeated(half=True)
check('half_a_place_is_invalid_not_recovered', refused(world.preview(), 'task_registration_source_invalid', world.rid), world.preview())

# --- 6. Placed, the record is judged as any other.
world = repeated(words='批准' + PASTE, positioned=True)
check('a_placed_record_of_unknown_origin_still_refuses', refused(world.preview(), UNVERIFIABLE, world.rid), world.preview())
recorded_lift(world, f'lift {world.rid}', rid=world.rid)
check('a_placed_record_of_unknown_origin_is_not_kept_by_a_lift', refused(world.preview(), UNVERIFIABLE, world.rid), world.preview())
world = repeated(positioned=True)
def confirm(shape):
    row = relation(shape, world.rid)
    row['confirmed'] = {'revision': shape['structure']['revision'], 'method': 'approval', 'source': dict(row['source'])}
world.reshape(confirm)
check('a_placed_source_confirms_nothing', refused(world.preview(), 'task_registration_confirmation_invalid', world.rid, None), world.preview())

# --- 7. Another fault on a kept relation, and anything that moves after the preview.
world = unknown_origin(); lift(world)
def pending(shape):
    relation(shape, 'r99.1')['revoke_proposed'] = {'revision': 100, 'source': {
        'kind': 'user', 'quote': 'x', 'prompt_sha256': 'sha256:' + hashlib.sha256(b'never said').hexdigest()}}
world.reshape(pending)
check('another_role_of_a_kept_relation_is_still_checked',
      refused(world.preview(), 'task_registration_source_missing', 'r99.1', 'revoke_proposed'), world.preview())
def registration(world, capsule_sha):
    st = world.run(['--json', 'start'])[1]
    return ['--json', 'memory', 'register-task', '--workspace', str(world.w), '--work-id', st['task']['work_id'],
            '--expected-capsule', capsule_sha]
world = repeated(later_count=0); late = world.sid + '-late'; world.start(late)
seen = world.selected(); plan = world.preview()
world.prompt('批准', late)
rc, held = world.run([*registration(world, seen), '--apply-plan', plan['plan_sha256']])
check('a_source_added_after_the_preview_is_not_published',
      ready(plan) and refused(dict(held, exit=rc), AMBIGUOUS, world.rid) and world.selected() == seen,
      [plan, held, world.selected(), seen])
world = unknown_origin(); lift(world); seen = world.selected(); plan = world.preview()
world.save({'next': 'moved on'})
rc, moved = world.run([*registration(world, seen), '--apply-plan', plan['plan_sha256']])
check('a_head_moved_after_the_preview_is_not_published', rc != 0 and moved.get('reason') == 'checkpoint_conflict', moved)

# --- 8. Publication: the history arrives whole and unchanged.
for label in ('kept_history_is_published_whole', 'placed_history_is_published_whole'):
    if label.startswith('kept'):
        world = unknown_origin(); lift(world); rid = 'r99.1'
    else:
        world = repeated(positioned=True); rid = world.rid
    seen = world.selected(); rows = capsule(seen)['structure']['relations']; raw = (store / seen[7:] / 'capsule.json').read_bytes()
    plan = world.preview()
    wid = world.run(['--json', 'start'])[1]['task']['work_id']
    rc, done = world.run([*registration(world, seen), '--apply-plan', plan.get('plan_sha256', 'none')])
    after = world.run(['--json', '--work-id', wid, 'start'])[1].get('continuation', {}).get('capsule_sha256')
    kept_rows = capsule(after)['structure']['relations'] if after else None
    check(label, rc == 0 and done.get('result') == 'pass' and kept_rows == rows
          and (store / seen[7:] / 'capsule.json').read_bytes() == raw and relation(capsule(after), rid) == relation(capsule(seen), rid),
          [rc, done, after])
    if label.startswith('kept') and after:
        revision = capsule(after)['structure']['revision']
        rc, cited = world.run(['--json', '--work-id', wid, 'memory', 'save', '--merge'], {'structure_delta': {
            'read_revision': revision, 'changes': [{'kind': 'requirement', 'text': 'Report after every slice.',
                                                    'quote': 'Report after every slice.', 'depends_on': []}]}})
        published = rc == 0 and cited.get('result') == 'pass' and cited.get('capsule_sha256') not in (None, after)
        updated = capsule(cited['capsule_sha256'])['structure']['relations'] if published else []
        previous_ids = {r['id'] for r in kept_rows}
        added = [r for r in updated if r['id'] not in previous_ids]
        check('the_old_words_grant_nothing_after_publication',
              published and len(added) == 1 and added[0]['text'] == 'Report after every slice.'
              and added[0]['source']['kind'] == 'material'
              and relation(capsule(cited['capsule_sha256']), 'r99.1')['accepted'] == 'revoked', [rc, cited, added])

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if checks and all(checks) else 1)
PY
