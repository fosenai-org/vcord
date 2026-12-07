#!/bin/sh
# W3 slice 2 (N2–N5): a first screen that does not fit is chosen by whole
# items under a navigation shell that always stays, and names what it left
# out with the exact read. Each entry accounts for every obligation on its own:
# the command line and hook show the same set, MCP full and compact share
# theirs, and the MCP set may differ from the command line's; an incomplete
# view is returned, not refused; the CLI reads the named items; doctor records
# the view apart from the call.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/first-screen-items.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK/tests"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=first-screen-items\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base

bad=1
if python3 -B - "$BOX" "$WORK" <<'PY'
import json, os, re, subprocess, sys
from pathlib import Path

box, work = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
slot = prefix / 'bin/policies/v0.json'
bundled = json.loads(slot.read_text())
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), HOME=str(prefix / 'home'), CORD_PLG_HOST='claude-code',
           CORD_PLG_HOST_BINDING='a' * 64, GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
checks = []


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def run(args, payload=None, extra=None):
    return subprocess.run([cli, *args], cwd=work, env=dict(env, **(extra or {})), input=payload,
                          text=True, capture_output=True, timeout=60)


def hook(sub, sid, **payload):
    return run(['hook', sub], json.dumps(dict(session_id=sid, cwd=str(work), **payload)))


def save(fields):
    p = run(['--json', 'memory', 'save', '--merge'], json.dumps(fields))
    return json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {}


def mcp(calls, extra=None):
    """One connection, several memory_start calls; returns the results."""
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'})]
    for n, arguments in enumerate(calls, 1):
        messages.append(dict(jsonrpc='2.0', id=n, method='tools/call',
                             params={'name': 'memory_start', 'arguments': dict(workspace=str(work), **arguments)}))
    p = run(['mcp'], ''.join(json.dumps(m) + '\n' for m in messages), extra)
    replies = {r.get('id'): r for r in map(json.loads, p.stdout.splitlines())}
    return [replies[n].get('result', {}) for n in range(1, len(calls) + 1)]


def pack(**changes):
    value = dict(bundled, **changes)
    for key in [k for k, v in changes.items() if v is None]:
        value.pop(key)
    slot.write_text(json.dumps(value))


def agent():
    return run(['start', '--agent']).stdout


def not_shown(text):
    return next((line for line in text.splitlines() if line.startswith('- Not shown within')), None)


def named_positions(text):
    """Obligation positions a screen's Omitted notice names, e.g. `unresolved [0–2, 5]`."""
    found = re.search(r'unresolved \[([^\]]*)\]', not_shown(text) or '')
    positions = []
    for part in found.group(1).split(', ') if found else []:
        first, _, last = part.partition('–')
        positions.extend(range(int(first), int(last or first) + 1))
    return positions


# A small task first: everything fits and nothing is said to be missing.
sid = 'w3s2'
run(['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
said = 'Do not modify tests/ unless I say so, and before any change list the assertions you will touch.'
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=said)
# W5 step 3: the boundary in force is stated on its own (the longer message
# above maps only to a proposal).
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='Do not modify tests/ unless I say so.')
first = save({'objective': 'ship the pager', 'next': 'measure the pager', 'stage': 'set up',
              'constraints': ['keep the public API'], 'unresolved': ['one obligation'],
              'structure_delta': {'read_revision': 0, 'changes': [
                  {'kind': 'boundary', 'quote': 'Do not modify tests/ unless I say so.', 'paths': ['tests/'],
                   'text': 'Tests stay unchanged unless the user says so; before any change, list the assertions to touch ' + 'and keep each one exact ' * 6}]}})
small = agent()
[small_mcp] = mcp([{}])
check('complete_view_has_no_notice', first.get('result') == 'pass' and '## Omitted' not in small
      and '- Continue the user' in small and small_mcp['structuredContent']['agent_view'].get('view_incomplete') is None
      and small_mcp.get('isError') is not True)

