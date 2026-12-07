#!/bin/sh
# A11: recognized verification and unclassified command costs are separate. A
# configured budget is declared; remaining time is unknown, not UTC-derived.
# Facts only: accounting never makes an unclassified command a verification.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/cost.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=cost\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX" CORD_PLG_COST_ECHO=1
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
git -C "$W" init -q; git -C "$W" config user.email x@y; git -C "$W" config user.name x
printf 'x\n' >"$W/f"; git -C "$W" add -A; git -C "$W" commit -qm base

ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
# The transcript accounting controls belong to this cost contract and run on
# its existing mandatory acceptance route, without another root suite.
check transcript_meter python3 -B "$ROOT/tests/bench/test_hook_context_bytes.py" -v
: >"$BOX/hook.err"; : >"$BOX/ctx.log"
printf '{"session_id":"s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$W" && "$CLI" start --hook) >/dev/null 2>&1 || true
run() { # tool, command, stdout, duration_ms ("" = not reported)
  dur=${4:+,\"duration_ms\":$4}
  printf '{"session_id":"s","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"%s","tool_input":{"command":"%s","file_path":"%s/f"},"tool_response":{"stdout":"%s","stderr":"","exit_code":0}%s}' "$W" "$1" "$2" "$W" "$3" "$dur" \
    | (cd "$W" && "$CLI" hook post-tool) 2>>"$BOX/hook.err" || true
}
ctx() { printf '%s\n' "$1" >>"$BOX/ctx.log"; python3 -c 'import json,sys;print(json.loads(sys.argv[1])["hookSpecificOutput"]["additionalContext"])' "$1"; }
has() { printf '%s' "$1" | grep -qF -- "$2"; }
PASS='Ran 3 tests in 0.01s\n\nOK\n'

# 1. the first verification: this run and the session total, no save nudge
o=$(run Bash "python3 -m unittest -q" "$PASS" 4200); c=$(ctx "$o" 2>/dev/null || true)
check first_run_cost has "$c" "This test run took 4.2 s (complete execution). Recognized verifications this session: 1 run(s), 4.2 s"
check cumulative_said_first has "$c" "Recognized verifications this session: 1 run(s)"
check first_run_no_nudge sh -c '! printf "%s" "$1" | grep -q memory_save' _ "$c"

# 2. edits stay silent; a complete ordinary command is recorded, not said,
#    quick or slow (rule B: its time and result are in the tool result); the
#    budget is said when it first appears, here on an ordinary quick command.
check edit_silent test -z "$(run Edit "" "" 10)"
check unclassified_quick_success_silent test -z "$(run Bash "ls" "f" 10)"
check unclassified_slow_complete_silent test -z "$(run Bash "make build" "f" 12000)"
o=$(CORD_PLG_TIME_BUDGET_S=1800 run Bash "ls" "f" 10); c=$(ctx "$o" 2>/dev/null || true)
check ordinary_budget_shown has "$c" "Time budget 30 min 00 s; remaining time unknown."

# 3. the second run: this run is said; the cumulative view is not repeated for
#    pure accumulation, and the budget, already said, is not repeated either
o=$(CORD_PLG_TIME_BUDGET_S=1800 run Bash "python3 -m unittest -q" "$PASS" 3000); c=$(ctx "$o" 2>/dev/null || true)
check second_run_current_only sh -c 'printf "%s" "$1" | grep -qF "This test run took 3.0 s (complete execution)." && ! printf "%s" "$1" | grep -qF "Recognized verifications this session"' _ "$c"
check budget_said_once sh -c '! printf "%s" "$1" | grep -qF "Time budget"' _ "$c"
# an unreported ordinary command is said (current only) and is a new fact for
# the cumulative view: the next verification carries the view again
o=$(run Bash "make build" "f" ""); c=$(ctx "$o" 2>/dev/null || true)
check unclassified_command_echo has "$c" "Test status unclassified."
check unclassified_not_test has "$c" "This command's time was not reported by the host."
o=$(run Bash "python3 -m unittest -q" "$PASS" 60000); c=$(ctx "$o" 2>/dev/null || true)
check minutes_formatting has "$c" "Recognized verifications this session: 3 run(s), 1 min 07 s"
check silent_runs_still_counted has "$c" "3 run(s)"

# 4. a time the host did not report is said so, never estimated; a run with
#    unknown time is a new fact, so the cumulative view is delivered again
o=$(run Bash "python3 -m unittest -q" "$PASS" ""); c=$(ctx "$o" 2>/dev/null || true)
check unreported_time has "$c" "This test run's time was not reported by the host."
check unreported_not_counted has "$c" "known subtotal"
check unreported_known_time_preserved has "$c" "1 min 07 s"
check unknown_time_run_redelivers_cumulative has "$c" "Recognized verifications this session: 4 run(s)"

# 5. a failing run still costs and is still echoed (facts, not a gate)
o=$(printf '{"session_id":"s","cwd":"%s","hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":"python3 -m unittest -q"},"error":"Exit code 1\\nRan 3 tests in 0.01s\\n\\nFAILED (failures=1)\\n","is_interrupt":false,"duration_ms":500}' "$W" | (cd "$W" && "$CLI" hook post-tool) 2>>"$BOX/hook.err" || true)
c=$(ctx "$o" 2>/dev/null || true)
check failing_run_echoed has "$c" "This test run took 0.5 s (complete execution)."
check cumulative_not_repeated_on_accumulation sh -c '! printf "%s" "$1" | grep -qF "Recognized verifications this session"' _ "$c"

# 6. compaction loses the delivered view: the next verification carries it again,
#    and it counts the runs that were said without it
printf '{"session_id":"s","cwd":"%s","hook_event_name":"PreCompact","trigger":"auto"}' "$W" | (cd "$W" && "$CLI" hook pre-compact) >/dev/null 2>>"$BOX/hook.err" || true
o=$(run Bash "python3 -m unittest -q" "$PASS" 1000); c=$(ctx "$o" 2>/dev/null || true)
check compaction_redelivers_cumulative has "$c" "Recognized verifications this session: 6 run(s)"

# Native facts must come from the public MCP entry, not fabricated hook output.
# Every prefix/workspace below is this test's disposable fixture.
if python3 -B - "$BOX" "$W" <<'PY'
import copy
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from urllib.parse import unquote, urlparse

box, work = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(CORD_PLG_PREFIX=str(prefix), CORD_PLG_VERIFY_TIERS='0')


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def invoke(args, payload=None, extra=None, cwd=work):
    p = subprocess.run([cli, *args], cwd=cwd, env={**env, **(extra or {})},
                       input=payload, text=True, capture_output=True, timeout=25)
    assert p.returncode == 0 and not p.stderr, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout


def mcp(name, args):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                     params={'protocolVersion': '2025-06-18'}),
                dict(jsonrpc='2.0', id=1, method='tools/call',
                     params=dict(name=name, arguments=args))]
    rows = invoke(['mcp'], ''.join(json.dumps(m) + '\n' for m in messages))
    reply = next(json.loads(s)['result'] for s in rows.splitlines()
                 if json.loads(s).get('id') == 1)
    return reply.get('structuredContent', {}), reply


