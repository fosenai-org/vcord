#!/bin/sh
# Repository identity: an ordinary Git operation must not lock a workspace out
# of its own continuation, and another repository at the same path must still
# be refused. `git stash -u` records untracked files in a parentless commit,
# so the stash no longer counts toward the identity; a name Git refuses (a
# copy "name 2" next to a real ref) is skipped; any other root change of the
# same repository (an orphan branch) is a rotation the Owner carries over with
# `memory migrate-identity` (preview, then --apply), proven by the recorded
# HEAD. Optional: with PLG_TEST_LEGACY_NATIVE_DIR (a native pair from before
# this change) a workspace saved under the old identity keeps working, and a
# stash change there is a rotation, not a dead end.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/repo-identity.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
. "$ROOT/tests/acceptance/lib/prefix.sh"
make_prefix() {
  mkdir -p "$1/home"
  plg_prefix_bin "$1"
  printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=%s\n' "$2" >"$1/owner"
  plg_prefix_manifest "$1"
}
make_prefix "$BOX/prefix" identity
make_prefix "$BOX/gc-prefix" gc-identity
if [ -n "${PLG_TEST_LEGACY_NATIVE_DIR:-}" ]; then
  PLG_TEST_NATIVE_DIR=$PLG_TEST_LEGACY_NATIVE_DIR make_prefix "$BOX/legacy-prefix" legacy
fi

bad=1
if python3 -B - "$BOX" <<'PY'
import hashlib, json, os, shutil, subprocess, sys
from pathlib import Path

box = Path(sys.argv[1])
checks = []


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def git(work, *args):
    subprocess.run(['git', '-C', str(work), *args], check=True, capture_output=True, text=True)


def repo(name, text):
    work = box / name
    work.mkdir()
    work = Path(os.path.realpath(work))
    git(work, 'init', '-q', '-b', 'main')
    git(work, 'config', 'user.email', 'x@y')
    git(work, 'config', 'user.name', 'x')
    (work / 'f.txt').write_text(text)
    git(work, 'add', '-A')
    git(work, 'commit', '-qm', 'base ' + text)
    return work


def cli(prefix, work, *args, stdin=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
    env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix / 'home'))
    p = subprocess.run([str(prefix / 'bin/cord-plg'), '--json', *args], cwd=work, env=env,
                       input=stdin, text=True, capture_output=True, timeout=60)
    try:
        return json.loads(p.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError):
        return {'raw_stdout': p.stdout, 'raw_stderr': p.stderr, 'exit': p.returncode}


def save(prefix, work, objective, work_id=None):
    fields = dict(objective=objective, constraints=[], stage='s', unresolved=['keep going'],
                  evidenceRefs=[], next='n')
    args = (['--work-id', work_id] if work_id else []) + ['memory', 'save']
    return cli(prefix, work, *args, stdin=json.dumps(fields))


def start(prefix, work, work_id=None):
    return cli(prefix, work, *((['--work-id', work_id] if work_id else []) + ['start']))


def reason(reply):
    return reply.get('reason') or reply.get('start', {}).get('reason') or ''


def resumed(reply, objective):
    return reply.get('result') == 'ready' and objective in json.dumps(reply, ensure_ascii=False)


prefix = box / 'prefix'

# 1. A new workspace: stash -u in and out never changes its identity.
w1 = repo('w1', 'one')
check('first_save', save(prefix, w1, 'keep the work').get('result') == 'pass')
(w1 / 'untracked.txt').write_text('u')
git(w1, 'stash', 'push', '-q', '-u', '-m', 'probe')
check('stash_u_pushed_still_resumes', resumed(start(prefix, w1), 'keep the work'))
check('stash_u_pushed_still_saves', save(prefix, w1, 'keep the work').get('result') == 'pass')
git(w1, 'stash', 'pop', '-q')
check('stash_popped_still_resumes', resumed(start(prefix, w1), 'keep the work'))

# 2. A ref name Git refuses (a "name 2" copy) is skipped, not fatal.
heads = w1 / '.git' / 'refs' / 'heads'
shutil.copy(heads / 'main', heads / 'main 2')
check('space_named_ref_copy_ignored', resumed(start(prefix, w1), 'keep the work'))
(heads / 'main 2').unlink()

# 3. An orphan branch adds a root: the same repository under a new identity.
w2 = repo('w2', 'two')
check('default_saved', save(prefix, w2, 'default goal').get('result') == 'pass')
task = cli(prefix, w2, 'start', '--new-task').get('work_id')
check('task_saved', bool(task) and save(prefix, w2, 'task goal', task).get('result') == 'pass')
git(w2, 'checkout', '-q', '--orphan', 'other')
(w2 / 'g.txt').write_text('orphan')
git(w2, 'add', '-A')
git(w2, 'commit', '-qm', 'orphan root')
git(w2, 'checkout', '-q', 'main')
blocked = start(prefix, w2)
check('orphan_root_is_rotation_not_drift', reason(blocked) == 'workspace_identity_rotated')
check('rotation_names_the_command', 'migrate-identity' in json.dumps(blocked))
preview = cli(prefix, w2, 'memory', 'migrate-identity')
check('preview_lists_default_and_task', preview.get('result') == 'preview'
      and sorted(str(i.get('work_id')) for i in preview.get('items', [])) == sorted(['None', task]))
