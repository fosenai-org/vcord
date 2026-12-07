#!/bin/sh
# W3 slice 3b (Owner 2026-10-31): the decision summary is chosen after the
# structure and before obligations. It comes from the same frame facts field by
# field; the complete frame stays the `field=context` read; a recorded command
# with a newline shows on one line; a v0 pack keeps the complete frame.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/first-screen-3b.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=first-screen-3b\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base

bad=1
if python3 -B - "$BOX" "$WORK" <<'PY'
import json, os, shlex, subprocess, sys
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
    return json.loads(p.stdout.strip().splitlines()[-1]) if p.stdout.strip() else {}


def mcp(calls, extra=None):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion': '2025-06-18'})]
    for n, (name, arguments) in enumerate(calls, 1):
        messages.append(dict(jsonrpc='2.0', id=n, method='tools/call',
                             params={'name': name, 'arguments': dict(workspace=str(work), **arguments)}))
    p = subprocess.run([cli, 'mcp'], cwd=work, env=dict(env, **(extra or {})), timeout=180, text=True,
                       input=''.join(json.dumps(m) + '\n' for m in messages), capture_output=True)
    replies = {r.get('id'): r for r in map(json.loads, p.stdout.splitlines())}
    return [replies[n].get('result', {}) for n in range(1, len(calls) + 1)]


def context_pages(sha, via_cli=False):
    parts, query = [], {'field': 'context', 'capsule_sha256': sha, 'max_bytes': 2048}
    for _ in range(40):
        if via_cli:
            args = ['--json', 'memory', 'details', '--field', 'context', '--capsule', sha, '--max-bytes', '2048']
            if 'offset' in query:
                args += ['--from', str(query['offset']), '--observation', query['observation_sha256']]
            page = js(args)
        else:
            [r] = mcp([('memory_start', {'details': query})])
            page = r.get('structuredContent', {})
        parts.append(page.get('text', ''))
        if page.get('next_offset') is None:
            return json.loads(''.join(parts)), len(parts)
        query.update(offset=page['next_offset'], observation_sha256=page['observation_sha256'])
    return {}, 0


# Fixture: obligations, constraints, a failed check whose command has a
# newline, then an edit after it — the frame has samples to leave out.
saved = js(['--json', 'memory', 'save', '--merge'], json.dumps({
    'objective': 'ship the pager', 'next': 'measure the pager', 'stage': 'fixture',
    'constraints': [f'constraint {i}: keep the public API stable across the release' for i in range(6)],
    'unresolved': [f'obligation {i:02d}: keep the receipt digest exact across the retry path' for i in range(18)]}))
# A host session observes a failing test command written on two lines; the
# next save attributes the session to this task.
sid = 'w3s3b'
run(['start', '--hook'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup')))
command = "python3 -m pytest -q tests/test_pager.py\n# rerun after the fix"
run(['hook', 'post-tool'], json.dumps(dict(session_id=sid, cwd=str(work), hook_event_name='PostToolUse', tool_name='Bash',
    tool_use_id='t1', tool_input={'command': command},
    tool_response={'stdout': 'F\n========== 1 failed in 0.02s ==========\n', 'stderr': '', 'exit_code': 1})))
after = js(['--json', 'memory', 'save', '--merge'], json.dumps({'stage_note': 'checked'}))
check('fixture_ready', saved.get('result') == 'pass' and after.get('result') == 'pass')

# Complete view first: everything fits, the summary is shown, the frame is not.
[whole] = mcp([('memory_start', {})])
text = whole['structuredContent']['agent_view']['text']
sha = whole['structuredContent']['continuation']['capsule_sha256']
check('summary_on_first_screen', '## Decision summary (complete frame: details field=context)' in text
      and '## Decision frame' not in text and '- objective: ship' not in text.split('## Decision summary')[1].split('\n## ')[0])
summary = text.split('## Decision summary')[1].split('\n#')[0]
check('summary_keeps_states', '(with evidence' in summary and 'edit(s) after it' in summary
      and '(relations in force + constraints + open obligations)' in summary and 'obligation 00' not in summary)
check('summary_command_not_shown', 'pytest' not in summary and '- last verification: fail · ' in summary)

# The context read returns the complete frame over MCP and the CLI, page by page.
ctx, pages = context_pages(sha)
cli_ctx, cli_pages = context_pages(sha, via_cli=True)
frame = ctx.get('decision', '')
check('context_returns_complete_frame', pages > 1 and '## Decision frame' in frame
      and '- objective: ship the pager' in frame and 'obligation 00' in frame and cli_ctx == ctx)
line = next((l for l in frame.splitlines() if l.startswith('- last verification:')), '')
check('multiline_command_one_line', 'pytest -q tests/test_pager.py\\n# rerun' in line and line.endswith('edit(s) after it'))
check('summary_from_same_facts', all(
    any(f.startswith(s.split(' (')[0].split(' · ')[0]) for f in frame.splitlines())
    for s in summary.splitlines() if s.startswith('- ')))

# Under a lean budget the summary is whole or named; obligations keep order.
lean = []
for budget in (2048, 3072, 4096, 5120):
    slot.write_text(json.dumps(dict(bundled, budget_bytes=budget)))
    [r] = mcp([('memory_start', {})])
    view = r['structuredContent']['agent_view']
    t = view['text'] or ''
    # A shell that cannot fit is refused outright (projection_budget_exceeded),
    # never cut; that is a valid outcome of a lean budget.
    if view['text'] is None:
        ok = view.get('reason_class') == 'projection_budget_exceeded' and r.get('isError') is True
        print(f'# budget {budget}: refused ({view.get("reason_class")}), ok {ok}')
        lean.append(ok)
        continue
    und = (view.get('view_incomplete') or {}).get('undelivered', [])
    named = any(u['section'] == 'decision' for u in und)
    shown = '## Decision summary' in t
    missing = next((u['positions'] for u in und if u['section'] == 'unresolved'), [])
    shown_obl = [i for i in range(18) if f'- [{i}] obligation {i:02d}:' in t]
    [c] = mcp([('memory_start', {})], {'CORD_PLG_MCP_DETAIL': 'compact'})
    cset = [u for u in (c['structuredContent'].get('view_incomplete') or {}).get('undelivered', []) if u['section'] != 'summary']
    ok = (shown != named and len(t.encode()) <= budget
          and shown_obl == list(range(len(shown_obl))) and sorted(shown_obl + missing) == list(range(18))
          and [u for u in und if u['section'] != 'summary'] == cset)
    print(f'# budget {budget}: decision {"shown" if shown else "named" if named else "absent"}, obligations shown {len(shown_obl)}/18, ok {ok}')
    lean.append(ok)
check('lean_budgets_decision_whole_or_named', all(lean))

# A v0 pack (no selection) keeps the complete frame on the first screen.
legacy = dict(bundled, budget_bytes=65536)
legacy.pop('selection')
slot.write_text(json.dumps(legacy))
[old] = mcp([('memory_start', {})])
check('v0_pack_keeps_complete_frame', '## Decision frame' in (old['structuredContent']['agent_view']['text'] or '')
      and '## Decision summary' not in (old['structuredContent']['agent_view']['text'] or ''))
slot.write_text(json.dumps(bundled))

print(f'summary pass={sum(checks)} failed={len(checks) - sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
then bad=0; fi
exit "$bad"