def verify(command, fresh=False, wid=None):
    args = dict(workspace=str(work), command=command, fresh=fresh, timeout_s=10)
    if wid:
        args['work_id'] = wid
    return mcp('verify', args)


def events(sid):
    return [json.loads(s) for s in (prefix / 'sessions' / sid / 'events.jsonl')
            .read_text().splitlines()]


def hook(sid, response, request, wid=None, echo=None, name='mcp__cord_memory__verify',
         command='', duration=999999, cwd=work):
    payload = dict(session_id=sid, cwd=str(cwd), hook_event_name='PostToolUse',
                   tool_name=name, tool_use_id=request, tool_input={},
                   tool_response=response)
    if duration is not None:
        payload['duration_ms'] = duration
    if command:
        payload['tool_input']['command'] = command
    if wid:
        payload['work_id'] = wid
    text = invoke(['hook', 'post-tool'], json.dumps(payload),
                  {} if echo is None else {'CORD_PLG_COST_ECHO': echo}, cwd)
    result = json.loads(text) if text.strip() else {}
    return result.get('hookSpecificOutput', {}).get('additionalContext', '')


def total(text):
    found = re.search(r'Recognized verifications this session: (\d+) run\(s\), (\d+\.\d+) s', text)
    return (int(found[1]), float(found[2])) if found else None


