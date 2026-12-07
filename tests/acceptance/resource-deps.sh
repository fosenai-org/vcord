#!/bin/sh
# D2 (execution plan §29, §31): a relation of the task structure may hold on
# named resources; the environment records their content when the relation is
# registered and compares it at every read. A changed resource marks only the
# relation holding on it; a requirement stays in force and a boundary still
# blocks; an unrelated save does not clear the mark; a review cites the state
# shown and clears only that edge; a wrong dependency is corrected on the edge,
# the requirement untouched; undeclared dependencies are unknown, never
# "unaffected". Git workspace first, then a dataset workspace.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/resource-deps.XXXXXX")")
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
check('dependencies_registered', saved.get('result') == 'pass' and saved.get('structure_revision') == 1)
s0 = structure()
check('nothing_needs_review_at_registration', s0.get('needs_review') == {} and s0.get('dependencies_undeclared') == [])
first = screen()
check('first_screen_names_what_each_holds_on', '(holds on src/a.py)' in line(first, 'r1.1') and 'needs recheck' not in first)
unchanged_ctx = context(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='Nothing changed yet.'))
check('unchanged_basis_shows_no_unknown_in_any_entry', 'effect unknown' not in first and 'effect unknown' not in unchanged_ctx
      and structure().get('dependencies_undeclared') == [])
directory = save({'structure_delta': {'read_revision': 1, 'changes': [
    {'kind': 'requirement', 'text': 'D', 'depends_on': ['src/']}]}})
check('directory_dependency_refused_not_dropped', 'structure_dependency_unobservable:src/' in json.dumps(directory))

# resource A changes (uncommitted): only A needs recheck; B does not; the boundary still blocks
(work / 'src/a.py').write_text('a2\n')
view = context(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='Continue.'))
check('changed_resource_marks_only_its_relation', 'src/a.py changed, now' in line(view, 'r1.1') and '[r1.1.d1]' in line(view, 'r1.1')
      and 'needs recheck' not in line(view, 'r1.2') and 'needs recheck' not in line(view, 'r1.3'))
check('requirement_stays_in_force_and_boundary_blocks', '[r1.1] A follows a.py' in view.split('Proposed')[0]
      and pre_edit(sid, 'tests/test_x.py').get('permissionDecision') == 'deny')
tok_a = token(view, 'r1.1', 'r1.1.d1')
check('cited_state_is_the_full_content_identity', tok_a == 'sha256:' + hashlib.sha256(b'a2\n').hexdigest())
check('undeclared_relation_says_unknown_in_the_instruction_context', '(dependencies not declared; effect unknown)' in line(view, 'r1.3'))
delivered = [e for e in events(sid) if e.get('kind') == 'structure_delivered' and e.get('review')]
check('delivery_record_keeps_why_it_warned', delivered and delivered[-1]['review'].get('r1.1', [{}])[0].get('resource') == 'src/a.py'
      and delivered[-1]['review']['r1.1'][0].get('now') == tok_a and delivered[-1].get('dependencies_undeclared') == ['r1.3'])
again = context(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='Go on.'))
check('unchanged_review_state_not_redelivered', again == '')
# an unrelated save does not clear the mark
plain = save({'next': 'keep talking'})
after = screen()
check('unrelated_save_keeps_the_mark', plain.get('result') == 'pass' and 'src/a.py changed' in line(after, 'r1.1')
      and 'needs recheck' not in line(after, 'r1.2'))
check('unrelated_save_keeps_the_unknown', '(dependencies not declared; effect unknown)' in line(after, 'r1.3'))
# the user's own report names the resource and the gap, not only counts
env['HOME'] = str(box / 'home-registered')
shown = display(sid, 'Cord report:', 'm-1')
env['HOME'] = str(prefix / 'home')
check('user_report_names_the_changed_resource', 'Recheck [r1.1]: src/a.py changed (not re-checked)' in shown
      and 'Dependencies not declared, effect unknown: r1.3' in shown)
# declaring no dependencies is the agent's statement and ends the unknown
none = save({'structure_delta': {'read_revision': structure()['revision'], 'changes': [
    {'op': 'depends_on_revise', 'target': 'r1.3', 'add': []}]}})
check('declared_no_dependencies_is_said_as_a_declaration', none.get('result') == 'pass'
      and '(agent declares no dependencies)' in line(screen(), 'r1.3'))
env['HOME'] = str(box / 'home-registered')
shown = display(sid, 'Cord report:', 'm-0')
env['HOME'] = str(prefix / 'home')
check('user_report_says_no_dependencies_is_the_agents_declaration',
      'agent declares no dependencies (not an environment finding): r1.3' in shown and 'effect unknown' not in shown)
