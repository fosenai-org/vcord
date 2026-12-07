#!/bin/sh
# W3 slice 3a: mechanical cuts that lose nothing. The decision frame's
# unlinked-instruction line keeps its prompt count and names an exact read
# (`history --unlinked`, the same classification over the same window) instead
# of listing every prompt's session; constant or repeated lines leave the
# reading view; the Omitted notice gives a first read and a continue form that
# run verbatim; the structure hint points at the details reader.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/first-screen-3a.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=first-screen-3a\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base

bad=1
if python3 -B - "$BOX" "$WORK" <<'PY'
import hashlib, json, os, re, shlex, subprocess, sys
from collections import Counter
from pathlib import Path

box, work = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
slot = prefix / 'bin/policies/v0.json'
bundled = json.loads(slot.read_text())
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix / 'home'), CORD_PLG_HOST='claude-code',
           GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
checks = []


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def run(args, payload=None):
    return subprocess.run([cli, *args], cwd=work, env=env, input=payload, text=True,
                          capture_output=True, timeout=90)


def js(args, payload=None):
    p = run(args, payload)
    return json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {'_rc': p.returncode, '_err': p.stderr}


def hook(sub, sid, **payload):
    return run(['hook', sub], json.dumps(dict(session_id=sid, cwd=str(work), **payload)))


def mcp(calls, extra=None, include_workspace=True):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'})]
    for n, (name, arguments) in enumerate(calls, 1):
        messages.append(dict(jsonrpc='2.0', id=n, method='tools/call',
                             params={'name': name, 'arguments': dict(workspace=str(work), **arguments) if include_workspace else arguments}))
    p = subprocess.run([cli, 'mcp'], cwd=work, env=dict(env, **(extra or {})), timeout=120, text=True,
                       input=''.join(json.dumps(m) + '\n' for m in messages), capture_output=True)
    replies = {r.get('id'): r for r in map(json.loads, p.stdout.splitlines())}
    return [replies[n].get('result', {}) for n in range(1, len(calls) + 1)]


def start_mcp(**args):
    return mcp([('memory_start', args)])[0]


# Two sessions: one with many prompts, one with a few. Same text in both
# sessions makes two distinct (session, sha) identities.
save = js(['--json', 'memory', 'save', '--merge'], json.dumps({'objective': 'ship 3a', 'next': 'cut repeated lines',
                                                             'stage': 'fixture', 'unresolved': ['seed obligation']}))