def rounded(ms):
    return math.floor(ms / 100 + 0.5) / 10


def origin_bytes(receipt):
    return (prefix / 'sessions' / receipt['recording']['event_ref']['session'] /
            'events.jsonl').read_bytes()


# Allocate two genuine task identities. A wrong-work test must not manufacture
# an invalid identity and accidentally test only argument validation.
a = json.loads(invoke(['--json', 'start', '--new-task']))['work_id']
b = json.loads(invoke(['--json', 'start', '--new-task']))['work_id']
invoke(['--json', '--work-id', a, 'memory', 'save'], json.dumps(dict(
    objective='Observe testing cost', constraints=['Preserve native evidence'],
    stage='working', unresolved=['Keep the original obligation'], evidenceRefs=[], next='Continue verification')))
command = "python3 -c 'print(\"native cost\")'"
first, first_reply = verify(command, fresh=True, wid=a)
source_before = origin_bytes(first)
c = hook('native-cost', first_reply, 'native-1', a)
check('mcp_native_cost', first['result'] == 'pass' and total(c) ==
      (1, rounded(first['duration_ms'])) and '16 min 39 s' not in c)
check('native_receipt_remains_reference', events('native-cost')[-1]['kind'] ==
      'verification_observation' and origin_bytes(first) == source_before)

failed, failed_reply = verify('exit 7', fresh=True, wid=a)
c = hook('native-failure', failed_reply, 'failed-1', a)
check('mcp_failed_cost', failed['exit_code'] == 7 and total(c) ==
      (1, rounded(failed['duration_ms'])))

# This host saw one Bash execution and one native execution. Wrapper wall time
# is intentionally enormous, so it cannot silently replace native duration.
bash = dict(stdout='Ran 3 tests in 0.01s\n\nOK\n', stderr='', exit_code=0)
hook('mixed-cost', bash, 'bash-1', name='Bash',
     command='python3 -m unittest -q', duration=4200)
c = hook('mixed-cost', first_reply, 'mcp-1', a)
check('bash_mcp_shared_total', total(c) == (2, rounded(4200 + first['duration_ms'])))
hook('mixed-cost', first_reply, 'mcp-1', a)  # same host request
c = hook('mixed-cost', first_reply, 'mcp-2', a, echo='always')  # another reference to same fact
check('native_duplicate_cost_once', total(c) == (2, rounded(4200 + first['duration_ms']))
      and len([e for e in events('mixed-cost') if e['kind'] == 'verification_observation']) == 2)
# This block checks the cumulative diagnostic; default-mode conservation is
# independently checked below without switching presentation modes.
reused, reused_reply = verify(command, wid=a)
c = hook('mixed-cost', reused_reply, 'reuse-1', a, echo='always')
check('reuse_no_new_execution', reused.get('reused') is True and
      reused['recording']['execution_id'] == first['recording']['execution_id'] and
      'Reused verification; no new test execution.' in c and
      'Other commands' not in c and
      total(c) == (2, rounded(4200 + first['duration_ms'])))
rerun, rerun_reply = verify(command, fresh=True, wid=a)
c = hook('mixed-cost', rerun_reply, 'fresh-1', a, echo='always')
check('genuine_rerun_counted', rerun['recording']['execution_id'] !=
      first['recording']['execution_id'] and
      total(c) == (3, rounded(4200 + first['duration_ms'] + rerun['duration_ms'])))

# Independent sessions only resolve references they actually observed. Other
# stored native executions are not swept into a host's cost projection.
c = hook('only-first', first_reply, 'only-1', a)
check('unobserved_sources_not_swept', total(c) == (1, rounded(first['duration_ms'])))

# Quiet/filtered output and a pure query all cost time without acquiring
# a verification result. Missing and negative durations are unknown, not zero.
command_views = []
for i, (command, output, ms) in enumerate([
        ('pytest -q', '710 passed in 1s', 2100),
        ('pytest -q | tail', '189 errors', 3000),
        ('python probe.py', 'yes', 4000), ('grep pattern file', 'text', 100),
        ('pytest -q', 'missing time', None), ('grep pattern file', 'bad clock', -681)]):
    response = dict(stdout=output, stderr='', exit_code=0)
    c = hook('unclassified', response, f'command-{i}', a, name='Bash', command=command, duration=ms)
    command_views.append(c)
    hook('unclassified', response, f'command-{i}', a, name='Bash', command=command, duration=ms)
