#!/bin/sh
# W5 §33.5 (r23.2): a relation set by the user's words in a session that has
# ended and been folded is still revoked by their later words from a new
# session. The folded source is read cold only for that placement; the active
# index keeps its meaning and the old session is not reopened. A source that
# is missing, repeated, tampered with, another task's, or not the user's own
# instruction is refused, never "found" by its text.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/structure-source.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=structure-source\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'fixture\n' >"$BOX/work/a"; git -C "$BOX/work" add a; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import json, os, shutil, subprocess, sys, time
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:400]), flush=True)
def run(args, data=None, extra=None):
    r = subprocess.run([cli, *args], cwd=w, env=dict(env, **(extra or {})), input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=120)
    try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
def hook(sub, sid, **payload):
    return run(['hook', sub], dict(session_id=sid, cwd=str(w), **payload))
def start(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup'))
def prompt(sid, text, **extra):
    return hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text, **extra)
def stop(sid):
    return hook('stop', sid)
def save(data, work=None):
    args = ['--json'] + (['--work-id', work] if work else []) + ['memory', 'save', '--merge']
    return run(args, data)
def capsule(reply):
    return json.loads((p / 'workspace-checkpoints' / reply.get('capsule_sha256', 'sha256:x')[7:] / 'capsule.json').read_text())
def relations(reply):
    return {r['id']: r for r in capsule(reply).get('structure', {}).get('relations', [])}
def revision():
    rc, st = run(['--json', 'start'])
    sha = st.get('continuation', {}).get('capsule_sha256')
    return capsule({'capsule_sha256': sha}).get('structure', {}).get('revision', 0)
def session(sid):
    return p / 'sessions' / sid
def meta(sid):
    return json.loads((session(sid) / 'meta.json').read_text())
def folded(sid):
    m = meta(sid)
    return bool(m.get('ended')) and m.get('_cord_folded_bytes') == (session(sid) / 'events.jsonl').stat().st_size
def revoke(target, quote, **extra):
    rc, r = save({'structure_delta': {'read_revision': revision(), 'changes': [{'op': 'revoke', 'target': target, 'quote': quote}]}}, **extra)
    return r
def refused(r, reason):
    return r.get('result') != 'pass' and reason in json.dumps(r)

# --- The old session: the user's words set relations; one is revoked while it is still active.
old = 'old-session'
start(old)
prompt(old, 'Cap the budget at 6 days.')
prompt(old, 'Keep the public API stable.')
prompt(old, '<system-reminder>\nnote\n</system-reminder>\n\nAvoid vendor changes.')
prompt(old, 'Log quietly.'); prompt(old, 'Log quietly.')
rc, r = save({'objective': 'source fixture', 'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'Budget 6 days', 'quote': 'Cap the budget at 6 days.'},
    {'kind': 'requirement', 'text': 'API stable', 'quote': 'Keep the public API stable.'},
    {'kind': 'requirement', 'text': 'No vendor changes', 'quote': 'Avoid vendor changes.'},
    {'kind': 'requirement', 'text': 'Quiet logs', 'quote': 'Log quietly.'}]}})
rel = relations(r) if rc == 0 else {}
check('relations_set_from_the_old_session', rc == 0 and [rel.get(i, {}).get('accepted') for i in ('r1.1', 'r1.2', 'r1.3', 'r1.4')] == ['accepted', 'accepted', 'proposed', 'accepted'], r)
check('material_source_is_recorded_as_such', rel.get('r1.3', {}).get('source', {}).get('kind') == 'material')
prompt(old, 'Raise the budget to 7 days.')
active = revoke('r1.1', 'Raise the budget to 7 days.')
check('active_session_revokes_as_before', active.get('result') == 'pass' and relations(active)['r1.1']['accepted'] == 'revoked', active)