check('preview_changes_nothing', reason(start(prefix, w2)) == 'workspace_identity_rotated')
applied = cli(prefix, w2, 'memory', 'migrate-identity', '--apply')
check('apply_publishes_both', applied.get('result') == 'pass' and len(applied.get('published', [])) == 2)
check('default_resumes_after_migration', resumed(start(prefix, w2), 'default goal'))
check('task_resumes_after_migration', resumed(start(prefix, w2, task), 'task goal'))
check('saves_after_migration', save(prefix, w2, 'default goal').get('result') == 'pass')
report = cli(prefix, w2, 'memory', 'report')
check('report_walks_the_rotated_chain', report.get('command') == 'task_report')
again = cli(prefix, w2, 'memory', 'migrate-identity')
check('nothing_left_to_migrate', again.get('result') == 'not_applicable')
retired = list((prefix / 'workspace-checkpoints/selections').rglob('rotated-*.json'))
# Registered heads retain an exact retirement fence instead of renaming a
# location-scoped pointer. Count only a verified marker for this task/place.
root = prefix / 'workspace-checkpoints'
for pointer in (root / 'repo-selections/v1').glob('*/*/active.json'):
    obj = json.loads(pointer.read_text())
    raw = Path(obj['capsule_path']).read_bytes()
    marker = json.loads(raw)
    registration = marker.get('registration', {})
    if registration.get('work_id') != task or marker.get('workspace_identity', {}).get('workspace') != str(w2):
        continue
    assert obj['capsule_sha256'] == 'sha256:' + hashlib.sha256(raw).hexdigest()
    assert marker['schema_version'] == 'cord-plg-workspace-fresh-selection/v1'
    proof_sha = registration['proof_sha256']
    proof_raw = (root / 'registration-proofs/v1' / proof_sha[7:] / 'proof.json').read_bytes()
    assert proof_sha == 'sha256:' + hashlib.sha256(proof_raw).hexdigest()
    proof = json.loads(proof_raw)
    assert proof['mode'] == 'rotate_registered' and proof['work_id'] == task
    backup = root / 'registration-sources/v1' / proof['source_pointer_sha256'][7:] / 'pointer.json'
    assert 'sha256:' + hashlib.sha256(backup.read_bytes()).hexdigest() == proof['source_pointer_sha256']
    assert json.loads(backup.read_text())['capsule_sha256'] == proof['source_head']
    retired.append(pointer)
check('old_pointers_retired_not_deleted', len(retired) == 2)
# A second root change after the migration is again one rotation, not ambiguous.
git(w2, 'branch', '-q', '-D', 'other')
second = start(prefix, w2)
check('second_root_change_is_one_rotation', reason(second) == 'workspace_identity_rotated')
check('second_migration_applies',
      cli(prefix, w2, 'memory', 'migrate-identity', '--apply').get('result') == 'pass')
check('resumes_after_second_migration', resumed(start(prefix, w2), 'default goal'))

# 4. Another repository at the same path is still refused.
w3 = repo('w3', 'three')
check('w3_saved', save(prefix, w3, 'w3 goal').get('result') == 'pass')
shutil.rmtree(w3)
w3.mkdir()
git(w3, 'init', '-q', '-b', 'main')
git(w3, 'config', 'user.email', 'x@y')
git(w3, 'config', 'user.name', 'x')
(w3 / 'f.txt').write_text('a different project')
git(w3, 'add', '-A')
git(w3, 'commit', '-qm', 'another root')
check('other_repository_same_path_is_drift', reason(start(prefix, w3)) == 'workspace_identity_drift')
check('other_repository_cannot_migrate',
      cli(prefix, w3, 'memory', 'migrate-identity', '--apply').get('result') == 'not_applicable')

# Recovery/validation controls exercise the public CLI with isolated stores.
def selection(work):
    root = prefix / 'workspace-checkpoints'
    found = []
    for pointer in root.glob('selections/v1/*/active.json'):
        obj = json.loads(pointer.read_text())
        cap = json.loads(Path(obj['capsule_path']).read_text())
        if cap['workspace_identity']['workspace'] == str(work):
            found.append((pointer, obj, cap))
    return found


def orphan(work, name):
    git(work, 'checkout', '-q', '--orphan', name)
    git(work, 'commit', '--allow-empty', '-qm', name)
    git(work, 'checkout', '-q', 'main')


# Reconstruct the durable crash window after publishing the new pointer but
# before retiring the old one. Test both sides of compatibility-pointer write.
for legacy_written in (False, True):
    wr = repo('recovery-' + str(legacy_written), 'recovery')
    save(prefix, wr, 'original recovery goal')
    old_pointer, old_obj, _ = selection(wr)[0]
    orphan(wr, 'other')
    cli(prefix, wr, 'memory', 'migrate-identity', '--apply')
    next(old_pointer.parent.glob('rotated-*.json')).rename(old_pointer)
    if not legacy_written:
        (prefix / 'workspace-checkpoints/active.json').write_text(json.dumps(old_obj))
    retry = cli(prefix, wr, 'memory', 'migrate-identity', '--apply')
    check('interrupted_rotation_repaired_' + str(legacy_written),
          retry.get('result') == 'pass' and not old_pointer.exists())
    check('repaired_migration_can_advance_' + str(legacy_written),
          save(prefix, wr, 'advanced recovery goal').get('result') == 'pass')
    git(wr, 'branch', '-q', '-D', 'other')
    check('old_roots_do_not_resurrect_old_progress_' + str(legacy_written),
          reason(start(prefix, wr)) == 'workspace_identity_rotated')
    check('return_to_old_roots_carries_latest_progress_' + str(legacy_written),
          cli(prefix, wr, 'memory', 'migrate-identity', '--apply').get('result') == 'pass'
          and resumed(start(prefix, wr), 'advanced recovery goal'))
    orphan(wr, 'third')
    check('next_rotation_not_ambiguous_' + str(legacy_written),
          reason(start(prefix, wr)) == 'workspace_identity_rotated')