# Flow relief: the four quick successful commands are recorded silently; the
# two with no usable time are still said, current-command only and short.
check('ordinary_quick_success_silent', all(not v for v in command_views[:4]))
check('ordinary_current_only', all('Test status unclassified.' in v and
      'Recognized verifications' not in v and 'Other commands' not in v and
      len(v.encode()) <= 160 for v in command_views[4:]))
check('ordinary_unknown_preserved', "This command's time was not reported" in c)
c = hook('unclassified', first_reply, 'later-total', a)
check('unclassified_cost_conserved', total(c) == (1, rounded(first['duration_ms'])) and
      'Other commands (test status unclassified): 6 call(s), 9.2 s complete known subtotal; 2 call(s) with incomplete or unknown time.' in c)
check('unclassified_never_test_total', 'This is not a complete testing total.' in c and
      all('This test run took' not in v for v in command_views))
recorded_commands = [e for e in events('unclassified') if e.get('kind') == 'tool' and e.get('name') == 'Bash']
check('unclassified_retry_counted_once', len(recorded_commands) == 6 and
      {e['request_id'] for e in recorded_commands} == {f'post-tool:command-{i}' for i in range(6)})

# Current-command feedback keeps partial returns visible without imposing a cumulative read on ordinary queries.
# R1: a quick failed command is recorded (exit code kept) but not said: its failure is already in the tool result.
partial = hook('partial-command', dict(stdout='', stderr='', backgroundTaskId='bg1'),
               'partial-1', a, name='Bash', command='python probe.py', duration=100)
failed_command = hook('failed-command', dict(stdout='', stderr='failed', exit_code=7),
                      'failed-command-1', a, name='Bash', command='python probe.py', duration=100)
check('ordinary_partial_visible_quick_failure_recorded_silently', '(partial); complete execution time unknown.' in partial
      and len(partial.encode()) <= 160 and failed_command == ''
      and events('failed-command')[-1]['exit_code'] == 7)
command_views.extend([partial, failed_command])
(box / 'command-views.json').write_text(json.dumps(command_views, indent=2))
print('metric ordinary_context_bytes=' + json.dumps([len(v.encode()) for v in command_views]), flush=True)

# Losing the grammar must not silently omit earlier Bash costs from a total.
grammar = prefix / 'bin/verifiers/v1.json'
original_grammar = grammar.read_bytes()
try:
    grammar.write_text('{')
    payload = dict(session_id='mixed-cost', cwd=str(work), hook_event_name='PostToolUse',
                   tool_name='mcp__cord_memory__verify', tool_use_id='bad-grammar',
                   tool_input={}, tool_response=first_reply, work_id=a)
    bad = subprocess.run([cli, 'hook', 'post-tool'], input=json.dumps(payload), cwd=work,
                         env=env, text=True, capture_output=True, timeout=25)
    check('bad_grammar_never_partial_total', bad.returncode == 0 and 'post-tool cost' in bad.stderr
          and 'Recognized verifications this session:' not in bad.stdout)
    # Off bypasses the display-only grammar/aggregate, but still resolves the
    # current native receipt before recording it.
    payload['tool_use_id'] = 'bad-grammar-off'
    off = invoke(['hook', 'post-tool'], json.dumps(payload), {'CORD_PLG_COST_ECHO': '0'})
    check('disabled_echo_skips_projection', not off.strip() and
          events('mixed-cost')[-1]['reference_status'] == 'resolved')
    payload['tool_use_id'] = 'bad-reference-off'
    payload['tool_response'] = copy.deepcopy(first)
    payload['tool_response']['exit_code'] = 9
    off = invoke(['hook', 'post-tool'], json.dumps(payload), {'CORD_PLG_COST_ECHO': '0'})
    check('disabled_echo_keeps_reference_refusal', not off.strip() and
          events('mixed-cost')[-1]['reference_status'] == 'inconclusive')