# A relation whose only original will be gone, and another task holding the same words.
gone = 'gone-session'
start(gone); prompt(gone, 'Use tabs.')
rc, g = save({'structure_delta': {'read_revision': revision(), 'changes': [{'kind': 'requirement', 'text': 'Tabs', 'quote': 'Use tabs.'}]}})
check('gone_relation_set', rc == 0 and relations(g).get('r3.1', {}).get('accepted') == 'accepted', g)
rc, created = run(['--json', 'start', '--new-task'])
other_task = created.get('work_id')
save({'objective': 'OTHER_TASK'}, work=other_task)
other = 'other-task-session'
start(other); prompt(other, 'Use tabs.', work_id=other_task)
# A relation whose original will be altered on disk.
tamper = 'tamper-session'
start(tamper); prompt(tamper, 'Use spaces.')
rc, t = save({'structure_delta': {'read_revision': revision(), 'changes': [{'kind': 'requirement', 'text': 'Spaces', 'quote': 'Use spaces.'}]}})
check('tamper_relation_set', rc == 0 and relations(t).get('r4.1', {}).get('accepted') == 'accepted', t)

# --- The old sessions end; the next start folds them out of the active candidates.
time.sleep(1.1)  # recorded times are whole seconds: the new words must be strictly later
for sid in (old, gone, other, tamper):
    stop(sid)
new = 'new-session'
start(new)
if not all(folded(s) for s in (old, gone, tamper)):
    save({'next': 'fold'})
check('old_sessions_ended_and_folded', all(folded(s) for s in (old, gone, tamper)), {s: folded(s) for s in (old, gone, tamper)})
old_meta_before = (session(old) / 'meta.json').read_bytes(); old_events_before = (session(old) / 'events.jsonl').read_bytes()

# --- The new session: the user's later words revoke a relation set in the folded session.
prompt(new, 'Drop the API requirement.')
cross = revoke('r1.2', 'Drop the API requirement.')
check('new_session_revokes_folded_relation', cross.get('result') == 'pass', cross)
after = relations(cross) if cross.get('result') == 'pass' else {}
check('revocation_cites_the_new_words', after.get('r1.2', {}).get('accepted') == 'revoked' and {k: after['r1.2']['revoked']['source'].get(k) for k in ('kind', 'quote')} == {'kind': 'user', 'quote': 'Drop the API requirement.'} and str(after['r1.2']['revoked']['source'].get('prompt_sha256', '')).startswith('sha256:'), after.get('r1.2'))
check('other_relations_unchanged', after.get('r1.4', {}).get('accepted') == 'accepted' and after.get('r1.3', {}).get('accepted') == 'proposed' and after.get('r1.1', {}).get('accepted', 'revoked') == 'revoked', {k: v.get('accepted') for k, v in after.items()})  # r1.1 may be pruned from the retained revocations
check('folded_session_not_reopened', (session(old) / 'meta.json').read_bytes() == old_meta_before and (session(old) / 'events.jsonl').read_bytes() == old_events_before and not (p / 'sessions' / '.active-index' / 'dirty' / old).exists())
rc, h = run(['--json', 'memory', 'history', '--kind', 'prompt', '--grep', 'Keep the public API'])
check('old_words_stay_in_history', len(h.get('entries', [])) == 1, h)

# --- Refusals: the source must be exactly one authorizing original of this task.
events_path = session(tamper) / 'events.jsonl'
raw = events_path.read_bytes(); assert raw.count(b'Use spaces.') == 1
events_path.write_bytes(raw.replace(b'Use spaces.', b'Use spaced.'))  # same length: only the text changes
shutil.rmtree(session(gone))
prompt(new, 'Lift the vendor note.')
material = revoke('r1.3', 'Lift the vendor note.')
check('material_source_is_not_placed', refused(material, 'structure_source_unlocatable:0'), material)
prompt(new, 'Logs may be loud.')
twice = revoke('r1.4', 'Logs may be loud.')
check('repeated_source_is_ambiguous', refused(twice, 'structure_source_unlocatable:0'), twice)
prompt(new, 'Tabs are fine to drop.')
missing = revoke('r3.1', 'Tabs are fine to drop.')
check('missing_original_is_not_borrowed_from_another_task', refused(missing, 'structure_source_unlocatable:0'), missing)
prompt(new, 'Spaces are fine to drop.')
altered = revoke('r4.1', 'Spaces are fine to drop.')
check('altered_original_is_refused', altered.get('result') != 'pass' and ('structure_source_unlocatable:0' in json.dumps(altered) or 'structure_source_unreadable:0' in json.dumps(altered)), altered)
state = relations(run(['--json', 'memory', 'save', '--merge'], {'next': 'end'})[1])
check('refused_targets_still_hold', [state.get(i, {}).get('accepted') for i in ('r1.3', 'r1.4', 'r3.1', 'r4.1')] == ['proposed', 'accepted', 'accepted', 'accepted'])
# A relation's own words, even when folded, do not lift it; later words that
# are not the user's own do not either (S0 holds on the cold path too).
own = revoke('r1.4', 'Log quietly.')
check('own_folded_words_do_not_lift', own.get('result') != 'pass', own)