# The shared validator (read/show/import), not just the migration writer,
# must require a cross-identity resume to preserve the complete payload.
wv = repo('rotation-payload', 'payload')
save(prefix, wv, 'unchanged payload goal')
orphan(wv, 'other')
cli(prefix, wv, 'memory', 'migrate-identity', '--apply')
pointer, obj, original = selection(wv)[0]
for field, value in [('objective', 'changed during rotation'),
                     ('constraints', ['changed constraint']),
                     ('unresolved', ['changed obligation'])]:
    cap = json.loads(json.dumps(original))
    cap['fields'][field]['value'] = value
    raw = (json.dumps(cap, sort_keys=True) + '\n').encode()
    sha = hashlib.sha256(raw).hexdigest()
    dest = prefix / 'workspace-checkpoints' / sha
    dest.mkdir(mode=0o700)
    path = dest / 'capsule.json'
    path.write_bytes(raw)
    path.chmod(0o600)
    forged = dict(obj, capsule_path=str(path), capsule_sha256='sha256:' + sha)
    pointer.write_text(json.dumps(forged))
    check('rotation_rejects_changed_' + field,
          reason(start(prefix, wv)) == 'checkpoint_lineage_identity_mismatch')
    # Reading a digest only inspects that object. To exercise the full history
    # checker, select a valid same-world child of the malformed rotation.
    child = json.loads(json.dumps(cap))
    child['lineage'] = dict(kind='resume', parent_capsule_sha256='sha256:' + sha,
                            parent_head=cap['workspace_identity']['head'])
    child['summary'] = 'later same-world save'
    child_raw = (json.dumps(child, sort_keys=True) + '\n').encode()
    child_sha = hashlib.sha256(child_raw).hexdigest()
    child_dir = prefix / 'workspace-checkpoints' / child_sha
    child_dir.mkdir(mode=0o700)
    child_path = child_dir / 'capsule.json'
    child_path.write_bytes(child_raw)
    child_path.chmod(0o600)
    pointer.write_text(json.dumps(dict(obj, capsule_path=str(child_path),
                                      capsule_sha256='sha256:' + child_sha)))
    shown = cli(prefix, wv, 'memory', 'show')
    check('history_rejects_changed_' + field,
          shown.get('history_check', {}).get('result') == 'failed'
          and shown['history_check'].get('reason') == 'checkpoint_lineage_identity_mismatch')
pointer.write_text(json.dumps(obj))
check('unchanged_rotation_still_resumes', resumed(start(prefix, wv), 'unchanged payload goal'))

we = repo('explicit-only', 'explicit')
explicit = cli(prefix, we, 'start', '--new-task')['work_id']
save(prefix, we, 'explicit goal', explicit)
orphan(we, 'other')
check('explicit_task_gets_rotation_recovery',
      reason(start(prefix, we, explicit)) == 'workspace_identity_rotated')
check('unrelated_work_id_still_unknown',
      reason(start(prefix, we, 'work-' + '0' * 32)) == 'work_id_unknown')
check('explicit_only_migration_resumes',
      cli(prefix, we, 'memory', 'migrate-identity', '--apply').get('result') == 'pass'
      and resumed(start(prefix, we, explicit), 'explicit goal'))

# 5. Optional: a workspace saved by the previous release (stash counted).
# 8. Records of the repository here that were saved at another place are named
# as such by the discovery read; nothing is carried over and nothing is guessed.
def listed(work):
    reply = cli(prefix, work, 'memory', 'ls')
    return reply, {(row['workspace'], row.get('work_id')): row for row in reply.get('workspaces', [])}


m1 = repo('m1', 'moved')
check('moved_default_saved', save(prefix, m1, 'moved default').get('result') == 'pass')
moved_task = cli(prefix, m1, 'start', '--new-task').get('work_id')
check('moved_task_saved', bool(moved_task) and save(prefix, m1, 'moved task', moved_task).get('result') == 'pass')
reply, rows = listed(m1)
check('record_saved_here_is_marked_here',
      rows[(str(m1), None)].get('relation') == 'here' and reply.get('shared_history_elsewhere') == 0)
m1b = box / 'm1-renamed'
m1.rename(m1b)
reply, rows = listed(m1b)
check('renamed_repository_lists_its_records_as_saved_elsewhere',
      all(rows[(str(m1), w)].get('relation') == 'shared_history_elsewhere'
          and rows[(str(m1), w)].get('place_exists') is False for w in (None, moved_task))
      and reply.get('shared_history_elsewhere') == 2)
check('record_of_another_repository_is_not_related',
      rows[(str(w1), None)].get('relation') is None)
check('renamed_repository_still_starts_fresh_without_carrying_anything',
      start(prefix, m1b).get('mode') == 'fresh' and reason(start(prefix, m1b, moved_task)) == 'work_id_unknown')
preview = cli(prefix, m1b, 'memory', 'migrate-identity')
check('migration_preview_counts_records_saved_elsewhere',
      preview.get('result') == 'preview' and preview.get('shared_history_elsewhere') == 2)

m2 = repo('m2', 'cloned')
check('cloned_default_saved', save(prefix, m2, 'cloned default').get('result') == 'pass')
m2c = box / 'm2-clone'
subprocess.run(['git', 'clone', '-q', str(m2), str(m2c)], check=True, capture_output=True)
reply, rows = listed(m2c)
check('clone_lists_the_original_record_as_saved_elsewhere_and_alive',
      rows[(str(m2), None)].get('relation') == 'shared_history_elsewhere'
      and rows[(str(m2), None)].get('place_exists') is True)
m2w = box / 'm2-worktree'
git(m2, 'worktree', 'add', '-qb', 'side', str(m2w))
reply, rows = listed(m2w)
check('sibling_worktree_record_is_marked_as_another_worktree',
      rows[(str(m2), None)].get('relation') == 'same_repository_other_worktree'
      and reply.get('shared_history_elsewhere') == 0)
reply, rows = listed(box)
check('listing_outside_a_git_workspace_relates_nothing',
      reply.get('result') == 'pass' and all(row.get('relation') is None for row in rows.values())
      and 'shared_history_elsewhere' not in reply)


