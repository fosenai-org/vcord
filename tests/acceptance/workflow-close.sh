#!/bin/sh
# Actual native CLI: local verification is not permission to bypass a workflow.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${WF_CLOSE_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/workflow-close.XXXXXX")}
[ -n "${WF_CLOSE_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX/prefix/home"
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=workflow-close\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
test -x "$PREFIX/bin/cord-plg-native"
export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_VERIFY_TIERS=0
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset CORD_PLG_POLICY CORD_PLG_MCP_TOOLS CORD_PLG_MCP_START_BUNDLE
python3 - "$BOX" "$PREFIX/bin/cord-plg" <<'PY'
import json, os, subprocess, sys
from pathlib import Path
from urllib.parse import unquote, urlparse

box, cli = Path(sys.argv[1]), sys.argv[2]
checks, calls = [], []

def check(name, condition):
    checks.append((name, bool(condition)))
    print(('ok ' if condition else 'not ok ') + name, flush=True)
    (box / 'checks.json').write_text(json.dumps(checks, indent=2)+'\n')

def record(row):
    calls.append(row)
    (box / 'calls.json').write_text(json.dumps(calls, indent=2)+'\n')

def call(work, args, payload=None, wid=None):
    result = subprocess.run([cli, '--json', *([] if wid is None else ['--work-id', wid]), *args], cwd=work,
                            input=None if payload is None else json.dumps(payload),
                            text=True, capture_output=True, timeout=20)
    value = json.loads(result.stdout)
    record(dict(args=args, work_id=wid, response=value, exit_code=result.returncode, stderr=result.stderr))
    return result.returncode, value

def saved(work, wid=None, **changes):
    fields = dict(objective='ship both obligations', constraints=['both required'],
                  stage='working', unresolved=[], evidenceRefs=[{'locator': 'plan.md'}], next='continue')
    fields.update(changes)
    rc, reply = call(work, ['memory', 'save'], fields, wid)
    assert rc == 0 and reply['result'] == 'pass', reply
    return reply

def rpc(work, method, params):
    requests = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion':'2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method=method, params=params)]
    result = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True, timeout=20,
                            input=''.join(json.dumps(row)+'\n' for row in requests))
    reply = next(json.loads(line) for line in result.stdout.splitlines() if json.loads(line).get('id') == 1)
    record(dict(method=method, params=params, response=reply, exit_code=result.returncode, stderr=result.stderr))
    return reply

def mcp(work, name, **arguments):
    return rpc(work, 'tools/call', {'name':name, 'arguments':{'workspace':str(work), **arguments}})

def selected(work, wid=None):
    _, start = call(work, ['start'], wid=wid)
    return start, next((start[key]['capsule_sha256'] for key in ('continuation', 'retained_checkpoint')
                        if start.get(key, {}).get('capsule_sha256')), None)

def capsule(reply):
    return json.loads(Path(unquote(urlparse(reply['capsule_locator']).path)).read_text())

def workspace(name, workflow=True):
    work = box / name
    work.mkdir()
    for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
        subprocess.run(['git', *args], cwd=work, check=True)
    (work / 'f').write_text('x\n')
    subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=work, check=True)
    (work / 'plan.md').write_text('both obligations\n')
    if workflow:
        for phase in ('frame', 'plan', 'execute'):
            saved(work, phase=phase, unresolved=['global obligation', 'other obligation'])
        saved(work, phase='verify')  # Closing obligations with no additional evidence.
    else:
        saved(work)
    return work

work = workspace('blocked')
requests = [dict(jsonrpc='2.0', id=0, method='initialize', params={'protocolVersion':'2025-06-18'}),
            dict(jsonrpc='2.0', id=1, method='tools/call',
                 params={'name':'verify', 'arguments':{'command':'true', 'workspace':str(work)}})]
local = subprocess.run([cli, 'mcp'], cwd=work, text=True, capture_output=True, timeout=20,
                       input=''.join(json.dumps(row)+'\n' for row in requests))
reply = next(json.loads(line) for line in local.stdout.splitlines() if json.loads(line).get('id') == 1)
receipt = reply['result']['structuredContent']
check('local_verification_passes', receipt['exit_code'] == 0 and receipt['result'] == 'pass')
blocked = saved(work, phase='finish')
check('global_finish_refused', blocked['workflow']['refused'] == 'phase_blocked')
rc, close = call(work, ['memory', 'close'])
(box / 'close.json').write_text(json.dumps(close, indent=2)+'\n')
check('direct_close_refused', rc != 0 and close['result'] == 'failed')
_, start = call(work, ['start'])
check('refused_close_still_resumes', start.get('mode') == 'resume')
check('refused_close_saved_and_explained', close.get('saved') is True
      and close.get('workflow', {}).get('phase') == 'verify'
      and close.get('workflow', {}).get('refused') == 'workflow_close_requires_terminal'
      and 'closed' not in capsule(close))