# Cold authorization must not turn an unreadable duplicate into a unique
# source. Reuse the folded original and assert publication is atomic on every
# refusal (all capsule and selection bytes, not only the returned message).
events_path.write_bytes(raw)  # restore the earlier tampered source
rev = revision()
def checkpoint_bytes():
    root = p / 'workspace-checkpoints'
    return {str(f.relative_to(root)): f.read_bytes() for f in root.rglob('*') if f.is_file()}
def refuse_unchanged(name, target, quote, reason):
    root = p / 'workspace-checkpoints'
    before_dirs = {f for f in root.rglob('*') if f.is_dir()}
    before = checkpoint_bytes()
    rc, reply = save({'structure_delta': {'read_revision': rev, 'changes': [
        {'op': 'revoke', 'target': target, 'quote': quote}]}})
    after = checkpoint_bytes()
    check(name, rc != 0 and refused(reply, reason) and after == before, reply)
    # Negative controls run this same suite against the old binary. Restore
    # this isolated fixture after an unexpected publication so each later
    # counterexample still tests its own failure surface, not a revoked target.
    for name in after.keys() - before.keys():
        (root / name).unlink()
    for directory in sorted((f for f in root.rglob('*') if f.is_dir() and f not in before_dirs), key=lambda f: len(f.parts), reverse=True):
        directory.rmdir()
    for name, data in before.items():
        if after.get(name) != data:
            (root / name).write_bytes(data)

old_path = session(old) / 'events.jsonl'
lines = old_events_before.splitlines(keepends=True)
duplicate = [i for i, line in enumerate(lines) if b'Log quietly.' in line][-1]
bad_lines = {
    'cold_bad_json_cannot_hide_duplicate': b'!' + lines[duplicate][1:],
    'cold_duplicate_key_is_refused': b'{"kind":"prompt","kind":"tool"}\n',
    'cold_non_object_is_refused': b'[]\n',
}
for name, replacement in bad_lines.items():
    changed = list(lines); changed[duplicate] = replacement
    old_path.write_bytes(b''.join(changed))
    refuse_unchanged(name, 'r1.4', 'Logs may be loud.', 'structure_source_unreadable')
    old_path.write_bytes(old_events_before)
for name, suffix in (
    ('cold_partial_tail_is_refused', b'{"kind":'),
    ('cold_unterminated_object_is_refused', b'{"kind":"tool"}'),
):
    old_path.write_bytes(old_events_before + suffix)
    refuse_unchanged(name, 'r1.4', 'Logs may be loud.', 'structure_source_unreadable')
    old_path.write_bytes(old_events_before)

# Both ends of a cold comparison must be canonical, real UTC dates. In
# particular a nonempty '!' previously compared as older than any timestamp.
new_path = session(new) / 'events.jsonl'
new_raw = new_path.read_bytes()
def with_stamp(data, text, stamp):
    records = [json.loads(line) for line in data.splitlines()]
    for event in records:
        if event.get('text') == text:
            if stamp is None:
                event.pop('ts', None)
            else:
                event['ts'] = stamp
    return b''.join((json.dumps(event) + '\n').encode() for event in records)
for side in ('old', 'new'):
    path, original, text = (events_path, raw, 'Use spaces.') if side == 'old' else (new_path, new_raw, 'Spaces are fine to drop.')
    for label, stamp in (
        ('garbage', '!'), ('bad_date', '2026-02-30T00:00:00Z'),
        ('bad_hour', '2026-11-03T24:00:00Z'), ('offset', '2026-11-03T00:00:00+00:00'),
        ('non_string', 1), ('missing', None),
    ):
        path.write_bytes(with_stamp(original, text, stamp))
        refuse_unchanged('cold_' + side + '_time_' + label, 'r4.1', 'Spaces are fine to drop.', 'structure_revoke_quote_not_later')
        path.write_bytes(original)