m3 = repo('m3', 'replaced')
check('replaced_default_saved', save(prefix, m3, 'replaced default').get('result') == 'pass')
m3b = box / 'm3-moved'
m3.rename(m3b)
other = repo('m3', 'unrelated repository at the old path')
reply, rows = listed(other)
row = rows[(str(m3), None)]
back, back_rows = listed(m3b)
check('other_repository_at_the_same_path_is_not_here',
      row.get('current') is True and row.get('relation') is None
      and reply.get('shared_history_elsewhere') == 0
      and back_rows[(str(m3), None)].get('relation') == 'shared_history_elsewhere'
      and back_rows[(str(m3), None)].get('place_exists') is True)

def relocation_source(current, saved):
    reply = cli(prefix, current, 'memory', 'migrate-identity')
    groups = [g for g in reply.get('relocation_sources', []) if g.get('workspace') == str(saved)]
    return groups[0] if len(groups) == 1 else {}


gone = relocation_source(m1b, m1)
check('relocation_preview_groups_the_tasks_at_the_missing_source',
      gone.get('source_live') is False and
      {m['work_id'] for m in gone.get('members', [])} == {None, moved_task})
check('relocation_preview_identifies_a_live_clone_source',
      relocation_source(m2c, m2).get('source_live') is True)
check('relocation_preview_checks_the_repository_at_the_old_path',
      relocation_source(m3b, m3).get('source_live') is False)
check('relocation_preview_leaves_a_live_sibling_in_place',
      not relocation_source(m2w, m2) and
      cli(prefix, m2w, 'memory', 'migrate-identity').get('result') == 'not_applicable')
def preview_from(current, source):
    return cli(prefix, current, 'memory', 'migrate-identity', '--from', str(source))


planned = preview_from(m1b, m1)
members = planned.get('plan', {}).get('members', [])
check('named_missing_source_binds_both_task_pointers_default_first',
      planned.get('result') == 'preview' and [m['work_id'] for m in members] == [None, moved_task]
      and all(m['source_pointer_sha256'].startswith('sha256:') and m['destination_pointer_sha256'] is None
              for m in members))
check('same_source_plan_repeats_exactly', planned.get('result') == 'preview' and preview_from(m1b, m1) == planned)
git(m1b, 'commit', '-q', '--allow-empty', '-m', 'destination changed')
changed = preview_from(m1b, m1)
check('destination_commit_changes_plan_with_same_source_heads',
      planned.get('result') == changed.get('result') == 'preview'
      and changed['plan']['members'] == members and changed['plan_sha256'] != planned['plan_sha256'])
live = preview_from(m2c, m2)
check('explicit_live_source_does_not_transfer_work',
      live.get('result') == 'preview' and live['plan']['source_live'] is True
      and start(prefix, m2c).get('mode') == 'fresh')
check('explicit_unrelated_source_refused', preview_from(m2c, w1).get('reason') == 'relocation_source_not_found')
check('explicit_live_worktree_sibling_excluded', preview_from(m2w, m2).get('reason') == 'relocation_source_not_found')
m4 = repo('m4', 'rotated')
check('rotated_default_saved', save(prefix, m4, 'rotated default').get('result') == 'pass')
git(m4, 'checkout', '-q', '--orphan', 'second-root')
git(m4, 'commit', '-qm', 'another root')
git(m4, 'checkout', '-q', 'main')
reply, rows = listed(m4)
check('earlier_identity_at_this_place_is_named',
      rows[(str(m4), None)].get('relation') == 'earlier_identity_here'
      and reply.get('shared_history_elsewhere') == 0)


def objects(work):
    out = subprocess.run(['git', '-C', str(work), 'cat-file', '--batch-all-objects',
                          '--batch-check=%(objectname)'], check=True, capture_output=True, text=True)
    return set(out.stdout.split())


def traced(work, name):
    trace = box / name
    os.environ['GIT_TRACE2_EVENT'] = str(trace)
    try:
        reply, rows = listed(work)
    finally:
        del os.environ['GIT_TRACE2_EVENT']
    starts = [json.loads(line) for line in trace.read_text().splitlines()] if trace.exists() else []
    return reply, rows, [event.get('argv', []) for event in starts if event.get('event') == 'start']


m5 = repo('m5', 'upstream')
git(m5, 'config', 'uploadpack.allowFilter', 'true')
m5p = box / 'm5-partial'
subprocess.run(['git', 'clone', '-q', '--filter=blob:none', '--no-local', m5.as_uri(), str(m5p)],
               check=True, capture_output=True)
(m5 / 'f.txt').write_text('after the clone')
git(m5, 'commit', '-qam', 'not in the partial clone')
later = subprocess.run(['git', '-C', str(m5), 'rev-parse', 'HEAD'], check=True, capture_output=True,
                       text=True).stdout.strip()
check('upstream_saved_after_the_clone', save(prefix, m5, 'upstream default').get('result') == 'pass')
before = objects(m5p)
reply, rows, argv = traced(m5p, 'partial-trace')
check('listing_in_a_partial_clone_fetches_nothing',
      later not in before and objects(m5p) == before and reply.get('result') == 'pass'
      and rows[(str(m5), None)].get('relation') is None
      and not any('fetch' in args for args in argv))

incomplete = preview_from(m5p, m5)
check('an_absent_head_in_a_partial_clone_refuses_relocation_without_fetch',
      incomplete.get('reason') == 'repository_history_unverifiable' and incomplete.get('retryable') is True
      and objects(m5p) == before)

for name in ('m2-clone-b', 'm2-clone-c'):
    subprocess.run(['git', 'clone', '-q', str(m2), str(box / name)], check=True, capture_output=True)
    (box / name / 'f.txt').write_text(name)
    git(box / name, '-c', 'user.email=x@y', '-c', 'user.name=x', 'commit', '-qam', name)
    check(name + '_saved', save(prefix, box / name, name).get('result') == 'pass')
    git(m2c, 'fetch', '-q', str(box / name), 'HEAD:refs/heads/' + name)