check('fixture_saved', save.get('result') == 'pass')
for sid, n in (('s-many', 22), ('s-few', 4)):
    run(['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
    for i in range(n):
        hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=f'instruction {i:02d} from {sid}' if i else 'same text in two sessions')
save = js(['--json', 'memory', 'save', '--merge'], json.dumps({'stage_note': 'after prompts'}))


def report_unlinked():
    r = js(['--json', 'memory', 'report'])
    u = r.get('result_part', {}).get('instructions_without_source_link', {})
    return u, {(i['session'], i['sha256']) for i in u.get('items', [])}


def history_unlinked(last, extra=(), work_id=None, via_mcp=False):
    entries, chunks, cursor = [], {}, None
    for _ in range(200):
        if via_mcp:
            query = {'kind': 'prompt', 'unlinked': True, 'last': last, 'max_bytes': 2048}
            if cursor:
                query['cursor'] = cursor
            args = {'history': query}
            if work_id:
                args['work_id'] = work_id
            page = mcp([('memory_start', args)])[0]['structuredContent']
        else:
            args = ['--json', *(['--work-id', work_id] if work_id else []),
                    'memory', 'history', '--kind', 'prompt', '--unlinked', '--last', str(last), *extra]
            if cursor:
                args += ['--cursor', cursor]
            page = js(args)
        assert page.get('result') == 'pass', page
        entries += page.get('entries', [])
        for fragment in page.get('fragments', []):
            if fragment['collection'] != 'entries':
                continue
            key = fragment['record']
            previous = chunks.get(key, '')
            assert len(previous.encode()) == fragment['offset'], fragment
            chunks[key] = previous + fragment['data']
            if len(chunks[key].encode()) == fragment['total_bytes']:
                assert hashlib.sha256(chunks[key].encode()).hexdigest() == fragment['sha256']
                entries.append(json.loads(chunks.pop(key)))
        cursor = page['page']['next_cursor']
        if not cursor:
            assert not chunks, chunks
            return page, entries
    raise AssertionError('history did not finish within the fixture page bound')


def identities(entries):
    return Counter((e['session'], e['sha256']) for e in entries)


u, unlinked = report_unlinked()
total, count = u.get('total'), u.get('count')
check('prompt_count_is_per_prompt', total == 26 + 0 and count == total and len(unlinked) == count)
page, entries = history_unlinked(count)
got = {(e['session'], e['sha256']) for e in entries}
check('history_unlinked_recovers_exact_set', page.get('matched') == count and got == unlinked
      and all(e['kind'] == 'prompt' for e in entries))
default = js(['--json', 'memory', 'history', '--kind', 'prompt', '--unlinked'])
check('default_last_is_not_the_whole_set', default.get('matched') == count
      and default['page']['selected']['entries'] == 20 < count)
refused = run(['--json', 'memory', 'history', '--kind', 'save', '--unlinked'])
check('unlinked_requires_prompt', refused.returncode != 0 and 'unlinked requires kind prompt' in refused.stdout + refused.stderr)
[mcp_page] = mcp([('memory_start', {'history': {'kind': 'prompt', 'unlinked': True, 'last': count, 'max_bytes': 16384}})])
mcp_entries = mcp_page['structuredContent'].get('entries', [])
check('mcp_history_unlinked_same_set', mcp_page['structuredContent'].get('matched') == count
      and {(e['session'], e['sha256']) for e in mcp_entries} <= unlinked)

# Link one prompt of the many-prompt session: only that identity leaves.
target = next(e for e in entries if e['session'].endswith('s-many') or 's-many' in e['session'])
linked = js(['--json', 'memory', 'save', '--merge'], json.dumps({'unresolved_add': [
    {'text': 'linked obligation', 'source': {'kind': 'prompt', 'session': target['session'], 'sha256': target['sha256']}}]}))
u2, unlinked2 = report_unlinked()
page2, entries2 = history_unlinked(u2.get('count'))
check('linking_one_moves_only_that_identity', linked.get('result') == 'pass' and u2.get('count') == count - 1
      and unlinked - unlinked2 == {(target['session'], target['sha256'])}
      and page2.get('matched') == u2['count']
      and identities(entries2) == identities(u2['items']))

# Link the newest, middle and then oldest remaining prompt, so last:N cannot
# accidentally hide a broken filter. A changed membership invalidates old pages.
for label in ('newest', 'middle', 'oldest'):
    before, remaining = history_unlinked(100, ('--max-bytes', '16384'))
    target = remaining[{'newest': -1, 'middle': len(remaining) // 2, 'oldest': 0}[label]]
    first = js(['--json', 'memory', 'history', '--kind', 'prompt', '--unlinked', '--last', '100', '--max-bytes', '2048'])
    cursor = first['page']['next_cursor']
    assert cursor
    if label == 'newest':
        wrong_filter = run(['--json', 'memory', 'history', '--kind', 'prompt', '--last', '100', '--max-bytes', '2048', '--cursor', cursor])
        check('unlinked_cursor_rejects_other_filter', wrong_filter.returncode != 0)
    linked = js(['--json', 'memory', 'save', '--merge'], json.dumps({'unresolved_add': [
        {'text': f'linked {label} obligation', 'source': {'kind': 'prompt', 'session': target['session'], 'sha256': target['sha256']}}]}))
    expected, _ = report_unlinked()
    page, actual = history_unlinked(expected['count'], ('--max-bytes', '16384'))
    check(f'link_{label}_keeps_exact_count_and_multiset', linked.get('result') == 'pass'
          and page['matched'] == expected['count'] and identities(actual) == identities(expected['items'])
          and expected['count'] == before['matched'] - 1)
    stale = run(['--json', 'memory', 'history', '--kind', 'prompt', '--unlinked', '--last', '100', '--max-bytes', '2048', '--cursor', cursor])
    check(f'link_{label}_invalidates_old_page', stale.returncode != 0 and 'snapshot' in stale.stdout + stale.stderr)
expected, _ = report_unlinked()
page, actual = history_unlinked(expected['count'], via_mcp=True)
check('mcp_unlinked_pages_keep_exact_multiset', page['matched'] == expected['count']
      and identities(actual) == identities(expected['items']))
# The frame must describe the current classification, after all three links.
frame_count = expected['count']

# The frame line: bounded, prompt count kept, exact read named; same via context.
slot.write_text(json.dumps(dict(bundled, budget_bytes=2048)))
view = start_mcp()['structuredContent']
sha = view['continuation']['capsule_sha256']
ctx = mcp([('memory_start', {'details': {'field': 'context', 'capsule_sha256': sha, 'max_bytes': 16384}})])[0]['structuredContent']
decision = json.loads(ctx['text'])['decision']
line = next(l for l in decision.splitlines() if l.startswith('- instructions with no source link'))
check('frame_line_bounded_with_read', f"{frame_count} of {total} prompts" in line and 'sessions #' not in line
      and f"history:{{kind:prompt,unlinked:true,last:{frame_count}}}" in line
      and f"memory history --kind prompt --unlinked --last {frame_count}" in line and len(line.encode()) < 600)

# U14: execute the published first read and continue forms verbatim.
text = view['agent_view']['text']
notice = view['agent_view']['view_incomplete']
named = next(u for u in notice['undelivered'] if u['section'] in ('unresolved', 'constraints')) \
    if any(u['section'] in ('unresolved', 'constraints') for u in notice['undelivered']) else None
first_read = notice['read']['cli']
check('first_read_has_no_cursor_placeholder', '<n>' not in first_read and '--from <n>' not in text
      and '- Continue: items from:<next_from> (CLI --from)' in text and '(CLI --observation)' in text)
p = run(shlex.split(first_read.replace('<field>', 'context') + ' --max-bytes 2048')[1:])
first = json.loads(p.stdout or '{}')
pages = [first.get('text', '')]
cur = first
for _ in range(20):
    if cur.get('next_offset') is None:
        break
    p = run(shlex.split(first_read.replace('<field>', 'context') + f" --from {cur['next_offset']} --observation {first['observation_sha256']} --max-bytes 2048")[1:])
    cur = json.loads(p.stdout or '{}')
    pages.append(cur.get('text', ''))
check('cli_context_first_and_continue_verbatim', p.returncode == 0 and len(pages) > 1
      and json.loads(''.join(pages)).keys() == json.loads(ctx['text']).keys())

# U5/U2 in four shapes; nothing else in the header disappears.
agent = run(['start', '--agent']).stdout
hook_text = run(['start', '--hook'], json.dumps(dict(session_id='s-shape', cwd=str(work), hook_event_name='SessionStart', source='startup'))).stdout
compact = mcp([('memory_start', {})], {'CORD_PLG_MCP_DETAIL': 'compact'})[0]['structuredContent']['view']
full = view['agent_view']['text']
check('call_id_not_run_hidden_four_shapes', all('call_id: not_run' not in t for t in (agent, hook_text, compact, full))
      and view['continuation'].get('call_id') == 'not_run')
check('short_digest_once_four_shapes', all(t.count(sha[:19]) >= 1 and '· capsule sha256:' not in t for t in (agent, compact, full))
      and all('- next: declared in this save · saved' in t or '- next: inherited' in t for t in (agent, compact, full)))

# U16: a structure larger than the hint budget names the details read.
said = 'Keep these: ' + '; '.join(f'rule {i} must hold for every release candidate and its receipts' for i in range(14))
hook('user-prompt', 's-few', hook_event_name='UserPromptSubmit', prompt=said)
rels = [{'kind': 'requirement', 'quote': 'Keep these', 'text': f'rule {i} must hold for every release candidate and its receipts, ' + 'x' * 60}
        for i in range(14)]
js(['--json', 'memory', 'save', '--merge'], json.dumps({'structure_delta': {'read_revision': 0, 'changes': rels}}))
hint = hook('user-prompt', 's-few', hook_event_name='UserPromptSubmit', prompt='continue').stdout
sha2 = start_mcp()['structuredContent']['continuation']['capsule_sha256']
whole = mcp([('memory_start', {'details': {'field': 'structure', 'capsule_sha256': sha2, 'max_bytes': 16384}})])[0]['structuredContent']
check('structure_hint_names_details_read', 'details:{field:structure' in hint and 'structuredContent' not in hint
      and whole.get('command') == 'checkpoint_items' and whole.get('total', 0) >= 14)

# Conflicting query shapes refuse instead of returning a different successful query.
for kind in ([], ['--kind', 'prompt']):
    refusal = run(['--json', 'memory', 'history', '--relation', 'r1.1', '--unlinked', *kind])
    check('cli_relation_unlinked_refused' + ('_with_kind' if kind else ''),
          refusal.returncode != 0 and '--relation cannot combine' in refusal.stdout + refusal.stderr)
for detail in ('full', 'compact'):
    reply = mcp([('memory_start', {'history': {'relation': 'r1.1', 'unlinked': True}})],
                {'CORD_PLG_MCP_DETAIL': detail})[0]
    check(f'mcp_{detail}_relation_unlinked_refused', reply.get('isError') is True
          and '--relation cannot combine' in json.dumps(reply))
relation = js(['--json', 'memory', 'history', '--relation', 'r1.1'])
check('relation_alone_keeps_history', relation.get('result') == 'pass' and relation.get('relation') == 'r1.1')

# Explicit task hints must carry the actual storage selection in both languages.
# Restore the production start budget: the 2 KiB paging probe above can refuse
# a full start, which must not establish a connection binding.
slot.write_text(json.dumps(bundled))
wid = js(['--json', 'start', '--new-task'])['work_id']
saved = js(['--json', '--work-id', wid, 'memory', 'save', '--merge'], json.dumps({'objective': 'independent explicit task', 'next': 'read structure', 'stage': 'probe'}))
assert saved.get('result') == 'pass', saved
run(['start', '--hook'], json.dumps(dict(session_id='s-explicit', work_id=wid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
hook('user-prompt', 's-explicit', work_id=wid, hook_event_name='UserPromptSubmit', prompt=said)
saved = js(['--json', '--work-id', wid, 'memory', 'save', '--merge'], json.dumps({'structure_delta': {'read_revision': 0, 'changes': rels}}))
assert saved.get('result') == 'pass', saved
for language, prompt in [('en', 'continue explicit'), ('zh', '继续这项任务')]:
    sid = 'explicit-' + language
    run(['start', '--hook'], json.dumps(dict(session_id=sid, work_id=wid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
    hint = hook('user-prompt', sid, work_id=wid, hook_event_name='UserPromptSubmit', prompt=prompt).stdout
    view = start_mcp(work_id=wid)['structuredContent']
    digest = view['continuation']['capsule_sha256']
    command = re.search(r'cord-plg --json --work-id work-[a-f0-9]+ memory details --field structure --capsule <[^>]+>', hint)
    assert command, hint
    reply = run(shlex.split(re.sub(r'<[^>]+>', digest, command.group(0)))[1:])
    value = json.loads(reply.stdout)
    check(f'{language}_explicit_hint_cli_runs_verbatim', reply.returncode == 0
          and value.get('work_id') == wid and value.get('total') == len(rels))
    context = json.loads(hint)['hookSpecificOutput']['additionalContext']
    check(f'{language}_hint_start_and_details_name_same_task',
          f'memory_start({{work_id:{json.dumps(wid)}}})' in context
          and f'memory_start(work_id:{json.dumps(wid)},details:' in context)
    details = {'field': 'structure', 'capsule_sha256': digest, 'max_bytes': 16384}
    unbound = mcp([('memory_start', {'work_id': wid, 'details': details})])[0]
    # A preview with an explicit workspace is an independent selection; only an
    # omitted workspace/id consumes the connection's existing binding.
    bound_replies = mcp([('memory_start', {'work_id': wid}), ('memory_start', {'details': details})], include_workspace=False)
    assert not bound_replies[0].get('isError'), bound_replies[0]
    bound = bound_replies[1]
    check(f'{language}_unbound_and_bound_mcp_read_same_task',
          all(r.get('structuredContent', {}).get('work_id') == wid and not r.get('isError') for r in (unbound, bound)))
    wrong = run(['--json', 'memory', 'details', '--field', 'structure', '--capsule', digest])
    check(f'{language}_missing_task_does_not_cross_read', wrong.returncode != 0)
# Same source text in another task remains separate, and a same-session duplicate
# is counted per prompt (not deduplicated by the test's set comparison).
hook('user-prompt', 's-explicit', work_id=wid, hook_event_name='UserPromptSubmit', prompt=said)
report = js(['--json', '--work-id', wid, 'memory', 'report'])['result_part']['instructions_without_source_link']
page, actual = history_unlinked(report['count'], ('--max-bytes', '2048'), work_id=wid)
check('explicit_unlinked_task_isolation_and_duplicates',
      page['matched'] == report['count'] and identities(actual) == identities(report['items'])
      and max(identities(actual).values()) == 2 and all(e['session'].startswith(('s-explicit', 'explicit-')) for e in actual))
foreign = js(['--json', 'memory', 'report'])['result_part']['instructions_without_source_link']
check('default_unlinked_excludes_explicit_prompts', all(not e['session'].startswith(('s-explicit', 'explicit-')) for e in foreign['items']))

slot.write_text(json.dumps(bundled))
print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
then bad=0; fi
exit "$bad"