for label, old_time, new_time in (
    ('same_second', '2024-02-29T12:00:00Z', '2024-02-29T12:00:00Z'),
    ('reverse', '2024-03-01T00:00:00Z', '2024-02-29T23:59:59Z'),
):
    events_path.write_bytes(with_stamp(raw, 'Use spaces.', old_time))
    new_path.write_bytes(with_stamp(new_raw, 'Spaces are fine to drop.', new_time))
    refuse_unchanged('cold_time_' + label, 'r4.1', 'Spaces are fine to drop.', 'structure_revoke_quote_not_later')
events_path.write_bytes(raw); new_path.write_bytes(new_raw)
valid = revoke('r4.1', 'Spaces are fine to drop.')
check('cold_valid_original_recovers_after_refusal', valid.get('result') == 'pass' and relations(valid)['r4.1']['accepted'] == 'revoked', valid)
# --- SR-6b-4: the user's explicit lift is ordered against a complete source of
# unknown origin. A relation set by the user's words before the source rule
# existed has a source that is classified as unknown today (it carries pasted
# material). Today's save would not register it as the user's, so the old
# shape is a production-verified capsule with the relations added, as in
# structure-audit.sh; the sources are real recorded prompts.
import hashlib
PASTE = '\n<pasted_content id="p1">\nnotes\n</pasted_content>'
legacy = 'legacy-session'
LEGACY = [  # (name, kind, first sentence, recorded text, times recorded here)
    ('req', 'requirement', 'Report after every slice.', None, 1),
    ('bnd', 'boundary', 'Do not modify vendor/.', None, 1),
    ('plain', 'requirement', 'Keep the changelog current.', None, 1),
    ('note', 'requirement', 'Keep the cache warm.', '<task-notification>\nKeep the cache warm.\n</task-notification>', 1),
    ('cross', 'requirement', 'Keep the queue short.', '<cross-session-message from="x">\nKeep the queue short.\n</cross-session-message>', 1),
    ('cut', 'requirement', 'Keep the headers sorted.', None, 1),
    ('bent', 'requirement', 'Keep the footers sorted.', None, 1),
    ('twice', 'requirement', 'Keep the imports sorted.', None, 2),
    ('pair', 'requirement', 'Keep the exports sorted.', None, 2),
    ('conf', 'requirement', 'Keep the licence header.', None, 1),
    ('elsewhere', 'requirement', 'Keep the fonts bundled.', None, 0),
    ('shared', 'requirement', 'Keep the icons bundled.', None, 1),
    ('spare', 'requirement', 'Keep the docs indexed.', None, 1),
]
said = {name: (text or first + PASTE) for name, _, first, text, _ in LEGACY}
start(legacy)
for name, _, _, _, times in LEGACY:
    for _ in range(times):
        prompt(legacy, said[name])
elsewhere = 'other-task-legacy'
start(elsewhere)
for name in ('elsewhere', 'shared'):
    prompt(elsewhere, said[name], work_id=other_task)
stop(legacy); stop(elsewhere)
time.sleep(1.1)
lifter = 'lift-session'
start(lifter)
if not folded(legacy):
    save({'next': 'fold the legacy session'})
legacy_path = session(legacy) / 'events.jsonl'
legacy_raw = legacy_path.read_bytes()
def records(data):
    return [json.loads(line) for line in data.splitlines()]
def place(name):
    # (digest, physical line) of the first record of these words in the legacy session.
    for line, event in enumerate(records(legacy_raw), 1):
        if event.get('text') == said[name]:
            return event.get('sha256'), line
    return 'sha256:' + hashlib.sha256(said[name].encode()).hexdigest(), None
def selected():
    return run(['--json', 'start'])[1].get('continuation', {}).get('capsule_sha256')
