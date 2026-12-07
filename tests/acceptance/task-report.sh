#!/bin/sh
# Task report: the verified result of the current work and
# what it cost, from the capsules, the session logs and the ledger. A fail →
# change → pass on the declared full command, an obligation closed with
# evidence; then a change after the last verification; then memory close,
# which carries the report and leaves a text-free ledger row.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/report.XXXXXX")")
trap 'report_exit=$?; if [ "$report_exit" -eq 0 ] && [ "${bad:-1}" -eq 0 ]; then rm -rf "$BOX"; else printf "# retained failed fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK/.cord"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=rep\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
TEST='python3 -m unittest -q'
printf '{"commands":{"all":{"run":"%s","scope":"full"}}}\n' "$TEST" >"$WORK/.cord/verify.json"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add -A; git -C "$WORK" commit -qm base
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
hook() { printf '%s' "$2" | (cd "$WORK" && "$CLI" hook "$1") >/dev/null 2>&1 || true; }
save() { printf '%s' "$1" | (cd "$WORK" && "$CLI" --json memory save "$2") >/dev/null 2>&1 || true; }
report() { (cd "$WORK" && "$CLI" --json memory report) 2>/dev/null; }
edit() { hook post-tool "$(printf '{"session_id":"rep-1","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s/f"},"duration_ms":10}' "$W" "$W")"; }

check no_work_yet sh -c '(cd "$1" && "$2" --json memory report) | grep -q "\"result\":\"none\""' _ "$WORK" "$CLI"
printf '{"session_id":"rep-1","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true
printf '{"objective":"ship the parser","constraints":[],"stage":"started","unresolved":["parser handles empty input"],"evidenceRefs":[],"next":"write it"}' | (cd "$WORK" && "$CLI" --json memory save) >"$BOX/default-root.json" 2>/dev/null
# Default intentionally retains its legacy UTC window. Give this isolated
# report fixture a fixed earlier root, without assuming the host clock cannot
# step backwards between hooks. Event order, durations and assertions stay real.
python3 -B - "$PREFIX/ledger/projections.jsonl" "$BOX/default-root.json" <<'PY'
import json, sys
from pathlib import Path
ledger, root = map(Path, sys.argv[1:])
raw = ledger.read_bytes()
(root.parent / 'default-ledger-original.jsonl').write_bytes(raw)
rows = [json.loads(line) for line in raw.splitlines()]
matches = [r for r in rows if r.get('kind') == 'checkpoint'
           and r.get('capsule_sha256') == json.loads(root.read_text())['capsule_sha256']]
assert len(matches) == 1 and not matches[0].get('work_id'), matches
matches[0]['ts'] = '2000-01-01T00:00:00Z'
ledger.write_text(''.join(json.dumps(r) + '\n' for r in rows))
PY
edit
hook post-tool "$(printf '{"session_id":"rep-1","cwd":"%s","hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":"%s"},"error":"Exit code 1\\nRan 3 tests in 0.01s\\n\\nFAILED (failures=1)\\n","duration_ms":1000}' "$W" "$TEST")"
edit
hook post-tool "$(printf '{"session_id":"rep-1","cwd":"%s","tool_name":"Bash","tool_input":{"command":"%s"},"tool_response":{"stdout":"","stderr":"Ran 3 tests in 0.01s\\n\\nOK\\n","interrupted":false},"duration_ms":2000}' "$W" "$TEST")"
save '{"unresolved_done":[{"index":0,"evidence":{"locator":"f","note":"3 tests pass"}}]}' --merge