refused = subprocess.run([cli, 'memory', 'close'], cwd=work,
                         text=True, capture_output=True, timeout=20)
check('human_refusal_reports_saved_not_finished', refused.returncode != 0
      and 'checkpoint saved, work remains open' in refused.stdout and 'finished;' not in refused.stdout)
# The ordinary save path still records attempted closure and its phase refusal.
state = saved(work, closed=True, stage='attempt retained')
check('closed_field_cannot_bypass', 'closed' not in capsule(state)
      and state.get('workflow', {}).get('refused') == 'workflow_close_requires_terminal')
state = saved(work, phase='plan', unresolved=['replan'])
check('backward_replanning_allowed', state['workflow']['phase'] == 'plan'
      and state['workflow']['refused'] is None)
_, carried = call(work, ['memory', 'close', '--carry-over'])
check('explicit_carry_over_allowed', carried['result'] == 'pass' and capsule(carried)['closed']['carry_over'])
handoff = subprocess.run([cli, 'memory', 'close', '--carry-over'], cwd=work,
                         text=True, capture_output=True, timeout=20)
check('carry_over_not_goal_success', handoff.returncode == 0
      and 'no claim of objective success' in handoff.stdout and 'finished;' not in handoff.stdout)
fresh = workspace('fresh')
_, new = call(fresh, ['start', '--fresh'])
check('owner_fresh_allowed', new['mode'] == 'fresh')
plain = workspace('plain', workflow=False)
rc, plain_close = call(plain, ['memory', 'close'])
check('no_workflow_close_allowed', rc == 0 and 'closed' in capsule(plain_close))
missing = box / 'missing'
missing.mkdir()
subprocess.run(['git', 'init', '-q'], cwd=missing, check=True)
failed = subprocess.run([cli, 'memory', 'close'], cwd=missing,
                        text=True, capture_output=True, timeout=20)
check('unsaved_failure_does_not_claim_saved', failed.returncode != 0
      and 'checkpoint saved' not in failed.stdout and 'finished;' not in failed.stdout)
terminal = workspace('terminal')
finished = saved(terminal, phase='finish', evidenceRefs=[{'locator':'plan.md'}, {'locator':'f'}])
check('legal_terminal_closes', finished['workflow']['terminal'] and 'closed' in capsule(finished))
rc, again = call(terminal, ['memory', 'close'])
check('existing_terminal_close_allowed', rc == 0 and 'closed' in capsule(again))
# R2: one world has three independent selections; closing A cannot change B/default.
shared = workspace('shared', workflow=False)
default_before = selected(shared)[1]
_, a = call(shared, ['start', '--new-task'])
_, b = call(shared, ['start', '--new-task'])
aid, bid = a['work_id'], b['work_id']
saved(shared, wid=bid, objective='B untouched goal', stage='B untouched stage')
b_before = selected(shared, bid)[1]
for phase in ('frame', 'plan', 'execute'):
    saved(shared, wid=aid, phase=phase, unresolved=['A global obligation', 'A second obligation'])
saved(shared, wid=aid, phase='verify')
local = mcp(shared, 'verify', work_id=aid, command='true')
check('explicit_local_pass_is_not_global_completion',
      local.get('result', {}).get('structuredContent', {}).get('result') == 'pass')
rc, refused = call(shared, ['memory', 'close'], wid=aid)
check('explicit_close_refused_but_attempt_saved', rc != 0 and refused.get('result') == 'failed'
      and refused.get('saved') is True and refused.get('work_id') == aid
      and refused.get('workflow', {}).get('refused') == 'workflow_close_requires_terminal'
      and 'closed' not in capsule(refused))
start_a, a_after = selected(shared, aid)
check('explicit_refused_close_same_task_continues', start_a.get('mode') == 'resume'
      and start_a.get('work_id') == aid and a_after == refused.get('capsule_sha256'))
check('explicit_refusal_does_not_replace_other_tasks',
      selected(shared, bid)[1] == b_before and selected(shared)[1] == default_before)

# MCP has a phase request, not a second close command. Unsupported fields stay refused.
tools = rpc(shared, 'tools/list', {})['result']['tools']
schema = next(tool['inputSchema'] for tool in tools if tool['name'] == 'memory_save')
check('mcp_exposes_phase_not_closed_bypass', 'phase' in schema['properties']
      and 'closed' not in schema['properties']
      and 'closed' not in schema['properties']['fields']['properties'])