reply, rows, argv = traced(m2c, 'roots-trace')
check('relation_reads_this_repository_roots_once',
      reply.get('shared_history_elsewhere') == 3
      and sum('--max-parents=0' in args and '--all' in args for args in argv) <= 1
      and sum('--max-parents=0' in args and '--all' not in args for args in argv) == 1)


# A ref of the repository here names a commit that is not local: the listing
# keeps its rows, says the history could not be checked, and fetches nothing.
(m5p / '.git/refs/heads/restored').write_text(later + '\n')
before = objects(m5p)
reply, rows, argv = traced(m5p, 'restored-ref-trace')
refused = cli(prefix, m5p, 'memory', 'migrate-identity')
check('listing_with_an_unreadable_ref_keeps_rows_and_fetches_nothing',
      reply.get('result') == 'pass' and (str(m5), None) in rows
      and reply.get('relation_check') == 'repository_history_unverifiable'
      and 'shared_history_elsewhere' not in reply
      and objects(m5p) == before and not any('fetch' in args for args in argv)
      and refused.get('result') == 'failed' and refused.get('retryable') is True
      and objects(m5p) == before)
(m5p / '.git/refs/heads/restored').unlink()

m6 = repo('m6', 'same path, another git location')
check('relocated_git_default_saved', save(prefix, m6, 'relocated default').get('result') == 'pass')
m6b = box / 'm6-moved'
m6.rename(m6b)
subprocess.run(['git', 'clone', '-q', '--separate-git-dir', str(box / 'm6-gitdir'), str(m6b), str(m6)],
               check=True, capture_output=True)
reply, rows = listed(m6)
check('same_path_with_another_git_location_is_shared_history_only',
      rows[(str(m6), None)].get('relation') == 'shared_history_here'
      and cli(prefix, m6, 'memory', 'migrate-identity').get('result') == 'not_applicable')

m7 = repo('m7', 'unreadable ancestor')
tree = subprocess.run(['git', '-C', str(m7), 'rev-parse', 'HEAD^{tree}'], check=True, capture_output=True,
                      text=True).stdout.strip()


def commit_tree(parent, text):
    return subprocess.run(['git', '-C', str(m7), 'commit-tree', tree, '-p', parent, '-m', text], check=True,
                          capture_output=True, text=True).stdout.strip()


middle = commit_tree('HEAD', 'middle')
git(m7, 'reset', '-q', '--hard', commit_tree(middle, 'tip'))
check('unreadable_ancestor_default_saved', save(prefix, m7, 'ancestor default').get('result') == 'pass')
git(m7, 'checkout', '-q', '--orphan', 'second-root')
git(m7, 'commit', '-qm', 'another root')
git(m7, 'checkout', '-q', 'main')
loose = m7 / '.git/objects' / middle[:2] / middle[2:]
loose.rename(box / 'm7-middle')
reply, rows = listed(m7)
answers = [cli(prefix, m7, 'memory', 'migrate-identity', *flag) for flag in ([], ['--apply'])]
check('unreadable_history_is_not_answered_as_no_earlier_identity',
      reply.get('result') == 'pass' and (str(m7), None) in rows
      and reply.get('relation_check') == 'repository_history_unverifiable'
      and all(a.get('result') == 'failed' and a.get('reason') == 'repository_history_unverifiable'
              and a.get('retryable') is True for a in answers))
(box / 'm7-middle').rename(loose)
reply, rows = listed(m7)
check('readable_history_again_offers_the_migration',
      rows[(str(m7), None)].get('relation') == 'earlier_identity_here'
      and cli(prefix, m7, 'memory', 'migrate-identity').get('result') == 'preview')

conflict_src = repo('plan-origin', 'plan conflict')
save(prefix, conflict_src, 'cloned default')
conflict_dst = box / 'plan-copy'
subprocess.run(['git', 'clone', '-q', str(conflict_src), str(conflict_dst)], check=True)
before_occupied = save(prefix, conflict_dst, 'keep this independent work')
occupied = preview_from(conflict_dst, conflict_src)
check('occupied_destination_reported_without_changing_either_task',
      before_occupied.get('result') == 'pass' and occupied.get('reason') == 'relocation_destination_occupied'
      and occupied['plan']['members'][0]['destination_pointer_sha256'].startswith('sha256:')
      and resumed(start(prefix, conflict_dst), 'keep this independent work')
      and resumed(start(prefix, conflict_src), 'cloned default'))

# Keep the old objects, walk the public destination, then replace its default
# with independent work. Replaying a completed plan must never revive the old work.
def apply_plan(dst, src, digest):
    return cli(prefix, dst, 'memory', 'migrate-identity', '--from', str(src),
               '--apply', '--plan', digest)

def capsule_bytes(digest):
    return (prefix / 'workspace-checkpoints' / digest[7:] / 'capsule.json').read_bytes()

initial = preview_from(m1b, m1)
digest = initial.get('plan_sha256', 'sha256:' + '0' * 64)
originals = {m['source_head']: capsule_bytes(m['source_head']) for m in initial.get('plan', {}).get('members', [])}
stale = apply_plan(m1b, m1, planned.get('plan_sha256', 'sha256:' + '0' * 64))
check('relocation_rejects_stale_destination_commit_before_publishing',
      stale.get('result') == 'failed' and start(prefix, m1b).get('mode') == 'fresh')
applied = apply_plan(m1b, m1, digest)
check('relocation_publishes_default_then_named_at_the_new_location',
      applied.get('result') == 'pass' and applied['completed'] == applied['total'] == 2
      and [m['work_id'] for m in applied['members']] == [None, moved_task]
      and resumed(start(prefix, m1b), 'moved default')
      and resumed(start(prefix, m1b, moved_task), 'moved task'))
check('relocation_keeps_original_capsule_bytes',
      len(originals) == 2 and all(capsule_bytes(d) == raw for d, raw in originals.items()))