# Crowd it: 23 obligations, five constraints, a pending relaxation; then a
# lean pack in the bundled slot, so every shape renders under it.
hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt='You may now change tests/ as needed.')
obligations = ['obligation %02d: keep the receipt digest exact across the retry path' % i for i in range(23)]
crowded = save({'unresolved': obligations,
                'constraints': ['constraint %d: %s' % (i, 'c' * 60) for i in range(5)],
                'structure_delta': {'read_revision': 1, 'changes': [
                    {'op': 'revoke', 'target': 'r1.1', 'quote': 'You may now change tests/ as needed.'}]}})
pack(budget_bytes=3072)
text = agent()
hook_text = run(['start', '--hook'], json.dumps(dict(session_id=sid + '-2', cwd=str(work),
                hook_event_name='SessionStart', source='startup'))).stdout
full, repeat = mcp([{}, {}])
[compact] = mcp([{}], {'CORD_PLG_MCP_DETAIL': 'compact'})
view = full['structuredContent']['agent_view']
incomplete = view.get('view_incomplete') or {}
undelivered = incomplete.get('undelivered') or []
missing = next((u['positions'] for u in undelivered if u['section'] == 'unresolved'), [])
check('crowded_view_whole_items', crowded.get('result') == 'pass' and len(text.encode()) <= 3072
      and '- ship the pager' in text and '- [instruction] measure the pager' in text
      and '## Omitted (over budget)' in text and 'memory_start(details:{field:<field>' in text
      and 'cord-plg --json memory details --field <field>' in text and '- Continue the user' not in text)
def shown_positions(screen):
    return [i for i in range(23) if ('- [%d] %s' % (i, obligations[i])) in screen]


def accounts_for_all(shown, named):
    return bool(named) and sorted(shown + named) == list(range(23)) and not set(shown) & set(named)


shown = shown_positions(text)
mcp_text = view.get('text') or ''
check('every_obligation_shown_or_named', accounts_for_all(shown, named_positions(text))
      and accounts_for_all(shown_positions(hook_text), named_positions(hook_text))
      and accounts_for_all(shown_positions(mcp_text), missing))
boundary = ('list the assertions to touch ' + 'and keep each one exact ' * 6).strip()


def named_relations(screen):
    found = re.search(r'structure (r[0-9.]+(?:, r[0-9.]+)*) \(', not_shown(screen) or '')
    return found.group(1).split(', ') if found else []


# Each entry is judged by its own screen and its own Omitted list.
entries = {'cli': (text, named_relations(text)), 'hook': (hook_text, named_relations(hook_text)),
           'mcp': (mcp_text, next((u['relation_ids'] for u in undelivered if u['section'] == 'structure'), []))}


def per_entry(name, holds):
    failed = [entry for entry, (screen, named) in entries.items() if not holds(screen, named)]
    if failed:
        print('# %s fails for: %s' % (name, ', '.join(failed)), flush=True)
    check(name, not failed)


per_entry('boundary_whole_or_named', lambda screen, named: (boundary in screen) != ('r1.1' in named)
          and not re.search(r'list the assertions to touch(?! and keep)', screen.replace(boundary, '')))
per_entry('pending_relaxation_not_lifted', lambda screen, named:
          ('the agent proposes lifting it' in screen or 'r1.1' in named) and 'Recently revoked' not in screen)
compact_set = [u for u in (compact['structuredContent'].get('view_incomplete') or {}).get('undelivered', [])
               if u['section'] != 'summary']
check('entry_shapes_share_their_set', not_shown(text) is not None and not_shown(text) == not_shown(hook_text)
      and [u for u in undelivered if u['section'] != 'summary'] == compact_set
      and named_positions(mcp_text) == missing)
check('degraded_is_not_error', full.get('isError') is not True and full['content'][0]['text'] == mcp_text
      and len(mcp_text.encode()) <= 3072 and view.get('selection') == 'whole_items')