finally:
    grammar.write_bytes(original_grammar)

altered = copy.deepcopy(first)
altered['exit_code'] = 8
missing_ref = copy.deepcopy(first)
missing_ref['recording']['event_ref'] = None
for sid, response, wid in [('altered-cost', altered, a), ('missing-ref-cost', missing_ref, a),
                           ('wrong-work-cost', first_reply, b)]:
    c = hook(sid, response, 'bad-1', wid)
    e = events(sid)[-1]
    check(sid.replace('-', '_') + '_unknown', 'known subtotal' in c and
          'This test run took' not in c and 'Recognized verifications this session: 0 run(s)' in c)
    check(sid.replace('-', '_') + '_original_refusal',
          e.get('reference_status') == 'inconclusive' or
          e.get('attribution_error') == 'verification_work_conflict')
other = box / 'other-world'
other.mkdir()
subprocess.run(['git', 'init', '-q', str(other)], check=True)
c = hook('wrong-world-cost', first_reply, 'world-1', cwd=other)
check('wrong_world_cost_unknown', 'known subtotal' in c and
      events('wrong-world-cost')[-1]['reference_status'] == 'inconclusive')
source = prefix / 'sessions' / first['recording']['event_ref']['session']
source.rename(box / 'missing-source')
try:
    c = hook('missing-cost', first_reply, 'missing-1', a)
    check('missing_source_unknown', 'known subtotal' in c and
          events('missing-cost')[-1]['reference_status'] == 'inconclusive')
finally:
    (box / 'missing-source').rename(source)
check('invalid_observations_do_not_mutate_origin', origin_bytes(first) == source_before)

# Same exact hook input, restored to the same prefix pathname and state. This
# isolates the display flag without changing receipt, identity, or counters.
# MCP references and Bash's existing auto-save/reminder behavior are separate.
snapshot = box / 'before-display'
shutil.copytree(prefix, snapshot)
bash_commands = ('python3 -m unittest -q', 'python3 -m unittest -v')
for kind in ('native', 'bash', 'unclassified'):
    views = []
    for switch in ('0', '1'):
        shutil.rmtree(prefix)
        shutil.copytree(snapshot, prefix)
        if kind == 'native':
            c = hook('display-pair', first_reply, 'same-input', a, echo=switch)
        elif kind == 'unclassified':
            # Rule B: a complete ordinary command is silent; an unreported time is said.
            c = hook('display-pair', dict(stdout='ok', stderr='', exit_code=0), 'same-query', a,
                     echo=switch, name='Bash', command='grep pattern file', duration=None)
        else:
            for number, command in enumerate(bash_commands, 1):
                c = hook('display-pair', bash, 'same-bash-' + str(number), a,
                         echo=switch, name='Bash', command=command, duration=100)
        original_events = events('display-pair')
        (box / f'display-{kind}-{switch}-events.json').write_text(json.dumps(original_events, indent=2))
        observed = copy.deepcopy(original_events)
        for e in observed:
            for key in ('started', 'recovered_at'):
                if key in e.get('_cord_session', {}):
                    assert e['_cord_session'][key] == e['ts'], 'session origin clock differs'
                    del e['_cord_session'][key]
            e.pop('ts', None)
        state_key = hashlib.sha256(('display-pair\0' + json.dumps(a) + '\0null').encode()).hexdigest()
        state = json.loads((prefix / 'hook-state' / ('task-' + state_key + '.json')).read_text())
        saved = json.loads(invoke(['--json', '--work-id', a, 'start']))['continuation']
        raw = Path(unquote(urlparse(saved['capsule_locator']).path)).read_bytes()
        check(kind + '_display_' + switch + '_save_readback',
              'sha256:' + hashlib.sha256(raw).hexdigest() == saved['capsule_sha256'])
        fields = {k: v['value'] for k, v in json.loads(raw)['fields'].items()}
        if kind == 'bash':
            refs = fields['evidenceRefs']
            # Distinct commands keep evidence cardinality independent of whether
            # these real hook calls land in the same wall-clock second.
            bash_events = [e for e in original_events if e.get('name') == 'Bash']
            assert len(refs) == len(bash_events) == 2, 'Bash fixture evidence set changed'
            for number, command in enumerate(bash_commands, 1):
                bound = [e for e in bash_events if e.get('work_id') == a
                         and e.get('request_id') == f'post-tool:same-bash-{number}'
                         and e.get('command') == command and e.get('exit_code') == 0]
                assert len(bound) == 1, 'Bash execution identity differs'
                event = bound[0]
                assert re.fullmatch(r'sha256:[0-9a-f]{64}', str(event.get('output_sha256', '')))
                matched = [r for r in refs if r.get('sha256') == event.get('output_sha256')
                           and r['locator'] == f"session:display-pair#{event['ts'][11:19]} {command}"]
                assert len(matched) == 1, 'Bash evidence does not bind its execution'
                matched[0]['locator'] = 'session:display-pair#<host-time> ' + command
            check('bash_display_' + switch + '_evidence_binding', True)
        # Each resulting digest is checked above; wall timestamps need not match.
        state.pop('last_auto_save', None)
        # W3 rule B: what was last said is display state, like last_auto_save.
        state.pop('cost_delivered_key', None)
        state.pop('cost_budget_delivered', None)
        views.append((c, observed, state, origin_bytes(first), fields))
    (box / ('display-' + kind + '.json')).write_text(json.dumps(
        views, indent=2, default=lambda value: value.decode() if isinstance(value, bytes) else str(value)))
    if kind == 'native':
        check('cost_switch_only_body', not views[0][0] and 'This test run took' in views[1][0]
              and views[0][1:] == views[1][1:] and views[0][3] == source_before)
        check('native_display_preserves_counters', views[0][2]['calls'] == views[1][2]['calls'] == 0)
    elif kind == 'bash':
        check('bash_cost_switch_preserves_save_nudge', 'memory_save only what changed' in views[0][0]
              and views[1][0].split(' This test run took')[0] == views[0][0]
              and views[0][1:] == views[1][1:] and views[0][2]['auto_saves'] == 2)
    else:
        check('unclassified_display_preserves_state', not views[0][0] and
              "This command's time was not reported" in views[1][0] and views[0][1:] == views[1][1:])