repeat = apply_plan(m1b, m1, digest)
check('relocation_retry_reuses_both_published_members',
      repeat.get('result') == 'pass' and all(m['outcome'] == 'already_published' for m in repeat['members']))
check('relocation_preserves_selected_fields_and_execution_basis',
      applied.get('result') == 'pass' and all(any(
          c.get('lineage', {}).get('parent_capsule_sha256') == d and
          all(c.get(k) == json.loads(raw).get(k) for k in
              ('fields', 'structure', 'touched_files', 'field_basis', 'experience')) and
          all(c['workspace_identity'][k] == json.loads(raw)['workspace_identity'][k]
              for k in ('head', 'dirty_fingerprint', 'branch_ref'))
          for c in (json.loads(f.read_bytes()) for f in
                    (prefix / 'workspace-checkpoints').glob('*/capsule.json')))
          for d, raw in originals.items()))
if applied.get('result') == 'pass':
    cli(prefix, m1b, 'memory', 'close', '--carry-over')
    save(prefix, m1b, 'independent replacement')
def checkpoint_files(p):
    base = p / 'workspace-checkpoints'
    return {f.relative_to(base): hashlib.sha256(f.read_bytes()).digest()
            for f in base.rglob('*') if f.is_file()}

before_retry = checkpoint_files(prefix)
after_close = apply_plan(m1b, m1, digest)
check('replaced_destination_retains_both_publications_and_independent_work',
      after_close.get('result') == 'pass' and after_close.get('completed') == after_close.get('total') == 2
      and all(m['outcome'] == 'already_published' for m in after_close['members'])
      and before_retry == checkpoint_files(prefix)
      and resumed(start(prefix, m1b), 'independent replacement') and resumed(start(prefix, m1b, moved_task), 'moved task'))

gc_prefix = box / 'gc-prefix'
gc_src = repo('gc-src', 'receipt retention')
save(gc_prefix, gc_src, 'original goal')
gc_dst = box / 'gc-dst'
subprocess.run(['git','clone','-q',str(gc_src),str(gc_dst)],check=True)
gc_args = ('memory','migrate-identity','--from',str(gc_src))
gc_plan = cli(gc_prefix,gc_dst,*gc_args)['plan_sha256']
cli(gc_prefix,gc_dst,*gc_args,'--apply','--plan',gc_plan)
copy = start(gc_prefix,gc_dst)['continuation']['capsule_sha256']
cli(gc_prefix,gc_dst,'memory','close','--carry-over')
save(gc_prefix,gc_dst,'new destination goal')
cli(gc_prefix,gc_src,'start','--fresh')
save(gc_prefix,gc_src,'new source goal')
git(gc_dst,'-c','user.name=test','-c','user.email=x@y','commit','--allow-empty','-qm','new commit')
store_before = checkpoint_files(gc_prefix)
retried = cli(gc_prefix,gc_dst,*gc_args,'--apply','--plan',gc_plan)
check('historical_retry_keeps_new_work_at_both_sites',
      retried.get('completed') == 1 and checkpoint_files(gc_prefix) == store_before
      and resumed(start(gc_prefix,gc_src),'new source goal')
      and resumed(start(gc_prefix,gc_dst),'new destination goal'))
before_gc = checkpoint_files(gc_prefix)
gc = cli(gc_prefix,gc_dst,'memory','gc','--dry-run')
check('inventory_retains_the_published_copy', gc.get('result') == 'pass'
      and copy in gc.get('retained_reachable',[]) + gc.get('active_reachable',[])
      and before_gc == checkpoint_files(gc_prefix))
receipts = list((gc_prefix/'workspace-checkpoints'/'relocations'/'v1'/gc_plan[7:]).glob('published-*.json'))
if len(receipts) == 1:
    receipts[0].write_bytes(b'{')
damaged = checkpoint_files(gc_prefix)
gc = cli(gc_prefix,gc_dst,'memory','gc','--dry-run')
check('inventory_preserves_a_damaged_publication_receipt',
      len(receipts) == 1 and gc.get('result') == 'inconclusive' and gc.get('reason') == 'relocation_receipt_invalid'
      and damaged == checkpoint_files(gc_prefix))
# A live clone needs its exact source; an occupied destination cannot steal the old selection.
check('live_clone_requires_source_before_a_plan_can_be_applied',
      cli(prefix, conflict_dst, 'memory', 'migrate-identity').get('reason') == 'relocation_source_required')
check('multiple_live_sources_listed_without_selecting_one',
      cli(prefix, m2c, 'memory', 'migrate-identity').get('reason') == 'workspace_identity_ambiguous')

clone_source = repo('active-source', 'source that survives the move')
(clone_source/'f.txt').write_text('observed for the old evidence')
cli(prefix, clone_source, 'memory', 'save', stdin=json.dumps(dict(objective='original source',
    constraints=[], stage='verified', unresolved=['continue'], next='review',
    evidenceRefs=[dict(locator='f.txt', note='relocation evidence')])))

def evidence_rows(work):
    env = {k:v for k,v in os.environ.items() if not k.startswith('CORD_PLG_')}
    env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix/'home'))
    output = subprocess.run([str(prefix/'bin/cord-plg'), 'start', '--agent'], cwd=work,
                            env=env, text=True, capture_output=True, timeout=90)
    return [line for line in output.stdout.splitlines() if 'relocation evidence' in line]

same_before = evidence_rows(clone_source)
(clone_source/'f.txt').write_text('changed after observation')
changed_before = evidence_rows(clone_source)
(clone_source/'f.txt').write_text('observed for the old evidence')
clone_dst = box / 'active-clone'
subprocess.run(['git', 'clone', '-q', str(clone_source), str(clone_dst)], check=True)
(clone_dst/'f.txt').write_text('changed after observation')
live_plan = preview_from(clone_dst, clone_source)
live_made = apply_plan(clone_dst, clone_source, live_plan.get('plan_sha256', 'sha256:' + '0'*64))
old_save = save(prefix, clone_source, 'old window tried to write')
check('old_live_source_cannot_save_after_explicit_relocation',
      live_made.get('result') == 'pass' and old_save.get('result') == 'failed'
      and 'task_relocated' in json.dumps(old_save) and resumed(start(prefix, clone_dst), 'original source'))