# the basis moved as a whole (commit): a relation that declared nothing says so; one whose resource is unchanged says what it holds on
subprocess.run(['git', '-C', str(work), 'commit', '-qam', 'a2'], check=True)
moved = screen()
check('boundary_and_unchanged_resource_say_nothing_unknown', '(holds on src/b.py)' in line(moved, 'r1.2')
      and 'needs recheck' not in line(moved, 'r1.2') and 'not declared' not in line(moved, 'r1.4')
      and 'not declared' not in line(moved, 'r1.3'))
# review: a wrong or outdated token is refused; the cited token clears only this edge
rev = structure()['revision']
wrong = save({'structure_delta': {'read_revision': rev, 'changes': [
    {'op': 'review', 'target': 'r1.1', 'expected': {'r1.1.d1': 'deadbeef'}}]}})
check('review_with_other_state_refused', 'structure_review_basis_stale:r1.1.d1' in json.dumps(wrong))
short = save({'structure_delta': {'read_revision': rev, 'changes': [
    {'op': 'review', 'target': 'r1.1', 'expected': {'r1.1.d1': tok_a[7:15]}}]}})
check('short_prefix_does_not_carry_a_review', 'structure_review_basis_stale:r1.1.d1' in json.dumps(short))
(work / 'src/b.py').write_text('b2\n')
ok = save({'structure_delta': {'read_revision': rev, 'changes': [
    {'op': 'review', 'target': 'r1.1', 'expected': {'r1.1.d1': tok_a}}]}})
reviewed = screen()
check('review_clears_only_the_reviewed_edge', ok.get('result') == 'pass' and 'needs recheck' not in line(reviewed, 'r1.1')
      and 'src/b.py changed' in line(reviewed, 'r1.2'))
check('review_is_not_a_verification', 'reviewed' not in json.dumps(structure().get('needs_review'))
      and structure()['requirements'] == 3)
check('review_is_shown_as_the_agents_declaration', '(agent declared re-checked at revision' in line(reviewed, 'r1.1')
      and 'not a verification' in line(reviewed, 'r1.1'))
env['HOME'] = str(box / 'home-registered')
shown = display(sid, 'Cord report:', 'm-2')
env['HOME'] = str(prefix / 'home')
check('user_report_separates_declaration_from_finding', '[r1.1] agent declared re-checked (revision' in shown
      and 'Recheck [r1.2]: src/b.py changed (not re-checked)' in shown)
# the resource moves on after the agent read it: that review is refused
tok_b = token(reviewed, 'r1.2', 'r1.2.d1')
(work / 'src/b.py').write_text('b3\n')
late = save({'structure_delta': {'read_revision': structure()['revision'], 'changes': [
    {'op': 'review', 'target': 'r1.2', 'expected': {'r1.2.d1': tok_b}}]}})
check('review_after_the_resource_moved_on_is_refused', 'structure_review_basis_stale:r1.2.d1' in json.dumps(late))
# a wrong dependency is corrected on the edge: the requirement, its id and words stay; the removed id is not reused
fixed = save({'structure_delta': {'read_revision': structure()['revision'], 'changes': [
    {'op': 'depends_on_revise', 'target': 'r1.2', 'remove': ['r1.2.d1'], 'add': ['src/c.py']}]}})
corrected = screen()
check('dependency_corrected_requirement_kept', fixed.get('result') == 'pass' and '[r1.2] B follows b.py (holds on src/c.py)' in corrected
      and structure()['requirements'] == 3)
(work / 'src/c.py').write_text('c2\n')
check('new_edge_id_is_not_a_reused_one', '[r1.2.d2]' in line(screen(), 'r1.2'))
(work / 'src/c.py').unlink()
check('a_missing_resource_is_said_to_be_gone', 'src/c.py is gone [r1.2.d2]' in line(screen(), 'r1.2'))
# the review state is part of the delivered state: the same resource changing again is delivered again,
# also when the two contents share the first eight hex digits of their digests (codex §33.4)
one, two = b'cord-review-content-42998', b'cord-review-content-49915'
assert hashlib.sha256(one).hexdigest()[:8] == hashlib.sha256(two).hexdigest()[:8]
(work / 'src/a.py').write_bytes(one)
first_change = context(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='And now?'))
tok_one = token(first_change, 'r1.1', 'r1.1.d1')
(work / 'src/a.py').write_bytes(two)
second_change = context(hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='And again?'))
check('resource_changing_again_redelivers', 'src/a.py changed' in line(first_change, 'r1.1') and 'src/a.py changed' in line(second_change, 'r1.1'))
colliding = save({'structure_delta': {'read_revision': structure()['revision'], 'changes': [
    {'op': 'review', 'target': 'r1.1', 'expected': {'r1.1.d1': tok_one}}]}})