# Re-enable echo in an off-only session: its prior fact must still be counted.
hook('off-records', first_reply, 'off-1', a, echo='0')
c = hook('off-records', rerun_reply, 'on-2', a, echo='1')
check('disabled_echo_keeps_cost_facts', total(c) ==
      (2, rounded(first['duration_ms'] + rerun['duration_ms'])))

# Default mode: host retries, new references and cache reuse cannot add an
# execution. Compaction re-delivers the same projection, without a fresh run.
hook('default-conservation', first_reply, 'd1', a)
hook('default-conservation', first_reply, 'd1', a)
duplicate = hook('default-conservation', first_reply, 'd2', a)
reuse_view = hook('default-conservation', reused_reply, 'd3', a)
fresh_view = hook('default-conservation', rerun_reply, 'd4', a)
invoke(['hook', 'pre-compact'], json.dumps(dict(session_id='default-conservation',
       cwd=str(work), work_id=a, hook_event_name='PreCompact', trigger='auto')))
readback = hook('default-conservation', first_reply, 'd5', a)
check('default_mode_conserves_references_reuse_and_rerun',
      total(duplicate) is None and total(reuse_view) is None and total(fresh_view) is None
      and 'Reused verification; no new test execution.' in reuse_view
      and total(readback) == (2, rounded(first['duration_ms'] + rerun['duration_ms']))
      and origin_bytes(first) == source_before)

# External source availability may swap at the same unresolved count. Only
# disposable native source files are moved, then restored byte-for-byte.
hook('reference-swap', first_reply, 's1', a)
hook('reference-swap', rerun_reply, 's2', a)
pa = prefix / 'sessions' / first['recording']['event_ref']['session'] / 'events.jsonl'
pb = prefix / 'sessions' / rerun['recording']['event_ref']['session'] / 'events.jsonl'
assert pa != pb
raw_a, raw_b = pa.read_bytes(), pb.read_bytes()
ha, hb = pa.with_name('held.events'), pb.with_name('held.events')
try:
    pa.rename(ha)
    swap1 = hook('reference-swap', bash, 's3', a, name='Bash',
                 command='python3 -m unittest -q', duration=10)
    ha.rename(pa)
    pb.rename(hb)
    swap2 = hook('reference-swap', bash, 's4', a, name='Bash',
                 command='python3 -m unittest -q', duration=10)