check('reading_the_old_store_keeps_the_original_capsule_after_relocation',
      live_made.get('result') == 'pass' and
      json.loads(capsule_bytes(live_plan['plan']['members'][0]['source_head']))['fields']['objective']['value'] == 'original source')
changed_after = evidence_rows(clone_dst)
(clone_dst/'f.txt').write_text('observed for the old evidence')
same_after = evidence_rows(clone_dst)
git(clone_dst, '-c', 'user.name=test', '-c', 'user.email=test@example.invalid', 'commit', '-qam', 'changed head')
new_head = evidence_rows(clone_dst)
check('relocation_preserves_public_evidence_classification',
      live_made.get('result') == 'pass' and same_before == same_after and changed_before == changed_after
      and any(line.startswith('- fresh:') for line in same_before)
      and any(line.startswith('- stale:') for line in changed_before)
      and new_head and all(not line.startswith('- fresh:') for line in new_head))
# A moved linked worktree shares the registered slot and moves only its default selection.
wbase = repo('linked-base', 'linked move')
link_old = box / 'linked-old'
link_new = box / 'linked-new'
git(wbase, 'worktree', 'add', '-q', '-b', 'linked', str(link_old))
save(prefix, link_old, 'linked default')
shared_id = cli(prefix, link_old, 'start', '--new-task')['work_id']
save(prefix, link_old, 'linked named', shared_id)
git(wbase, 'worktree', 'move', str(link_old), str(link_new))
linked = preview_from(link_new, link_old)
link_made = apply_plan(link_new, link_old, linked.get('plan_sha256', 'sha256:' + '0'*64))
check('moved_linked_worktree_keeps_its_existing_registered_slot',
      link_made.get('result') == 'pass'
      and [m['outcome'] for m in link_made['members']] == ['published', 'shared_slot']
      and resumed(start(prefix, link_new), 'linked default') and resumed(start(prefix, link_new, shared_id), 'linked named'))
# Change the evidence used by the preview without publishing a single member.
proof_src = repo('proof-source', 'locally proved source')
git(proof_src, 'commit', '--allow-empty', '-qm', 'later commit')
save(prefix, proof_src, 'inspect proof')
proof_dst = box / 'proof-destination'
subprocess.run(['git','clone','-q','--no-hardlinks',str(proof_src),str(proof_dst)],check=True)
before_plan = preview_from(proof_dst, proof_src)
proof_id = before_plan.get('plan_sha256', 'sha256:'+'0'*64)
parent_oid = subprocess.check_output(['git','rev-parse','HEAD^'],cwd=proof_dst,text=True).strip()
object_file = proof_dst/'.git/objects'/parent_oid[:2]/parent_oid[2:]
held_object = box/'withheld-parent'
object_file.rename(held_object)
try:
    old_objects = objects(proof_dst)
    failed_preview = preview_from(proof_dst, proof_src)
    failed_apply = apply_plan(proof_dst, proof_src, proof_id)
    check('relocation_preview_and_apply_refuse_a_missing_ancestor_without_fetch',
          failed_preview.get('reason') == failed_apply.get('reason') == 'repository_history_unverifiable'
          and failed_preview.get('retryable') is failed_apply.get('retryable') is True
          and objects(proof_dst) == old_objects)
finally:
    held_object.rename(object_file)
check('restoring_the_ancestor_restores_the_same_relocation_plan',
      before_plan.get('result') == 'preview' and preview_from(proof_dst, proof_src) == before_plan)
save(prefix, proof_src, 'more work at the original location')
refused = apply_plan(proof_dst, proof_src, proof_id)
check('a_source_advance_before_apply_invalidates_the_plan',
      refused.get('reason') == 'relocation_plan_mismatch'
      and resumed(start(prefix,proof_src),'more work at the original location')
      and start(prefix,proof_dst).get('mode') == 'fresh')
new_plan = preview_from(proof_dst,proof_src)
save(prefix, proof_dst,'independent destination work')
refused = apply_plan(proof_dst,proof_src,new_plan.get('plan_sha256','sha256:'+'0'*64))
check('a_destination_save_before_apply_invalidates_the_plan',
      refused.get('reason') == 'relocation_plan_mismatch'
      and resumed(start(prefix,proof_dst),'independent destination work')
      and resumed(start(prefix,proof_src),'more work at the original location'))

# Keep the saved structure, its old-window binding and the original registration root across a move.
promoted = repo('promoted-source', 'registered by the user')
save(prefix, promoted, 'promoted objective')
session = 'relocation-bound-source'
def user_prompt(work, text):
    return cli(prefix, work, 'hook', 'user-prompt', stdin=json.dumps(dict(
        session_id=session, cwd=str(work), hook_event_name='UserPromptSubmit', prompt=text)))

def existing_binding():
    f = prefix / 'hook-state' / (session + '.json')
    return json.loads(f.read_bytes()).get('task_binding') if f.exists() else None

user_prompt(promoted, 'Keep the results sorted.')
bound_before = existing_binding()
prompt_log = prefix / 'sessions' / session / 'events.jsonl'
user_events = [json.loads(line) for line in prompt_log.read_text().splitlines()] if prompt_log.exists() else []
promoted_id = next((e.get('task_id') for e in user_events if e.get('kind') == 'prompt' and e.get('task_id')), None)
cli(prefix, promoted, 'memory', 'save', '--merge', stdin=json.dumps(dict(structure_delta=dict(
    read_revision=0, changes=[dict(kind='requirement', text='Sorted results', quote='Keep the results sorted.')]))))