check('colliding_prefix_state_is_refused', tok_one and 'structure_review_basis_stale:r1.1.d1' in json.dumps(colliding))

# a task with only an undeclared requirement (no declared resource, no recorded check):
# turning unknown is a state change delivered once, then quiet (codex §35.3)
work2 = box / 'work2'; (work2 / 'src').mkdir(parents=True)
(work2 / 'src/u.py').write_text('u1\n')
subprocess.run(['git', '-C', str(work2), 'init', '-q'], check=True)
subprocess.run(['git', '-C', str(work2), '-c', 'user.email=x@y', '-c', 'user.name=x', 'add', '-A'], check=True)
subprocess.run(['git', '-C', str(work2), '-c', 'user.email=x@y', '-c', 'user.name=x', 'commit', '-qm', 'base'], check=True)
work2 = Path(os.path.realpath(work2))


def hook2(sub, sid, **payload):
    return run(['hook', sub], json.dumps(dict(session_id=sid, cwd=str(work2), **payload)), work2)


sid2 = 'deps-2'
run(['start', '--hook'], json.dumps(dict(session_id=sid2, cwd=str(work2), hook_event_name='SessionStart', source='startup')), work2)
hook2('user-prompt', sid2, hook_event_name='UserPromptSubmit', prompt='Keep U correct.')
reg2 = save({'objective': 'u', 'stage': 's', 'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'U correct', 'quote': 'Keep U correct.'}]}}, work2)
normal = context(hook2('user-prompt', sid2, hook_event_name='UserPromptSubmit', prompt='Go.'))
check('undeclared_only_task_gets_its_structure', reg2.get('result') == 'pass' and '[r1.1] U correct' in normal and 'unknown' not in normal)
check('undeclared_only_task_first_screen_agrees_before_any_change', 'effect unknown' not in screen(work2))
(work2 / 'src/u.py').write_text('u2\n')
turned = context(hook2('user-prompt', sid2, hook_event_name='UserPromptSubmit', prompt='Next.'))
check('turning_unknown_is_delivered_once', '(dependencies not declared; effect unknown)' in line(turned, 'r1.1'))
quiet = context(hook2('user-prompt', sid2, hook_event_name='UserPromptSubmit', prompt='More.'))
check('unknown_unchanged_stays_quiet', quiet == '')
plain2 = save({'next': 'unrelated only'}, work2)
still = screen(work2)
check('unknown_survives_an_unrelated_save_in_the_undeclared_only_task', plain2.get('result') == 'pass'
      and '(dependencies not declared; effect unknown)' in line(still, 'r1.1'))
ended = save({'structure_delta': {'read_revision': structure(work2)['revision'], 'changes': [
    {'op': 'depends_on_revise', 'target': 'r1.1', 'add': ['src/u.py']}]}}, work2)
after_decl = context(hook2('user-prompt', sid2, hook_event_name='UserPromptSubmit', prompt='Now?'))
check('declaring_the_dependency_ends_unknown_and_is_delivered', ended.get('result') == 'pass'
      and '(holds on src/u.py)' in line(after_decl, 'r1.1') and 'unknown' not in line(after_decl, 'r1.1'))

# dataset workspace: a listed file and the schema version are resources; a
# version bump that changes train.csv marks the relation on train.csv only; a
# schema bump with unchanged files marks the relation on the schema only.
def manifest(version, schema):
    files = [{'path': n, 'sha256': 'sha256:' + hashlib.sha256((ds / n).read_bytes()).hexdigest()} for n in ('train.csv', 'holdout.csv')]
    (ds / 'cord-basis.json').write_text(json.dumps({'kind': 'cord-dataset-manifest', 'dataset_id': 'labels', 'version': version,
                                                    'schema_version': schema, 'files': files}, indent=1))

manifest('1', 's1')
run(['--json', 'start'], '', ds)
subprocess.run([cli, 'hook', 'user-prompt'], cwd=ds, env=env, text=True, capture_output=True,
               input=json.dumps(dict(session_id='deps-ds', cwd=str(ds), hook_event_name='UserPromptSubmit',
                                     prompt='Labels follow train.csv. Columns follow the schema.')))
reg = save({'objective': 'clean', 'stage': 'start', 'structure_delta': {'read_revision': 0, 'changes': [
    {'kind': 'requirement', 'text': 'Labels follow train', 'depends_on': ['train.csv']},
    {'kind': 'requirement', 'text': 'Columns follow schema', 'depends_on': ['schema']},
    {'kind': 'requirement', 'text': 'Stats follow the dataset', 'depends_on': ['dataset']}]}}, ds)
check('dataset_dependencies_registered', reg.get('result') == 'pass')
unlisted = save({'structure_delta': {'read_revision': 1, 'changes': [
    {'kind': 'requirement', 'text': 'X', 'depends_on': ['notes.txt']}]}}, ds)
check('unlisted_dataset_file_is_not_a_resource', 'structure_dependency_unobservable:notes.txt' in json.dumps(unlisted))
(ds / 'train.csv').write_text('id,label\n1,neg\n')
manifest('2', 's1')
bumped = screen(ds)
check('dataset_version_bump_marks_the_file_relation_only', 'train.csv changed' in line(bumped, 'r1.1') and 'needs recheck' not in line(bumped, 'r1.2'))
check('dataset_level_dependency_is_its_content', 'dataset changed' in line(bumped, 'r1.3'))
rev = structure(ds)['revision']
tok = token(bumped, 'r1.1', 'r1.1.d1')
ok = save({'structure_delta': {'read_revision': rev, 'changes': [{'op': 'review', 'target': 'r1.1', 'expected': {'r1.1.d1': tok}}]}}, ds)
manifest('2', 's2')
schema = screen(ds)
check('schema_bump_with_unchanged_files_marks_the_schema_relation_only', ok.get('result') == 'pass'
      and 'schema changed, now s2' in line(schema, 'r1.2') and 'needs recheck' not in line(schema, 'r1.1'))
# the same version name republished with other content, and a file re-cleaned without a republish, both move the dataset
rev = structure(ds)['revision']
ok2 = save({'structure_delta': {'read_revision': rev, 'changes': [{'op': 'review', 'target': 'r1.3', 'expected': {'r1.3.d1': token(schema, 'r1.3', 'r1.3.d1')}}]}}, ds)
(ds / 'holdout.csv').write_text('id,label\n3,neg\n')
manifest('2', 's2')
same_name = screen(ds)
check('same_version_name_with_other_content_marks_the_dataset', ok2.get('result') == 'pass' and 'dataset changed' in line(same_name, 'r1.3')
      and 'needs recheck' not in line(same_name, 'r1.1'))
rev = structure(ds)['revision']
ok3 = save({'structure_delta': {'read_revision': rev, 'changes': [{'op': 'review', 'target': 'r1.3', 'expected': {'r1.3.d1': token(same_name, 'r1.3', 'r1.3.d1')}}]}}, ds)
(ds / 'holdout.csv').write_text('id,label\n3,pos\n')
dirty = screen(ds)
check('recleaned_file_without_republish_marks_the_dataset', ok3.get('result') == 'pass' and 'dataset changed' in line(dirty, 'r1.3'))

# SR-1: the save that registers a requirement without depends_on says so in its
# own receipt and gives the change set that declares it; a hint, never a refusal.
hint = saved.get('dependencies_undeclared') or {}
check('receipt_names_what_was_registered_without_dependencies', hint.get('relations') == ['r1.3']
      and 'unknown, not none' in hint.get('meaning', ''))
quiet = save({'next': 'carry on'})
check('a_save_that_registers_nothing_carries_no_such_field', quiet.get('result') == 'pass'
      and 'dependencies_undeclared' not in quiet and '[r1.3]' in screen())
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='E must stay small. F must stay simple.')
rev = structure()['revision']
none = save({'structure_delta': {'read_revision': rev, 'changes': [
    {'kind': 'requirement', 'text': 'E stays small', 'quote': 'E must stay small.', 'depends_on': []}]}})
check('a_declared_empty_registration_is_not_named', none.get('result') == 'pass' and 'dependencies_undeclared' not in none)
rev = structure()['revision']
bare = save({'structure_delta': {'read_revision': rev, 'changes': [
    {'kind': 'requirement', 'text': 'F stays simple', 'quote': 'F must stay simple.'}]}})
given = bare.get('dependencies_undeclared') or {}
named = (given.get('relations') or [''])[0]
taken = save(given.get('declare') or {})
check('the_given_declaration_is_accepted_as_it_is', bare.get('result') == 'pass' and named == f'r{rev + 1}.1'
      and taken.get('result') == 'pass' and 'dependencies_undeclared' not in taken
      and 'dependencies not declared' not in line(screen(), named) and f'[{named}]' in screen())

(box / 'counts').write_text(f'{sum(checks)} {sum(not c for c in checks)}\n')
PY
then
  read ok bad <"$BOX/counts"
else
  bad=1
fi
printf 'summary pass=%s failed=%s\n' "${ok:-0}" "$bad"
[ "$bad" -eq 0 ]