finally:
    if ha.exists(): ha.rename(pa)
    if hb.exists(): hb.rename(pb)
check('changed_reference_same_count_redelivers',
      '1 unresolved verification observation' in swap1
      and '1 unresolved verification observation' in swap2
      and 'Cost evidence changed:' in swap2 and total(swap2) is not None
      and pa.read_bytes() == raw_a and pb.read_bytes() == raw_b)

def budget_view(n, value, echo='1'):
    extra = {'CORD_PLG_COST_ECHO': echo}
    if value is not None:
        extra['CORD_PLG_TIME_BUDGET_S'] = value
    payload = dict(session_id='budget-transitions', cwd=str(work), work_id=a,
                   hook_event_name='PostToolUse', tool_name='Bash', tool_use_id=n,
                   tool_input={'command': 'printf ok'},
                   tool_response={'stdout': 'ok', 'stderr': '', 'exit_code': 0}, duration_ms=15000)
    raw = invoke(['hook', 'post-tool'], json.dumps(payload), extra)
    return json.loads(raw).get('hookSpecificOutput', {}).get('additionalContext', '') if raw.strip() else ''

b1 = budget_view('b1', '60')
b2 = budget_view('b2', '60.0')
b3 = budget_view('b3', None)
b4 = budget_view('b4', '60')
check('budget_removal_and_restore_visible', 'Time budget' in b1 and b2 == ''
      and 'no longer configured' in b3 and 'Time budget' in b4)
check('budget_nonfinite_is_unconfigured', 'no longer configured' in budget_view('b5', 'inf')
      and budget_view('b6', 'NaN') == '')
always1 = hook('always-diagnostic', first_reply, 'a1', a, echo='always')
always2 = hook('always-diagnostic', first_reply, 'a2', a, echo='always')
slow = hook('always-diagnostic', dict(stdout='ok', stderr='', exit_code=0), 'a3', a,
            echo='always', name='Bash', command='printf ok', duration=15000)
budget_view('b7', '60', echo='always')
check('always_is_cumulative_diagnostic_only', total(always1) == total(always2)
      and total(always1) is not None and slow == ''
      and budget_view('b8', '60', echo='always') == '')

# Keep reminder/knowledge saves after the restored-prefix display pairs:
# they intentionally change inherited evidence and are a separate scenario.
# Five verification boundaries still save five times, but ask for agent
# knowledge only once. Direct native observations above acquire no such nudge.
def state(sid, wid):
    key = hashlib.sha256((sid + '\0' + json.dumps(wid) + '\0null').encode()).hexdigest()
    return json.loads((prefix / 'hook-state' / ('task-' + key + '.json')).read_text())


def nudged(text):
    return 'memory_save only what changed' in text


def boundary(sid, wid, n):
    return hook(sid, bash, f'{wid}-verification-{n}', wid, echo='0', name='Bash',
                command=f'python3 -m unittest -q # {n}', duration=100)


views = [boundary('reminders', a, n) for n in range(1, 6)]
check('five_verifications_one_reminder', [nudged(v) for v in views] == [False, True, False, False, False])
check('five_auto_saves_preserved', state('reminders', a)['auto_saves'] == 5 and
      state('reminders', a)['verifications_since_agent_save'] == 5)
check('native_observations_do_not_nudge', 'memory_save' not in hook('native-only', first_reply, 'obs-1', a))
# A refused actual save, even with a later successful automatic save, cannot
# discharge the user's knowledge obligation or reset the presentation marker.
failed_save, failed_save_reply = mcp('memory_save', dict(workspace=str(work), work_id=a,
                                                       fields={'objective': []}))
check('failed_agent_save_is_real_refusal', failed_save_reply.get('isError') is True)
hook('reminders', failed_save_reply, 'failed-save', a, name='mcp__cord_memory__memory_save')
check('failed_save_does_not_reset_reminder', state('reminders', a)['since_agent_save'] > 0 and
      not nudged(boundary('reminders', a, 6)))