R=$(report)
printf '%s\n' "$R" >"$BOX/default-initial-report.json"
check result_part python3 -c 'import json,sys;r=json.loads(sys.argv[1])["result_part"];assert r["objective"]=="ship the parser" and r["obligations"]["closed"]==1 and r["obligations"]["closed_without_evidence"]==0 and r["obligations"]["open"]==0,r' "$R"
check verified_after_last_change python3 -c 'import json,sys;r=json.loads(sys.argv[1])["result_part"];assert r["verified_after_last_change"] is True and r["final_verifications"]==1 and r["final_failed"]==0,r' "$R"
check cost_iteration_vs_final_and_full_suite python3 -c 'import json,sys;c=json.loads(sys.argv[1])["cost"];assert c["verification_runs"]==2 and c["iteration_verification_time_s"]==1.0 and c["final_verification_time_s"]==2.0 and c["full_suite_time_s"]==3.0,c' "$R"
check process_counts python3 -c 'import json,sys;p=json.loads(sys.argv[1])["process"];assert p["sessions"]==1 and p["steps_to_first_edit_per_session"]==[0],p' "$R"
check verification_sources python3 -c 'import json,sys;v=json.loads(sys.argv[1])["verifications"];assert [x["source"] for x in v]==["recognised in output"]*2 and all(x["full"] for x in v),v' "$R"
check text_view sh -c '(cd "$1" && "$2" memory report) | grep -q "verified after the last change: yes"' _ "$WORK" "$CLI"
# C1: the completion report is printed from the same report, every line tagged fact or claim
check completion_report_in_text_and_export_declarations sh -c '(cd "$1" && "$2" memory report) | grep -q "Completion report (facts and claims kept apart)" && (cd "$1" && "$2" memory report) | grep -q "requirements: .*associated checks passing .*\[fact\]" && ! (cd "$1" && "$2" memory report) | grep -q "satisfied"' _ "$WORK" "$CLI"
check resumption_diagnostic_in_text_and_ledger_summary sh -c '(cd "$1" && "$2" memory report) | grep -q "tool calls before the first edit, per session: 0 (diagnostic" && (cd "$1" && "$2" --json memory report) | python3 -c "import json,sys;r=json.load(sys.stdin);assert r[\"process\"][\"steps_to_first_edit_per_session\"]==[0]"' _ "$WORK" "$CLI"

edit
check change_after_last_verification_is_reported python3 -c 'import json,sys;r=json.loads(sys.argv[1])["result_part"];assert r["verified_after_last_change"] is False and r["final_verifications"]==0,r' "$(report)"

(cd "$WORK" && "$CLI" --json memory close) >"$BOX/close.json" 2>/dev/null || true
check close_carries_the_report python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));t=o["task_report"];assert o["result"]=="pass" and t["obligations_closed"]==1 and t["verification_runs"]==2 and t["verified_after_last_change"] is False,o' "$BOX/close.json"
check ledger_row_is_text_free sh -c 'grep "\"kind\":\"task_report\"" "$1" | grep -q "\"verification_runs\":2" && ! grep "\"kind\":\"task_report\"" "$1" | grep -q -e parser -e unittest -e "$2"' _ "$PREFIX/ledger/projections.jsonl" "$BOX"

# Clock fault injection is confined to this disposable prefix. Create tasks,
# facts and refusals through production entrypoints, then alter only fixture
# UTC fields; no native receipt, event attribution or measured duration changes.
if python3 -B - "$PREFIX" "$W" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys

prefix, work = map(Path, sys.argv[1:])
cli = str(prefix / 'bin/cord-plg')
env = {k: v for k, v in os.environ.items() if k != 'CORD_PLG_WORK_ID'}


def call(args, payload=None, wid=None, expected=0):
    p = subprocess.run([cli, '--json', *args],
                       cwd=work, env={**env, **({'CORD_PLG_WORK_ID': wid} if wid else {})},
                       input=None if payload is None else json.dumps(payload),
                       text=True, capture_output=True, timeout=25)
    assert p.returncode == expected, (args, p.returncode, p.stdout, p.stderr)
    return json.loads(p.stdout) if p.stdout.strip() else {}


def check(name, condition):
    assert condition, name
    print('ok ' + name, flush=True)


def report(wid=None):
    return call(['memory', 'report'], wid=wid)


def history(wid, kind):
    return call(['memory', 'history', '--kind', kind, '--last', '100'], wid=wid)['entries']


a, b = [call(['start', '--new-task'])['work_id'] for _ in range(2)]
for wid in (a, b):
    call(['memory', 'save'], dict(objective='clock-bound task', constraints=[], stage='work',
         unresolved=['unfinished'], evidenceRefs=[], next='continue'), wid)
    refused = call(['memory', 'save', '--merge'],
                   {'unresolved_done': [{'index': 0}]}, wid, expected=1)
    assert refused['reason'].startswith('evidence_required'), refused

for sid, wid, ms, failed in [('clock-a1', a, 1000, True), ('clock-a2', a, 2000, False),
                             ('clock-b', b, 8000, False)]:
    payload = dict(session_id=sid, cwd=str(work), tool_name='Bash', duration_ms=ms,
                   tool_input={'command': 'python3 -m unittest -q'})
    if failed:
        payload.update(hook_event_name='PostToolUseFailure', error='Exit code 1\nRan 3 tests\nFAILED (failures=1)\n')
    else:
        payload['tool_response'] = {'stderr': 'Ran 3 tests\nOK\n', 'exit_code': 0}
    call(['hook', 'post-tool'], payload, wid)

call(['hook', 'post-tool'], dict(session_id='clock-conflict', cwd=str(work), work_id=b,
     tool_name='Bash', duration_ms=64000, tool_input={'command': 'python3 -m unittest -q'},
     tool_response={'stderr': 'Ran 3 tests\nOK\n', 'exit_code': 0}), a)