base_cap = selected()
old_shape = capsule({'capsule_sha256': base_cap})
old_shape['structure']['revision'] = 99
ID = {}
for number, (name, kind, first, _, _) in enumerate(LEGACY, 1):
    ID[name] = f'r99.{number}'
    relation = {'id': ID[name], 'kind': kind, 'text': first,
                'source': {'kind': 'user', 'quote': first, 'prompt_sha256': place(name)[0]},
                'target': None, 'scope': None, 'paths': ['vendor/'] if kind == 'boundary' else None,
                'accepted': 'accepted', 'applicable': True, 'inapplicable_reason': None,
                'stale_reasons': [], 'since_revision': 99, 'depends_on': [], 'next_edge': 0}
    if name == 'conf':
        relation['confirmed'] = {'revision': 99, 'source': {'kind': 'user', 'quote': 'confirm', 'prompt_sha256': place('plain')[0]}}
    old_shape['structure']['relations'].append(relation)
old_bytes = (json.dumps(old_shape, ensure_ascii=False, sort_keys=True, separators=(',', ':')) + '\n').encode()
old_sha = 'sha256:' + hashlib.sha256(old_bytes).hexdigest()
store = p / 'workspace-checkpoints'; leaf = store / old_sha[7:] / 'capsule.json'
leaf.parent.mkdir(mode=0o700); leaf.write_bytes(old_bytes); leaf.chmod(0o600)
repointed = 0
for f in store.rglob('*.json'):
    try: v = json.loads(f.read_text())
    except (ValueError, OSError): continue
    if isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == base_cap:
        v.update(capsule_sha256=old_sha, capsule_path=str(leaf)); f.write_text(json.dumps(v) + '\n'); f.chmod(0o600); repointed += 1
registered = capsule({'capsule_sha256': selected()}).get('structure', {})
check('old_shape_capsule_is_the_one_read', repointed > 0 and selected() == old_sha and registered.get('revision') == 99
      and all(place(n)[1] for n, _, _, _, t in LEGACY if t) and folded(legacy), [repointed, selected(), registered.get('revision')])
def now():
    return relations({'capsule_sha256': selected()})
def lift(name, text=None):
    text = text or f'lift {ID[name]}'
    prompt(lifter, text)
    return revoke(ID[name], text)
def lift_refused(check_name, name, text, reason):
    global rev
    rev = revision()
    prompt(lifter, text)
    refuse_unchanged(check_name, ID[name], text, reason)
other_before = run(['--json', '--work-id', other_task, 'start'])[1].get('continuation', {}).get('capsule_sha256')

# Group 1: the shape of the instruction. Only the user's own whole message
# naming the relation uses the exception.
for check_name, text in (
    ('other_words_do_not_lift_an_unknown_source', 'The changelog can go.'),
    ('a_lift_inside_prose_does_not_lift_an_unknown_source', f'ok, lift {ID["plain"]} then'),
    ('a_quoted_lift_does_not_lift_an_unknown_source', f'"lift {ID["plain"]}"'),
    ('a_conditional_lift_does_not_lift_an_unknown_source', f'lift {ID["plain"]} if the tests pass'),
    ('a_lift_of_another_id_does_not_lift_an_unknown_source', f'lift {ID["spare"]}'),
    ('a_lift_with_a_second_line_does_not_lift_an_unknown_source', f'lift {ID["plain"]}\nand ship'),
):
    lift_refused(check_name, 'plain', text, 'structure_source_unlocatable')
lift_refused('a_boundary_from_an_unknown_source_is_not_relaxed_by_other_words', 'bnd', 'The vendor tree may change now.', 'structure_source_unlocatable')
lift_refused('a_lift_carrying_pasted_material_lifts_nothing', 'plain', f'lift {ID["plain"]}' + PASTE, 'structure_')
lifter_path = session(lifter) / 'events.jsonl'
prompt(lifter, f'please lift {ID["plain"]}')
lifter_raw = lifter_path.read_bytes()
def with_field(data, text, key, value):
    out = records(data)
    for event in out:
        if event.get('text') == text:
            event[key] = value
    return b''.join((json.dumps(event, ensure_ascii=False) + '\n').encode() for event in out)