# The same host session's other task, and this task's other session, remain
# independent. Missing marker in an existing state is backwards compatible.
check('reminder_task_session_isolation',
      [nudged(boundary('reminders', b, n)) for n in (1, 2)] == [False, True] and
      [nudged(boundary('other-reminders', a, n)) for n in (1, 2)] == [False, True])
saved, saved_reply = mcp('memory_save', dict(workspace=str(work), work_id=a,
                                          stage_note='Real knowledge save', next='Continue'))
hook('reminders', saved_reply, 'successful-save', a, name='mcp__cord_memory__memory_save')
check('real_save_resets_reminder', saved['result'] == 'pass' and
      state('reminders', a)['since_agent_save'] == 0 and
      state('reminders', a)['verifications_since_agent_save'] == 0 and
      state('reminders', a)['save_reminder_said'] is False)
stop_input = json.dumps(dict(session_id='reminders', cwd=str(work), work_id=a))
# Silent to the model; the user may still get the turn report (systemMessage only).
saved_stop = invoke(['hook', 'stop'], stop_input).strip()
check('saved_stop_silent', not saved_stop or set(json.loads(saved_stop)) <= {'systemMessage'})
check('new_interval_reminds_once', [nudged(boundary('reminders', a, n)) for n in (7, 8, 9)] ==
      [False, True, False])
# R1: only verifications since the agent's save and the workspace unchanged since
# it: the tool saved those facts, so Stop does not hold the turn (the user may
# still get the report).
unchanged_stop = invoke(['hook', 'stop'], stop_input).strip()
check('unchanged_since_save_stop_does_not_hold', not unchanged_stop or set(json.loads(unchanged_stop)) <= {'systemMessage'})
# A file changed after the agent's save: the reminder still holds the turn once.
edited_input = json.dumps(dict(session_id='edited', cwd=str(work), work_id=a))
edited_saved, edited_reply = mcp('memory_save', dict(workspace=str(work), work_id=a, stage_note='Before the edit'))
hook('edited', edited_reply, 'edited-save', a, name='mcp__cord_memory__memory_save')
(work / 'edited-after-save.txt').write_text('changed\n')
hook('edited', {'filePath': str(work / 'edited-after-save.txt')}, 'edited-write', a, name='Write')
stop_result = json.loads(invoke(['hook', 'stop'], edited_input))
check('edited_since_save_stops_once', edited_saved['result'] == 'pass' and stop_result['decision'] == 'block' and
      'memory_save' in stop_result['reason'] and not invoke(['hook', 'stop'], edited_input).strip())
(work / 'edited-after-save.txt').unlink()
# Compaction remains a distinct recovery boundary, even after a reminder.
compact = invoke(['hook', 'pre-compact'], json.dumps(dict(
    session_id='reminders', cwd=str(work), work_id=a, trigger='manual')))
check('compaction_save_preserved', 'auto-saved facts' in compact and 'memory_start' in compact)
resumed, _ = mcp('memory_start', dict(workspace=str(work), work_id=a))  # new process/connection
capsule = json.loads(Path(unquote(urlparse(resumed['continuation']['capsule_locator']).path)).read_bytes())
fields = {k: v['value'] for k, v in capsule['fields'].items()}
check('new_connection_preserves_four_fields', fields['objective'] == 'Observe testing cost' and
      fields['constraints'] == ['Preserve native evidence'] and
      fields['unresolved'] == ['Keep the original obligation'] and len(fields['evidenceRefs']) >= 5)
print('metric initial_five_reminders=' + str(sum(nudged(v) for v in views)), flush=True)

(box / 'native-counts').write_text(f'{sum(checks)} {sum(not x for x in checks)}\n')
PY
then
  read native_ok native_bad <"$BOX/native-counts"
  ok=$((ok+native_ok)); bad=$((bad+native_bad))
else
  echo 'not ok native_cost_controls_interrupted' >&2
  bad=$((bad+1))
fi

check hooks_no_errors test ! -s "$BOX/hook.err"
[ -s "$BOX/hook.err" ] && cat "$BOX/hook.err" >&2
[ "$bad" -eq 0 ] || { echo "# hook outputs:"; sed 's/^/# /' "$BOX/ctx.log"; }
printf 'summary pass=%d failed=%d\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