selected = start(prefix, promoted)['continuation']['capsule_sha256']
reg_args = ['memory', 'register-task', '--workspace', str(promoted), '--work-id', promoted_id or 'work-' + '0' * 32,
            '--expected-capsule', selected]
registration = cli(prefix, promoted, *reg_args, '--dry-run')
registration = cli(prefix, promoted, *reg_args, '--apply-plan', registration.get('plan_sha256', 'sha256:'+'0'*64))
promoted_dest = box / 'promoted destination: registered'
subprocess.run(['git', 'clone', '-q', str(promoted), str(promoted_dest)], check=True)
history_plan = preview_from(promoted_dest, promoted)
move = apply_plan(promoted_dest, promoted, history_plan.get('plan_sha256', 'sha256:'+'0'*64))
def first_instruction(where,sid):
    text = 'Keep the output in order.'
    result = cli(prefix,where,'hook','user-prompt',stdin=json.dumps(dict(
        session_id=sid,cwd=str(where),hook_event_name='UserPromptSubmit',prompt=text)))
    events = [json.loads(line) for line in (prefix/'sessions'/sid/'events.jsonl').read_text().splitlines()]
    return json.dumps(result,ensure_ascii=False), events

old_reply = start(prefix,promoted)
notice, events = first_instruction(promoted,'at-old-address')
check('old_default_names_the_moved_registered_task_without_binding',
      old_reply.get('reason') == 'task_relocated' and old_reply.get('work_id') == promoted_id
      and old_reply.get('destination') == str(promoted_dest) and str(promoted_dest) in notice
      and promoted_id in notice and any(e.get('kind')=='prompt' and e.get('attribution')=='unassigned'
      and not e.get('task_id') for e in events) and not any(e.get('kind')=='task_bound' for e in events))
old_notice, _ = first_instruction(promoted,session)
check('previously_bound_window_gets_the_destination_without_rebinding',
      str(promoted_dest) in old_notice and promoted_id in old_notice and existing_binding()==bound_before)
check('moved_registered_task_remains_selectable_at_destination',
      resumed(start(prefix,promoted_dest,promoted_id),'promoted objective'))
user_prompt(promoted_dest, 'I opened another location.')
check('relocation_does_not_rebind_an_old_window_to_its_destination',
      move.get('result') == 'pass' and bool(bound_before) and existing_binding() == bound_before)
fresh_head = start(prefix, promoted_dest, promoted_id).get('continuation', {}).get('capsule_sha256')
def read_node(digest):
    if not digest:
        return {}
    return json.loads((prefix/'workspace-checkpoints'/digest[7:]/'capsule.json').read_bytes())
prior_structure = read_node(registration.get('capsule_sha256')).get('structure', {})
check('relocated_promoted_task_keeps_structure_and_the_old_write_is_refused',
      registration.get('result') == 'pass' and move.get('result') == 'pass'
      and 'Sorted results' in json.dumps(prior_structure) and read_node(fresh_head).get('structure') == prior_structure
      and 'task_relocated' in json.dumps(save(prefix, promoted, 'cannot replace', promoted_id)))
def continued_save(number):
    env = {k:v for k,v in os.environ.items() if not k.startswith('CORD_PLG_')}
    env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix/'home'), CORD_PLG_TIMING='1')
    p = subprocess.run([str(prefix/'bin/cord-plg'), '--json','--work-id', promoted_id or 'work-'+'0'*32,
                        'memory','save','--merge'], cwd=promoted_dest, env=env, text=True,
                       capture_output=True, input=json.dumps({'stage_note':f'Move check {number}'}), timeout=90)
    traces = [json.loads(line) for line in p.stderr.splitlines() if line.startswith('{"schema":"cord-plg-timing/')]
    return p.returncode == 0, traces[-1].get('counters', {}) if traces else {}
saves = [continued_save(n) for n in range(3)]
check('repeated_saves_after_relocation_of_a_promoted_task_keep_the_generation_fast_path',
      move.get('result') == 'pass' and all(rc for rc, _ in saves)
      and all(c.get('fork_join.generation_roots',0) > 0 and not c.get('fork_join.chain_reads',0)
              and not c.get('fork_join.chain_fallbacks',0) for _,c in saves[-2:]))

legacy = box / 'legacy-prefix'
if legacy.exists():
    w4 = repo('w4', 'four')
    (w4 / 'u.txt').write_text('u')
    git(w4, 'stash', 'push', '-q', '-u', '-m', 'old stash')
    check('legacy_saved_with_stash', save(legacy, w4, 'legacy goal').get('result') == 'pass')
    # The new runtime over the same records.
    shutil.rmtree(legacy / 'bin')
    shutil.copytree(prefix / 'bin', legacy / 'bin')
    shutil.copy(prefix / 'manifest.json', legacy / 'manifest.json')
    check('legacy_identity_kept', resumed(start(legacy, w4), 'legacy goal'))
    git(w4, 'stash', 'drop', '-q')
    check('legacy_stash_change_is_rotation', reason(start(legacy, w4)) == 'workspace_identity_rotated')
    check('legacy_migrates', cli(legacy, w4, 'memory', 'migrate-identity', '--apply').get('result') == 'pass')
    check('legacy_resumes_after_migration', resumed(start(legacy, w4), 'legacy goal'))
    (w4 / 'u2.txt').write_text('u')
    git(w4, 'stash', 'push', '-q', '-u', '-m', 'new stash')
    check('migrated_legacy_ignores_stash', resumed(start(legacy, w4), 'legacy goal'))
else:
    print('# legacy-runtime checks not_run (set PLG_TEST_LEGACY_NATIVE_DIR)')

(box / 'counts').write_text(f'{sum(checks)} {sum(not c for c in checks)}\n')
PY
then
  read ok bad <"$BOX/counts"
else
  bad=1
fi
printf 'summary pass=%s failed=%s\n' "${ok:-0}" "$bad"
[ "$bad" -eq 0 ]