lifter_path.write_bytes(with_field(lifter_raw, f'please lift {ID["plain"]}', 'truncated', True))
rev = revision()
refuse_unchanged('a_cut_lift_message_lifts_nothing', ID['plain'], f'please lift {ID["plain"]}', 'structure_')
lifter_path.write_bytes(lifter_raw)
done = lift('req')
after = relations(done) if done.get('result') == 'pass' else {}
check('explicit_lift_of_a_requirement_from_an_unknown_source', after.get(ID['req'], {}).get('accepted') == 'revoked', done)
done_b = lift('bnd', f'解除 {ID["bnd"]}')
after_b = relations(done_b) if done_b.get('result') == 'pass' else {}
check('explicit_lift_of_a_boundary_from_an_unknown_source', after_b.get(ID['bnd'], {}).get('accepted') == 'revoked'
      and after_b.get(ID['bnd'], {}).get('revoked', {}).get('op') == 'revoke', done_b)

# Group 2: which old source. Only one complete record of unknown origin.
lift_refused('a_notification_source_is_not_ordered', 'note', f'lift {ID["note"]}', 'structure_source_unlocatable')
lift_refused('another_sessions_message_is_not_ordered', 'cross', f'lift {ID["cross"]}', 'structure_source_unlocatable')
legacy_path.write_bytes(with_field(legacy_raw, said['cut'], 'truncated', True))
lift_refused('a_cut_unknown_source_is_not_ordered', 'cut', f'lift {ID["cut"]}', 'structure_source_unlocatable')
legacy_path.write_bytes(legacy_raw.replace(b'footers sorted', b'footers sorteb'))
lift_refused('an_unknown_source_whose_digest_does_not_match_is_not_ordered', 'bent', f'lift {ID["bent"]}', 'structure_source_un')
legacy_path.write_bytes(legacy_raw)
lift_refused('a_repeated_unknown_source_is_ambiguous', 'twice', f'lift {ID["twice"]}', 'structure_source_unlocatable')
bent_once = legacy_raw.replace(b'exports sorted', b'exports sorteb', 1)
legacy_path.write_bytes(bent_once)
lift_refused('a_damaged_duplicate_does_not_leave_one_good_source', 'pair', f'lift {ID["pair"]}', 'structure_source_un')
legacy_path.write_bytes(legacy_raw)
prompt(lifter, f'lift {ID["plain"]}')
lifter_now = lifter_path.read_bytes()
for label, old_time, new_time in (
    ('same_second', '2024-02-29T12:00:00Z', '2024-02-29T12:00:00Z'),
    ('reverse', '2024-03-01T00:00:00Z', '2024-02-29T23:59:59Z'),
    ('bad_date', '2026-02-30T00:00:00Z', '2026-03-01T00:00:00Z'),
):
    legacy_path.write_bytes(with_stamp(legacy_raw, said['plain'], old_time))
    # Every message that names this lift: the quote may be found in any of them.
    stamped = records(lifter_now)
    for event in stamped:
        if f'lift {ID["plain"]}' in str(event.get('text')):
            event['ts'] = new_time
    lifter_path.write_bytes(b''.join((json.dumps(event, ensure_ascii=False) + '\n').encode() for event in stamped))
    rev = revision()
    refuse_unchanged('unknown_source_time_' + label, ID['plain'], f'lift {ID["plain"]}', 'structure_revoke_quote_not_later')
legacy_path.write_bytes(legacy_raw); lifter_path.write_bytes(lifter_now)
valid = revoke(ID['plain'], f'lift {ID["plain"]}')
check('unknown_source_lift_recovers_after_refusals', valid.get('result') == 'pass' and relations(valid)[ID['plain']]['accepted'] == 'revoked', valid)

# Group 3: the two sources and replay.
lifted = now().get(ID['req'], {})
forged = next(r for r in old_shape['structure']['relations'] if r['id'] == ID['req'])
lift_line = next((line for line, event in enumerate(records(lifter_path.read_bytes()), 1) if event.get('text') == f'lift {ID["req"]}'), None)
check('the_place_found_is_kept_with_the_relations_own_source', (lifted.get('source', {}).get('session'), lifted.get('source', {}).get('line')) == (legacy, place('req')[1])
      and all(lifted['source'].get(k) == forged['source'][k] for k in ('kind', 'quote', 'prompt_sha256')), lifted.get('source'))