check('unchanged_repeat_keeps_incompleteness',
      repeat['structuredContent'].get('view_unchanged') is not None
      and (repeat['structuredContent']['agent_view'].get('view_incomplete') or {}).get('undelivered') == undelivered
      and 'still holds' in repeat['content'][0]['text'])

# The CLI reads the named items through the same reader.
sha = full['structuredContent']['continuation']['capsule_sha256']
read = run(['--json', 'memory', 'details', '--field', 'unresolved', '--capsule', sha, '--from', str(missing[0])])
page = json.loads(read.stdout or '{}')
check('cli_details_reads_named_items', read.returncode == 0 and page.get('command') == 'checkpoint_items'
      and page['items'][0]['ref']['position'] == missing[0]
      and page['items'][0]['text'] == obligations[missing[0]])

# Doctor: the call was returned; the view was degraded; two separate rows.
rows = [json.loads(line) for line in (prefix / 'ledger/projections.jsonl').read_text().splitlines()]
seen = {(r.get('capability'), r.get('detail')) for r in rows if r.get('kind') == 'host_capability_observation'}
check('doctor_records_view_apart', ('tools', 'mcp_tool_returned') in seen and ('first_screen', 'view_degraded') in seen
      and ('first_screen', 'view_complete') in seen and ('tools', 'mcp_tool_refused') not in seen)

# A pack without `selection` keeps its reading: the compact view refuses.
pack(budget_bytes=3072, selection=None)
[legacy] = mcp([{}])
check('v0_pack_keeps_refusal', legacy.get('isError') is True
      and legacy['structuredContent']['agent_view'].get('reason_class') == 'projection_budget_exceeded')
pack()

# F1: execute the advertised MCP template for every legacy byte field. The
# first read omits a cursor; subsequent byte pages use next_offset, not from.
pack(budget_bytes=3072)
[initial] = mcp([{}])
initial_view = initial['structuredContent']['agent_view']
sha = initial['structuredContent']['continuation']['capsule_sha256']
read_template = initial_view['view_incomplete']['read']['mcp']
byte_ok = 'from:' not in read_template and 'offset:' not in read_template
for field in ['stage', 'summary', 'evidenceRefs']:
    args = {'details': {'field': field, 'capsule_sha256': sha}}
    [reply] = mcp([args])
    [compact_reply] = mcp([args], {'CORD_PLG_MCP_DETAIL': 'compact'})
    page = reply.get('structuredContent', {})
    byte_ok = byte_ok and reply.get('isError') is not True and page.get('command') == 'checkpoint_detail'
    byte_ok = byte_ok and compact_reply.get('structuredContent') == page
check('advertised_mcp_byte_reads_full_compact', byte_ok)

# F2: default and explicit tasks coexist; details reads the selected capsule,
# including complete derived sections, rather than falling back to raw start.
created = json.loads(run(['--json', 'start', '--new-task']).stdout)
wid = created['work_id']
explicit_save = run(['--json', 'memory', 'save', '--merge', '--work-id', wid], json.dumps({
    'objective': 'EXPLICIT target', 'next': 'EXPLICIT continuation', 'stage': 'EXPLICIT progress',
    'unresolved': obligations, 'constraints': ['keep API']}))
check('context_explicit_fixture', json.loads(explicit_save.stdout).get('result') == 'pass')
[chosen] = mcp([{'work_id': wid}])
explicit_sha = chosen['structuredContent']['continuation']['capsule_sha256']
view = chosen['structuredContent']['agent_view']
missing_context = [u['section'] for u in view['view_incomplete']['undelivered'] if u['field'] == 'context']
query = {'field': 'context', 'capsule_sha256': explicit_sha, 'max_bytes': 2048}
[page_reply] = mcp([{'work_id': wid, 'details': query}])
page = page_reply['structuredContent']
first_page = dict(page)
parts = []; offsets = []; pages_ok = True
for _ in range(64):
    pages_ok = pages_ok and page['capsule_sha256'] == explicit_sha and page['work_id'] == wid
    pages_ok = pages_ok and page['observation_sha256'] == first_page['observation_sha256']
    pages_ok = pages_ok and len(json.dumps(page_reply, separators=(',', ':'), ensure_ascii=False).encode()) <= 2048
    parts.append(page['text']); offsets.append(page['offset'])
    if page['next_offset'] is None:
        break
    query.update(offset=page['next_offset'], observation_sha256=page['observation_sha256'])
    [page_reply] = mcp([{'work_id': wid, 'details': query}])
    page = page_reply['structuredContent']
