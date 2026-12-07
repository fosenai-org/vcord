#!/bin/sh
# W3 slice 1 (N1a–N1e): whole-item reads of the selected capsule through the
# installed MCP server, and closing an obligation by the snapshot reference a
# read returned. A reference names one position of one capsule of one task: a
# stale, foreign or mismatched reference refuses the whole save and writes
# nothing; duplicates stay distinct; unknown is not an empty list; a page never
# splits or skips an item; chunks reassemble to the item exactly.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/checkpoint-items.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; BARE="$BOX/bare"; mkdir -p "$PREFIX/home" "$WORK/tests" "$BARE"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=checkpoint-items\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
for d in "$WORK" "$BARE"; do
  git -C "$d" init -q; git -C "$d" config user.email x@y; git -C "$d" config user.name x
  printf 'x\n' >"$d/f"; git -C "$d" add -A; git -C "$d" commit -qm base
done

bad=1
if python3 -B - "$BOX" "$WORK" "$BARE" <<'PY'
import hashlib, json, os, subprocess, sys
from pathlib import Path

box, work, bare = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix / 'home'), CORD_PLG_HOST='claude-code',
           GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
checks = []


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def run(where, args, payload=None, extra=None):
    p = subprocess.run([cli, *args], cwd=where, env=dict(env, **(extra or {})), input=payload, text=True,
                       capture_output=True, timeout=60)
    return p


def hook(where, sub, sid, **payload):
    return run(where, ['hook', sub], json.dumps(dict(session_id=sid, cwd=str(where), **payload)))


def save(where, fields):
    p = run(where, ['--json', 'memory', 'save', '--merge'], json.dumps(fields))
    return json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {}


def mcp(where, name, extra=None, **arguments):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params={'name': name, 'arguments': dict(workspace=str(where), **arguments)})]
    p = run(where, ['mcp'], ''.join(json.dumps(m) + '\n' for m in messages), extra)
    reply = next(json.loads(s) for s in p.stdout.splitlines() if json.loads(s).get('id') == 1)
    result = reply.get('result', {})
    return result.get('structuredContent', {}), result, reply


def refused(reply):
    return 'error' in reply or reply.get('result', {}).get('isError') is True


def size(result):
    # The budget counts the complete tool result as compact UTF-8 JSON.
    return len(json.dumps(result, separators=(',', ':'), ensure_ascii=False).encode())


def text_of(reply):
    return json.dumps(reply, ensure_ascii=False)


def digest(where):
    state, _, _ = mcp(where, 'memory_start')
    for key in ('continuation', 'retained_checkpoint'):
        sha = (state.get(key) or {}).get('capsule_sha256')
        if sha:
            return state, sha
    return state, None


def details(where, sha, **q):
    value, result, reply = mcp(where, 'memory_start', details=dict(capsule_sha256=sha, **q))
    return value, result, reply