bad = mcp(shared, 'memory_save', work_id=aid, fields={'closed':True})
check('mcp_closed_field_rejected_without_publication',
      ('error' in bad or bad.get('result', {}).get('isError') is True)
      and selected(shared, aid)[1] == a_after)
finish = mcp(shared, 'memory_save', work_id=aid, phase='finish',
             stage_note='attempt finish without new evidence')
finish_result = finish.get('result', {})
finish_state = finish_result.get('structuredContent', {})
finish_text = '\n'.join(item.get('text', '') for item in finish_result.get('content', []))
check('mcp_finish_saves_refusal_not_success_of_goal', finish_state.get('result') == 'pass'
      and finish_state.get('work_id') == aid and finish_state.get('workflow', {}).get('phase') == 'verify'
      and finish_state.get('workflow', {}).get('refused') == 'phase_blocked'
      and 'saved; workflow stays in verify' in finish_text and 'closed' not in capsule(finish_state))

# Explicit handoff closes this ID; it must not promise a new default continuation.
saved(shared, wid=aid, phase='plan', unresolved=['A unfinished work'])
rc, carried_a = call(shared, ['memory', 'close', '--carry-over'], wid=aid)
check('explicit_carry_over_closes_same_id', rc == 0 and carried_a.get('result') == 'pass'
      and carried_a.get('work_id') == aid and capsule(carried_a)['closed']['carry_over'] is True)
next_step = carried_a.get('next', '')
check('explicit_carry_over_next_preserves_task_boundary', aid in next_step
      and '--work-id' in next_step and '--fresh' not in next_step)
closed_a, closed_digest = selected(shared, aid)
rc, no_reuse = call(shared, ['memory', 'save'], {'stage':'silently reuse closed task'}, wid=aid)
check('explicit_closed_cannot_silently_start_new_line', closed_a.get('mode') == 'closed'
      and rc != 0 and no_reuse.get('reason_class', no_reuse.get('reason')) == 'work_closed'
      and selected(shared, aid)[1] == closed_digest)
reopened = saved(shared, wid=aid, phase='plan', unresolved=['A unfinished work'])
check('explicit_closed_can_request_backward_replan', reopened.get('work_id') == aid
      and reopened.get('workflow', {}).get('phase') == 'plan'
      and reopened.get('workflow', {}).get('refused') is None
      and 'closed' not in capsule(reopened) and selected(shared, aid)[0].get('mode') == 'resume')
human = subprocess.run([cli, '--work-id', aid, 'memory', 'close', '--carry-over'], cwd=shared,
                       text=True, capture_output=True, timeout=20)
record(dict(args=['memory', 'close', '--carry-over'], work_id=aid, response=human.stdout,
            exit_code=human.returncode, stderr=human.stderr))
check('explicit_human_handoff_not_goal_success_or_fresh', human.returncode == 0
      and aid in human.stdout and 'no claim of objective success' in human.stdout
      and '--new-task' in human.stdout and '--fresh' not in human.stdout and 'finished;' not in human.stdout)
check('explicit_close_and_reopen_preserve_other_tasks',
      selected(shared, bid)[1] == b_before and selected(shared)[1] == default_before)
# Corrupt only the synthetic prefix's installed spec, after valid selection.
# Restore even on an assertion/error; all previously selected capsules stay intact.
invalid_work = workspace('invalid-spec')
before_invalid = [selected(shared, wid)[1] for wid in (None, aid, bid)]
spec_path = box / 'prefix/bin/workflows/coding-v0.json'
spec_bytes = spec_path.read_bytes()
try:
    spec_path.write_text(json.dumps({'kind':'cord-workflow-spec', 'id':'coding/v0', 'phases':[]}))
    rc, invalid_close = call(invalid_work, ['memory', 'close'])
    check('invalid_inherited_workflow_cannot_close', rc != 0
          and invalid_close.get('result') == 'failed' and invalid_close.get('saved') is True
          and invalid_close.get('workflow', {}).get('refused') == 'workflow_spec_invalid'
          and 'closed' not in capsule(invalid_close))
finally:
    spec_path.write_bytes(spec_bytes)
check('invalid_workflow_fixture_preserves_default_and_explicit_tasks',
      before_invalid == [selected(shared, wid)[1] for wid in (None, aid, bid)]
      and selected(invalid_work)[0].get('mode') == 'resume')
print(f'summary pass={sum(ok for _, ok in checks)} failed={sum(not ok for _, ok in checks)}')
raise SystemExit(any(not ok for _, ok in checks))
PY