check('the_revocations_source_is_the_lift', (lifted.get('revoked', {}).get('source', {}).get('session'), lifted.get('revoked', {}).get('source', {}).get('line')) == (lifter, lift_line)
      and lifted['revoked']['source'].get('quote') == f'lift {ID["req"]}', lifted.get('revoked'))
lift_refused('a_confirmed_relation_is_not_covered', 'conf', f'lift {ID["conf"]}', 'structure_source_unlocatable')
rev = revision()
head = selected()
rc, again = save({'structure_delta': {'read_revision': rev, 'changes': [{'kind': 'requirement', 'text': 'Report after every slice', 'quote': 'Report after every slice.'}]}})
check('the_folded_words_are_not_registered_again_without_a_new_event', rc != 0 and selected() == head, again)
prompt(lifter, said['req'])
rc, anew = save({'structure_delta': {'read_revision': revision(), 'changes': [{'kind': 'requirement', 'text': 'Report after every slice', 'quote': 'Report after every slice.'}]}})
newest = capsule(anew)['structure']['relations'][-1] if rc == 0 else {}
check('the_same_words_sent_anew_are_a_new_event_and_only_a_proposal', rc == 0 and newest.get('accepted') == 'proposed' and newest.get('source', {}).get('kind') == 'material'
      and now().get(ID['req'], {'accepted': 'revoked'})['accepted'] == 'revoked', anew)  # it may be pruned from the retained revocations

# Group 4: which task. Another task's record of the same words is neither a
# duplicate here nor a source here, and that task is not touched.
shared = lift('shared')
check('another_tasks_record_of_the_same_words_is_not_a_duplicate', shared.get('result') == 'pass' and relations(shared)[ID['shared']]['accepted'] == 'revoked', shared)
lift_refused('a_source_recorded_only_in_another_task_is_not_borrowed', 'elsewhere', f'lift {ID["elsewhere"]}', 'structure_source_unlocatable')
other_after = run(['--json', '--work-id', other_task, 'start'])[1].get('continuation', {}).get('capsule_sha256')
check('the_other_task_is_not_changed', other_before is not None and other_after == other_before, [other_before, other_after])

# Group 5: a failure leaves nothing half done.
legacy_path.write_bytes(legacy_raw + b'{"kind":')
lift_refused('an_unreadable_record_refuses_the_lift_and_places_nothing', 'spare', f'lift {ID["spare"]}', 'structure_source_unreadable')
legacy_path.write_bytes(legacy_raw)
check('the_refused_relation_gained_no_place', 'session' not in now()[ID['spare']]['source'] and now()[ID['spare']]['accepted'] == 'accepted', now()[ID['spare']])
spare = revoke(ID['spare'], f'lift {ID["spare"]}')
check('the_same_lift_succeeds_once_the_record_is_readable', spare.get('result') == 'pass' and relations(spare)[ID['spare']]['accepted'] == 'revoked', spare)
last = relations(spare).get(ID['spare'], {}) if spare.get('result') == 'pass' else {}

# Group 6: two generations. The old-shape capsule is not rewritten; what the
# lift published is read back and an ordinary save keeps it.
rc, kept = save({'next': 'after the lifts'})
state = relations(kept) if rc == 0 else {}
check('the_old_shape_capsule_is_not_rewritten', leaf.read_bytes() == old_bytes)
check('an_ordinary_save_keeps_the_place_and_the_revocation', rc == 0 and state.get(ID['spare'], {}).get('accepted') == 'revoked'
      and (state[ID['spare']]['source'].get('session'), state[ID['spare']]['source'].get('line')) == (legacy, place('spare')[1])
      and state[ID['spare']] == last, [kept, last])
rc, read_back = run(['--json', 'start'])
check('the_published_capsule_is_read_back', rc == 0 and read_back.get('result') == 'ready' and read_back.get('continuation', {}).get('capsule_sha256') == kept.get('capsule_sha256'), read_back)
# Group 4, continued: a forked task. The child inherits the relation; the words
# that set it were recorded for the parent.
def head_of(task):
    return run(['--json', '--work-id', task, 'start'])[1].get('continuation', {}).get('capsule_sha256')