else:
    pages_ok = False
import hashlib, shlex
assembled = ''.join(parts)
context = json.loads(assembled)
check('context_pages_complete_and_bound', pages_ok and len(parts) > 1
      and offsets == sorted(set(offsets)) and page['next_offset'] is None
      and 'sha256:' + hashlib.sha256(assembled.encode()).hexdigest() == page['sha256'])
check('omitted_derived_sections_really_read', missing_context and all(k in context for k in missing_context)
      and '- dirty_files:' in context['facts'] and 'EXPLICIT target' in context['decision']
      and 'memory_start(history:' in context['history'])

# Execute the CLI command from this explicit task's notice, not a substitute
# handwritten start command. It shares the MCP reader and the same observation.
command = view['view_incomplete']['read']['cli'].replace('<field>', 'context').replace('<n>', '0')
cli_page = run(shlex.split(command)[1:])
cli_json = json.loads(cli_page.stdout)
check('advertised_cli_context_keeps_explicit_task', cli_page.returncode == 0
      and cli_json['work_id'] == wid and cli_json['text'] == assembled[:len(cli_json['text'])]
      and cli_json['observation_sha256'] == first_page['observation_sha256'])
[compact_page] = mcp([{'work_id': wid, 'details': {'field': 'context', 'capsule_sha256': explicit_sha, 'max_bytes': 2048}}],
                     {'CORD_PLG_MCP_DETAIL': 'compact'})
check('context_full_compact_equal', compact_page['structuredContent'] == first_page)
[wrong_task] = mcp([{'details': {'field': 'context', 'capsule_sha256': explicit_sha}}])
check('context_other_task_refused', wrong_task.get('isError') is True)

# No accidental mixed observation: reads alone stay stable; a file change
# without saving keeps the capsule but changes context. Resuming refuses.
resume = {'field': 'context', 'capsule_sha256': explicit_sha, 'offset': first_page['next_offset'], 'max_bytes': 2048}
[missing_observation] = mcp([{'work_id': wid, 'details': resume}])
check('context_continuation_requires_observation', missing_observation.get('isError') is True)
(work / 'f').write_text('changed after the first page\n')
resume['observation_sha256'] = first_page['observation_sha256']
[changed_observation] = mcp([{'work_id': wid, 'details': resume}])
check('context_changed_observation_refused', changed_observation.get('isError') is True
      and 'observation changed' in changed_observation['structuredContent'].get('reason', ''))
[fresh_context] = mcp([{'work_id': wid, 'details': {'field': 'context', 'capsule_sha256': explicit_sha, 'max_bytes': 16384}}])
fresh_page = fresh_context['structuredContent']
check('context_refresh_reads_current_facts', fresh_page.get('result') == 'pass'
      and fresh_page['observation_sha256'] != first_page['observation_sha256']
      and '- dirty_files: 1' in json.loads(fresh_page['text'])['facts'])
run(['--json', 'memory', 'save', '--merge', '--work-id', wid], json.dumps({'stage': 'new snapshot'}))
[old_capsule] = mcp([{'work_id': wid, 'details': {'field': 'context', 'capsule_sha256': explicit_sha}}])
check('context_changed_capsule_refused', old_capsule.get('isError') is True)
pack()

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
then bad=0; fi
exit "$bad"