before = report(a)
check('explicit_clock_fixture_cost', before['cost']['verification_runs'] == 2
      and before['cost']['verification_time_s'] == 3.0
      and sorted(v['outcome'] for v in before['verifications']) == ['fail', 'pass'])
check('unassigned_clock_fixture_retained_separately', any(e['session'] == 'clock-conflict'
      and e['attribution'] == 'unassigned' for e in before['unassigned']['entries']))
ledger = prefix / 'ledger/projections.jsonl'
(prefix.parent / 'ledger-before-clock-injection.jsonl').write_bytes(ledger.read_bytes())
rows = [json.loads(s) for s in ledger.read_text().splitlines()]
assert {r.get('work_id') for r in rows if r.get('kind') == 'refusal'} >= {a, b}
for row in rows:
    if row.get('kind') == 'checkpoint':
        row['ts'] = '2099-01-01T00:00:00Z'
    elif row.get('kind') == 'refusal':
        row['ts'] = '2000-01-01T00:00:00Z'
ledger.write_text(''.join(json.dumps(r) + '\n' for r in rows))
after = report(a)
check('explicit_cost_survives_root_clock_rollback', after['cost'] == before['cost']
      and after['verifications'] == before['verifications'])
check('explicit_history_survives_root_clock_rollback', len(history(a, 'verification')) == 2)
check('explicit_refusals_survive_root_clock_rollback', len(history(a, 'refusal')) == 1
      and len(history(b, 'refusal')) == 1)
check('other_task_cost_is_not_swept', report(b)['cost']['verification_time_s'] == 8.0
      and report(b)['cost']['verification_runs'] == 1)
check('default_keeps_legacy_time_window', report()['cost']['verification_runs'] == 0
      and history(None, 'verification') == [] and history(None, 'refusal') == [])

# Rebuild metadata from each retimed source, exercising the existing single
# log owner. An invalid origin string is retained; missing event UTC is unknown.
for stamp in ('2000-01-01T00:00:00Z', None):
    for sid in ('clock-a1', 'clock-a2'):
        directory = prefix / 'sessions' / sid
        path = directory / 'events.jsonl'
        events = [json.loads(s) for s in path.read_text().splitlines()]
        for event in events:
            origin = event.get('_cord_session')
            if origin:
                event['ts'] = stamp or 'unknown-utc'
                for key in ('started', 'recovered_at'):
                    if key in origin:
                        origin[key] = event['ts']
            elif stamp:
                event['ts'] = stamp
            else:
                event.pop('ts', None)
        path.write_text(''.join(json.dumps(e) + '\n' for e in events))
        (directory / 'meta.json').unlink(missing_ok=True)
    current = report(a)
    check('explicit_cost_same_second' if stamp else 'explicit_cost_without_utc',
          current['cost'] == before['cost'] and current['process']['sessions'] == 2
          and len(history(a, 'verification')) == 2)
    if stamp is None:
        check('unknown_event_time_is_not_epoch_zero', all(v['at'] is None for v in current['verifications']))