rc, made = run(['--json', 'start', '--new-task'])
parent_task = made.get('work_id')
rc, _ = save({'objective': 'PARENT_TASK', 'constraints': [], 'stage': 's', 'unresolved': [], 'evidenceRefs': [], 'next': 'n'}, work=parent_task)
family = 'family-session'
start(family)
FAMILY = 'Keep the schema frozen.' + PASTE
prompt(family, FAMILY, work_id=parent_task)
family_sha = next(e['sha256'] for e in records((session(family) / 'events.jsonl').read_bytes()) if e.get('text') == FAMILY)
parent_base = head_of(parent_task)
parent_shape = capsule({'capsule_sha256': parent_base})
parent_shape.setdefault('structure', {'revision': 0, 'relations': []})
parent_shape['structure']['revision'] = 99
parent_shape['structure'].setdefault('relations', []).append({'id': 'r99.1', 'kind': 'requirement', 'text': 'Keep the schema frozen.',
    'source': {'kind': 'user', 'quote': 'Keep the schema frozen.', 'prompt_sha256': family_sha},
    'target': None, 'scope': None, 'paths': None, 'accepted': 'accepted', 'applicable': True, 'inapplicable_reason': None,
    'stale_reasons': [], 'since_revision': 99, 'depends_on': [], 'next_edge': 0})
parent_bytes = (json.dumps(parent_shape, ensure_ascii=False, sort_keys=True, separators=(',', ':')) + '\n').encode()
parent_old = 'sha256:' + hashlib.sha256(parent_bytes).hexdigest()
parent_leaf = store / parent_old[7:] / 'capsule.json'
parent_leaf.parent.mkdir(mode=0o700); parent_leaf.write_bytes(parent_bytes); parent_leaf.chmod(0o600)
for f in store.rglob('*.json'):
    try: v = json.loads(f.read_text())
    except (ValueError, OSError): continue
    if isinstance(v, dict) and v.get('schema_version') == 'cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256') == parent_base:
        v.update(capsule_sha256=parent_old, capsule_path=str(parent_leaf)); f.write_text(json.dumps(v) + '\n'); f.chmod(0o600)
rc, forked = run(['--json', '--work-id', parent_task, 'memory', 'fork'], {'kind': 'fork', 'expected_parent': head_of(parent_task)})
child_task = forked.get('work_id')
child_head = head_of(child_task) if child_task else None
inherited = relations({'capsule_sha256': child_head}).get('r99.1', {}) if child_head else {}
check('a_forked_task_inherits_the_relation_and_its_source', rc == 0 and child_task not in (None, parent_task) and inherited.get('accepted') == 'accepted'
      and inherited.get('source', {}).get('prompt_sha256') == family_sha and 'session' not in inherited.get('source', {}), [forked, inherited])
stop(family); time.sleep(1.1)
kin = 'kin-session'
start(kin)
parent_head = head_of(parent_task)
prompt(kin, 'lift r99.1', work_id=child_task)
rc, x = save({'structure_delta': {'read_revision': 99, 'changes': [{'op': 'revoke', 'target': 'r99.1', 'quote': 'lift r99.1'}]}}, work=child_task)
check('the_parents_words_are_not_a_source_in_the_child', rc != 0 and refused(x, 'structure_source_unlocatable:0')
      and head_of(child_task) == child_head and head_of(parent_task) == parent_head, x)
prompt(kin, 'please lift r99.1', work_id=parent_task)
rc, y = save({'structure_delta': {'read_revision': capsule({'capsule_sha256': parent_head})['structure']['revision'], 'changes': [{'op': 'revoke', 'target': 'r99.1', 'quote': 'please lift r99.1'}]}}, work=parent_task)
own = relations(y).get('r99.1', {}) if rc == 0 else {}
# The control: the same words are the parent's own record, and there the lift
# holds (whether that record is still among the active ones is not asserted).
check('the_parent_lifts_its_own_relation_and_the_child_is_not_moved', rc == 0 and own.get('accepted') == 'revoked'
      and head_of(child_task) == child_head
      and relations({'capsule_sha256': child_head})['r99.1']['accepted'] == 'accepted', [y, own.get('source')])
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