# A boundary in the user's words, so the structure has a relation to read.
sid = 'items'
run(work, ['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
said = 'Keep the pager fast. Do not modify tests/ unless I ask.'
hook(work, 'user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=said)
long_goal = '目标' * 450  # 900 characters, about 2.7 KB of UTF-8
saved = save(work, {'objective': long_goal, 'next': 'measure the pager', 'stage': 'set up',
                    'constraints': ['keep the public API'],
                    'unresolved': ['dup obligation', 'keep obligation', 'dup obligation'],
                    'structure_delta': {'read_revision': 0, 'changes': [
                        {'kind': 'boundary', 'text': 'Tests stay unchanged unless the user asks',
                         'quote': 'Do not modify tests/ unless I ask.', 'paths': ['tests/']}]}})
check('fixture_saved', saved.get('result') == 'pass' and saved.get('structure_revision') == 1)
state, sha = digest(work)
task = state.get('work_id')

# N1a/N1b: whole items with snapshot references; duplicates stay distinct.
page, result, reply = details(work, sha, field='unresolved')
items = page.get('items', [])
check('items_read_whole', not refused(reply) and page.get('command') == 'checkpoint_items'
      and [i.get('text') for i in items] == ['dup obligation', 'keep obligation', 'dup obligation']
      and page.get('total') == 3 and page.get('complete') is True and page.get('next_from') is None)
check('references_name_this_snapshot', all(i['ref'] == {'task': task, 'capsule_sha256': sha,
      'field': 'unresolved', 'position': n} for n, i in enumerate(items)))
check('duplicates_distinct_references', items[0]['ref'] != items[2]['ref']
      and items[0]['text_sha256'] == items[2]['text_sha256'])
again, _, _ = details(work, sha, field='unresolved')
check('same_snapshot_same_references', again.get('items') == items)
check('result_within_budget', size(result) <= 4096)

# N1a: structure has a real read; the boundary comes back whole with its source.
page, _, reply = details(work, sha, field='structure')
rel = (page.get('items') or [{}])[0]
check('structure_read_whole', not refused(reply) and rel.get('ref', {}).get('relation_id')
      and rel.get('relation', {}).get('text') == 'Tests stay unchanged unless the user asks'
      and rel.get('relation', {}).get('source', {}).get('quote') == 'Do not modify tests/ unless I ask.')

# N1d: an item larger than the page is named, not split or skipped.
page, _, reply = details(work, sha, field='objective', max_bytes=2048)
blocked = page.get('blocked') or {}
need = blocked.get('needed_bytes') or 0
check('oversize_item_blocks_page', not refused(reply) and page.get('items') == []
      and page.get('next_from') == 0 and page.get('complete') is False and 2048 < need <= 16384)
page, result, reply = details(work, sha, field='objective', max_bytes=need)
check('retry_with_needed_budget_reads_whole', not refused(reply) and page['items'][0]['text'] == long_goal
      and size(result) == need)
# Chunks are transport; joined they equal the item and its digest.
joined, offset, steps, chunk = '', 0, 0, {}
while offset is not None and steps < 50:
    page, _, reply = details(work, sha, field='objective', offset=offset, max_bytes=2048)
    chunk = page.get('chunk') or {}
    joined += chunk.get('text', '')
    offset = chunk.get('next_offset')
    steps += 1
check('chunks_reassemble_exactly', json.loads(joined)['text'] == long_goal and steps > 1 and offset is None
      and chunk.get('item_sha256') == 'sha256:' + hashlib.sha256(joined.encode()).hexdigest())

# N1e: unknown is not an empty list.
save(bare, {'objective': 'bare goal', 'next': 'go'})
_, bare_sha = digest(bare)
page, _, reply = details(bare, bare_sha, field='constraints')
check('unknown_stays_unknown', not refused(reply) and page.get('state') == 'unknown'
      and page.get('total') is None and page.get('complete') is False)

# Installed hosts ask for the compact projection; item pages pass through it.
compact, _, reply = mcp(work, 'memory_start', extra={'CORD_PLG_MCP_DETAIL': 'compact'},
                       details=dict(capsule_sha256=sha, field='unresolved'))
check('compact_host_gets_items', not refused(reply) and compact.get('items') == items)
compact, _, reply = mcp(work, 'memory_start', extra={'CORD_PLG_MCP_DETAIL': 'compact'},
                       details=dict(capsule_sha256=sha, field='stage'))
check('compact_host_gets_stage_detail', not refused(reply) and compact.get('command') == 'checkpoint_detail'
      and isinstance(compact.get('text'), str) and compact.get('text'))

# The byte reader for stage is unchanged.
page, _, reply = details(work, sha, field='stage')
check('stage_byte_reader_unchanged', not refused(reply) and page.get('command') == 'checkpoint_detail')

# N1c: a mismatched text digest refuses the whole save; nothing is written.
wrong = dict(items[1]['ref'], text_sha256=items[0]['text_sha256'])
_, _, reply = mcp(work, 'memory_save', unresolved_done=[{'ref': wrong, 'evidence': {'locator': 'f'}}],
                  stage_note='should not land')
check('mismatched_ref_refused', refused(reply) and 'checkpoint_ref_mismatch' in text_of(reply))
check('mismatch_wrote_nothing', digest(work)[1] == sha)
# A foreign task's reference is refused.
foreign = dict(items[0]['ref'], task='work-0123456789abcdef0123456789abcdef')
_, _, reply = mcp(work, 'memory_save', unresolved_done=[{'ref': foreign, 'evidence': {'locator': 'f'}}])
check('foreign_task_ref_refused', refused(reply) and 'checkpoint_ref_task_mismatch' in text_of(reply))
# Typed hosts must see and be able to construct the reference used below.
msgs=[dict(jsonrpc='2.0',id=0,method='initialize',params={'protocolVersion':'2025-06-18'}),
      dict(jsonrpc='2.0',id=8,method='tools/list')]
lr=run(work,['mcp'],''.join(json.dumps(m)+'\n' for m in msgs))
ls=next(json.loads(x) for x in lr.stdout.splitlines() if json.loads(x).get('id')==8)
sv=next(t for t in ls['result']['tools'] if t['name']=='memory_save')
rs=sv['inputSchema']['properties']['unresolved_done']['items']['properties'].get('ref',{})
check('ref_exposed_in_tool_schema',set(rs.get('required',[])) == {'task','capsule_sha256','field','position'}
      and set(items[2]['ref']) <= set(rs.get('properties',{}))
      and rs['properties']['task']['type'] == ['string','null'])
# Closing the second duplicate by its reference closes that one, not the first.
_, _, reply = mcp(work, 'memory_save', unresolved_done=[{'ref': items[2]['ref'], 'evidence': {'locator': 'f'}}])
_, new_sha = digest(work)
page, _, _ = details(work, new_sha, field='unresolved')
check('ref_closes_exact_item', not refused(reply) and new_sha != sha
      and [i['text'] for i in page.get('items', [])] == ['dup obligation', 'keep obligation'])
# The old reference is now stale: refresh, never re-mapped onto the new list.
_, _, reply = mcp(work, 'memory_save', unresolved_done=[{'ref': items[0]['ref'], 'evidence': {'locator': 'f'}}])
check('stale_ref_refused', refused(reply) and 'checkpoint_ref_stale' in text_of(reply))
check('stale_wrote_nothing', digest(work)[1] == new_sha)
# Evidence is still required.
fresh = page['items'][0]['ref']
_, _, reply = mcp(work, 'memory_save', unresolved_done=[{'ref': fresh}])
check('ref_close_needs_evidence', refused(reply) and digest(work)[1] == new_sha)
# A read against an older capsule is refused (same version only).
_, _, reply = details(work, sha, field='unresolved')
check('old_capsule_read_refused', refused(reply))


# F1: the same current unknown decision survives every read and ordinary save.
prompt='Keep A consistent with f. B must stay fast. C has no resource dependency.'
hook(work,'user-prompt',sid,hook_event_name='UserPromptSubmit',prompt=prompt)
ss=save(work,{'structure_delta':{'read_revision':1,'changes':[
    {'kind':'requirement','text':'A follows f','quote':'Keep A consistent with f.','depends_on':['f']},
    {'kind':'requirement','text':'B stays fast','quote':'B must stay fast.'},
    {'kind':'requirement','text':'C independent','quote':'C has no resource dependency.','depends_on':[]}]}})
check('dependency_fixture_registered',ss.get('result')=='pass')
_,dep_sha=digest(work)
(work/'f').write_text('changed\n')
full,_,_=details(work,dep_sha,field='structure',max_bytes=16384)
by_id={i['relation']['id']:i for i in full['items']}
start,_,_=mcp(work,'memory_start')
check('undeclared_change_matches_start',by_id['r2.2']['dependencies_undeclared']
      and 'effect unknown' in text_of(start))
check('declared_change_preserved',bool(by_id['r2.1']['review']))
check('no_false_unknown_for_boundary_or_empty_dependencies',not by_id['r1.1']['dependencies_undeclared']
      and not by_id['r2.3']['dependencies_undeclared'])
ss=save(work,{'stage':'ordinary save carries existing relations'})
_,dep_sha=digest(work)
full,_,_=details(work,dep_sha,field='structure',max_bytes=16384)
check('ordinary_save_does_not_clear_unknown',ss.get('result')=='pass'
      and next(i for i in full['items'] if i['relation']['id']=='r2.2')['dependencies_undeclared'])
compact,_,_=mcp(work,'memory_start',extra={'CORD_PLG_MCP_DETAIL':'compact'},
               details=dict(capsule_sha256=dep_sha,field='structure',max_bytes=16384))
check('compact_preserves_applicability',compact==full)

# F2: a valid item too large even for MAX_BYTES must retain ALL semantics.
paths=['dep'+str(i)+'x'*180 for i in range(10)]
for name in paths: (work/name).write_text('baseline')
prompt='保持要求'+'界'*490
hook(work,'user-prompt',sid,hook_event_name='UserPromptSubmit',prompt=prompt)
ss=save(work,{'structure_delta':{'read_revision':2,'changes':[
    {'kind':'requirement','text':prompt,'quote':prompt,'depends_on':paths}]}})
check('large_relation_registered',ss.get('result')=='pass')
_,large_sha=digest(work)
for name in paths: (work/name).write_text('changed')
blocked,_,_=details(work,large_sha,field='structure',**{'from':4,'max_bytes':16384})
check('large_relation_requires_chunks',blocked.get('blocked',{}).get('needed_bytes',0)>16384)
joined='';offset=0;first=None;last=None;bounded=True
for _ in range(60):
    page,result,reply=details(work,large_sha,field='structure',**{'from':4,'offset':offset,
        'max_bytes':4096,'observation_sha256':blocked['observation_sha256']})
    if refused(reply): break
    first=first or page;last=page
    bounded=bounded and size(result)<=4096
    joined+=page['chunk']['text'];offset=page['chunk']['next_offset']
    if offset is None: break
whole=json.loads(joined) if offset is None else {}
check('large_chunks_preserve_review_and_source',len(whole.get('review') or [])==10
      and whole.get('relation',{}).get('source',{}).get('quote')==prompt)
check('large_chunk_digest_and_budget',bounded and offset is None and last
      and last['chunk']['encoding']=='json_item'
      and last['chunk']['item_sha256']=='sha256:'+hashlib.sha256(joined.encode()).hexdigest())
# A resource may change while the capsule text stays fixed. Never join observations.
(work/paths[0]).write_text('changed again')
_,_,reply=details(work,large_sha,field='structure',**{'from':4,'offset':first['chunk']['next_offset'],
    'max_bytes':4096,'observation_sha256':first['observation_sha256']})
check('changed_observation_refuses_chunk_continuation',refused(reply) and 'observation changed' in text_of(reply))
_,_,reply=details(work,large_sha,field='structure',**{'from':4,'max_bytes':16384,
    'observation_sha256':blocked['observation_sha256']})
check('changed_observation_refuses_page_continuation',refused(reply) and 'observation changed' in text_of(reply))

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
then bad=0; fi
exit "$bad"