# Synthetic integer durations enter through the native hook; report, export,
# close and its ledger summary must conserve milliseconds before displaying s.
def millisecond_case(name, samples, seconds, *, split=False, after=None, full='python3 -m unittest -q'):
    config = work / '.cord/verify.json'
    if full is None:
        config.unlink(missing_ok=True)
    else:
        config.write_text(json.dumps({'commands': {'all': {'run': full, 'scope': 'full'}}}))
    subprocess.run(['git', 'add', '-A', '--', '.cord/verify.json'], cwd=work, check=True, capture_output=True)
    subprocess.run(['git', 'commit', '--quiet', '--allow-empty', '-m', 'synthetic timing ' + name],
                   cwd=work, check=True, capture_output=True)
    wid = call(['start', '--new-task'])['work_id']
    call(['memory', 'save'], dict(objective='synthetic timing', constraints=[], stage='work',
         unresolved=[], evidenceRefs=[], next='close'), wid)
    for index, (ms, kind) in enumerate(samples):
        sid = 'ms-%s-%d' % (name, index if split else 0)
        if index == after:
            call(['hook', 'post-tool'], dict(session_id=sid, cwd=str(work), tool_name='Edit',
                 tool_input={'file_path': str(work / 'f')}), wid)
        payload = dict(session_id=sid, cwd=str(work), tool_name='Bash',
                       tool_input={'command': 'python3 -m unittest -q'},
                       tool_response={'stderr': 'Ran 3 tests\nOK\n', 'exit_code': 0})
        if ms is not None:
            payload['duration_ms'] = ms
        if kind == 'partial':
            payload['tool_input']['run_in_background'] = True
        elif kind == 'unknown':
            payload['tool_response'].pop('exit_code')
        call(['hook', 'post-tool'], payload, wid)
        if kind == 'legacy':
            directory = prefix / 'sessions' / sid
            path = directory / 'events.jsonl'
            events = [json.loads(line) for line in path.read_text().splitlines()]
            next(e for e in reversed(events) if e.get('kind') == 'tool').pop('duration_status')
            path.write_text(''.join(json.dumps(e) + '\n' for e in events))
            (directory / 'meta.json').unlink(missing_ok=True)
    current = report(wid)
    cost = current['cost']
    total = sum(ms for ms, kind in samples if kind == 'complete')
    iteration = sum(ms for ms, kind in samples[:after or 0] if kind == 'complete')
    expected = dict(verification_time_ms=total, iteration_verification_time_ms=iteration,
                    final_verification_time_ms=total - iteration,
                    full_suite_time_ms=None if full is None else total if full == 'python3 -m unittest -q' else 0)
    check(name + '_report_exact_ms', all(cost[k] == v for k, v in expected.items())
          and cost['verification_time_s'] == seconds)
    target = prefix.parent / ('ms-' + name + '.jsonl')
    call(['--work-id', wid, 'memory', 'export', '--experience', '--with-text', str(target)], wid=wid)
    exported = [json.loads(line) for line in target.read_text().splitlines()]
    check(name + '_export_exact_ms', len(exported) == 1
          and exported[0]['task']['work_id'] == wid
          and exported[0]['cost']['verification_time_ms'] == total
          and exported[0]['cost']['verification_time_s'] == seconds
          and current['process']['sessions'] == (len(samples) if split else 1))
    closed = call(['memory', 'close'], wid=wid)
    rows = [json.loads(line) for line in (prefix / 'ledger/projections.jsonl').read_text().splitlines()]
    row = next(r for r in reversed(rows) if r.get('kind') == 'task_report')
    check(name + '_close_and_ledger_exact_ms', closed['result'] == 'pass'
          and row['capsule_sha256'] == current['work']['capsule_sha256']
          and all(closed['task_report'][k] == row['report'][k] == v for k, v in expected.items()))
    return current, exported[0]

for ms, seconds in ((49, 0.0), (50, 0.1), (51, 0.1), (31449, 31.4), (31450, 31.5), (31451, 31.5)):
    millisecond_case('boundary-%d' % ms, [(ms, 'complete')], seconds)
samples = [(ms, 'complete') for ms in (11152, 11227, 9071)]
current, exported = millisecond_case('cross-session', samples, 31.5, split=True, after=1)
check('subsets_display_independently', current['cost']['iteration_verification_time_s'] == 11.2
      and current['cost']['final_verification_time_s'] == 20.3
      and current['cost']['full_suite_time_s'] == 31.5)
for name, values, full in (('reordered', list(reversed(samples)), 'python3 -m unittest -q'),
                           ('undeclared-full', samples, None), ('unrun-full', samples, 'pytest -q')):
    current, _ = millisecond_case(name, values, 31.5, full=full)
    if name != 'reordered':
        check(name + '_seconds', current['cost']['full_suite_time_s'] == (None if full is None else 0.0))
current, exported = millisecond_case('unknown-zero', [(0, 'complete'), (321, 'partial'),
    (777, 'unknown'), (888, 'legacy'), (None, 'invalid'), (-1, 'invalid'), (1.5, 'invalid'),
    (2**64, 'invalid')], 0.0)
cost = exported['cost']
check('unknown_and_partial_not_complete_subtotals', current['cost']['verification_incomplete_time_runs'] == 7
      and cost['verification_partial_time_ms'] == 321 and cost['verification_partial_calls'] == 1
      and cost['verification_unknown_calls'] == 6 and cost['verification_unknown_time_ms'] is None
      and cost['wall_s'] is None and cost['tokens'] is None)
check('unknown_valid_numbers_stay_unknown', sorted(v['duration_ms'] for v in current['verifications']
      if isinstance(v['duration_ms'], int) and v['duration_status'] == 'unknown') == [777, 888])
raw_durations = [e.get('duration_ms') for segment in exported['segments'] for e in segment['content']
                 if e.get('kind') == 'tool' and e.get('name') == 'Bash']
check('raw_invalid_durations_retained', raw_durations == [0, 321, 777, 888, None, -1, 1.5, 2**64])
PY
then ok=$((ok+1)); else bad=$((bad+1)); fi

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
