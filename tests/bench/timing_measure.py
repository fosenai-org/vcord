#!/usr/bin/env python3
"""Segmented timing, with qualified business outcomes and private raw evidence.

A quiescent prefix is copied and fully compared before path relocation. Every
sample gets a writable clone; capsules stay byte-identical. External evidence
locators may still refuse after relocation: refusal is NOT successful latency.
Use save_success_seeded / mcp_save_success_seeded for a separately labelled
new-task save on the copied historical load, not the original task's lineage.

MCP startup, initialized request/response and full lifecycle are separate.
MCP save/verify first select the task using memory_start outside their timer.
All raw requests, responses, stderr (including complete traces) and preparation
are private local artifacts. Never upload the output directory to a PR.

Example: timing_measure.py --source-prefix <quiescent prefix> --workspace <git>
 --entry-root <matching package or checkout> --native-dir <pair>
 --out <new local directory> --runs 10 --mcp
 --only start_json,mcp_memory_start,save_success_seeded,mcp_save_success_seeded
Page cache is uncontrolled; fresh copies do not mean cold cache. No model calls.
"""
import argparse
import collections
import json
import math
import os
from pathlib import Path
import statistics
import sys
import time

from timing_snapshot import clone, digest, install_entry, install_pair, inventory, modes, relocate, separate
from timing_transport import MCP, cli

COMMANDS = {
    'start_json': (['--json', 'start'], None),
    'start_hook': (['start', '--hook'], 'hook'),
    'post_tool_read': (['hook', 'post-tool'], 'post_read'),
    'post_tool_bash': (['hook', 'post-tool'], 'post_bash'),
    'save_merge': (['--json', 'memory', 'save', '--merge'], 'save'),
    'save_success_seeded': (['--json', 'memory', 'save', '--merge'], 'save'),
    'start_agent': (['start', '--agent'], None),
    'report_json': (['--json', 'memory', 'report'], None),
}
MCP_TOOLS = {'mcp_memory_start': 'memory_start', 'mcp_memory_save': 'memory_save',
             'mcp_verify': 'verify', 'mcp_save_success_seeded': 'memory_save'}


def payload(kind, work):
    base = {'session_id': 'w4-measure', 'cwd': str(work)}
    if kind == 'hook':
        return json.dumps(dict(base, hook_event_name='SessionStart', source='startup'))
    if kind in ('post_read', 'post_bash'):
        bash = kind == 'post_bash'
        return json.dumps(dict(base, hook_event_name='PostToolUse', tool_name='Bash' if bash else 'Read',
            tool_input={'command': 'python3 -m unittest -q'} if bash else {'file_path': str(work / 'README.md')},
            tool_response={'stdout': 'Ran 3 tests in 0.01s\n\nOK\n', 'stderr': '', 'exit_code': 0} if bash else {'ok': True},
            duration_ms=4200 if bash else 5))
    return json.dumps({'stage_note': 'measurement run'}) if kind == 'save' else None


def traces(stderr):
    found = []
    for line in stderr.splitlines():
        if '"schema":"cord-plg-timing/' in line:
            try:
                found.append(json.loads(line))
            except ValueError:
                found.append({'invalid': True, 'raw': line})
    return found


def trace_issues(t):
    issues = []
    if not isinstance(t, dict) or t.get('schema') != 'cord-plg-timing/v1':
        return ['missing_or_invalid_trace']
    for key, expected in [('complete', True), ('truncated', False), ('open_spans', 0),
                          ('dropped_spans', 0), ('children_dropped', 0)]:
        if t.get(key) != expected:
            issues.append(key)
    if not isinstance(t.get('total_us'), (float, int)) or not t.get('spans'):
        issues.append('missing_timing')
    for s in t.get('spans', []):
        if any(not isinstance(s.get(k), (float, int)) for k in ('dur_us', 'exclusive_us', 'start_us')):
            issues.append('unclosed_span')
    for child in t.get('children', []):
        if child.get('status') != 'present':
            issues.append('child_' + str(child.get('status')))
        issues.extend('child:' + x for x in trace_issues(child.get('trace')))
    return issues


def flatten(t, prefix=''):
    rows = [(prefix + s['name'], s.get('dur_us'), s.get('exclusive_us')) for s in t.get('spans', [])]
    for i, child in enumerate(t.get('children', [])):
        if isinstance(child.get('trace'), dict):
            rows.extend(flatten(child['trace'], prefix + f'child{i}:'))
    return rows


def business(value, mcp=False):
    if not isinstance(value, dict):
        return False, 'missing_object'
    if mcp:
        if 'error' in value:
            return False, 'rpc_error'
        value = value.get('result')
        if not isinstance(value, dict) or value.get('isError') is True:
            return False, 'tool_error'
        value = value.get('structuredContent')
        if not isinstance(value, dict):
            return False, 'missing_structured_content'
    result = value.get('result')
    return result in ('pass', 'ready', 'ok'), str(result or value.get('reason_class', 'unknown_result'))


def load():
    return {'at': time.time(), 'load_avg': list(os.getloadavg()),
            'scope': 'load average only; memory and IO uncontrolled'}


def stat(values):
    if not values:
        return None
    v = sorted(values)
    return {'n': len(v), 'p50': statistics.median(v), 'p95_nearest_rank': v[math.ceil(.95 * len(v)) - 1],
            'min': v[0], 'max': v[-1]}


def summarize(samples):
    passed = [s for s in samples if s['status'] == 'pass']
    by = {}
    for sample in passed:
        # Sum repeated invocations WITHIN each request first, never pool calls
        # from requests with different invocation counts as independent samples.
        per = {}
        for name, dur, excl in sample['rows']:
            row = per.setdefault(name, [0, 0, 0])
            row[0] += dur; row[1] += excl; row[2] += 1
        for name, row in per.items():
            by.setdefault(name, []).append(row)
    failed = [s for s in samples if s['status'] != 'pass']
    return {'status_counts': dict(collections.Counter(s['status'] for s in samples)),
            'successful_outer_us': stat([s['outer_us'] for s in passed]),
            'unsuccessful_outer_us': stat([s['outer_us'] for s in failed if s.get('outer_us') is not None]),
            'failure_reasons': dict(collections.Counter(s['business_reason'] for s in failed)),
            'startup_initialize_us': stat([s['startup_initialize_us'] for s in passed if 'startup_initialize_us' in s]),
            'lifecycle_us': stat([s['lifecycle_us'] for s in passed if 'lifecycle_us' in s]),
            'trace_total_us': stat([s['trace_total_us'] for s in passed]),
            'spans_per_request': {name: {'inclusive_us': stat([r[0] for r in rows]),
                                        'exclusive_us': stat([r[1] for r in rows]),
                                        'invocations': stat([r[2] for r in rows])} for name, rows in sorted(by.items())},
            'accounting': 'inclusive ancestors and descendants overlap; child clocks separate; never add their totals'}


def cli_result(meta, evidence, require_json):
    try:
        value = json.loads((evidence / 'stdout').read_text())
    except (ValueError, UnicodeError):
        value = None
    if meta.get('transport_error') or meta['returncode'] != 0:
        return False, str((value or {}).get('reason_class', meta.get('transport_error') or 'exit_nonzero'))
    if require_json:
        return business(value)
    # Text/host-hook entry: zero exit and no explicit hook error. Its trace is
    # independently required below; this is not proof of a model's behaviour.
    if isinstance(value, dict) and (value.get('error') or value.get('result') in ('failed', 'fail')):
        return False, 'hook_error'
    return True, 'process_success'


def seed(prefix, work, evidence):
    """New explicit task, prepared through official APIs; never repair capsules."""
    meta = cli(prefix, work, ['--json', 'start', '--new-task'], None, evidence / 'select')
    if not cli_result(meta, evidence / 'select', True)[0]:
        raise ValueError('new task preparation failed')
    value = json.loads((evidence / 'select/stdout').read_text())
    work_id = value.get('work_id')
    if not work_id:
        raise ValueError('new task missing id')
    args = ['--json', '--work-id', work_id, 'memory', 'save', '--merge']
    body = json.dumps({'objective': 'Isolated save measurement', 'next': 'measure save', 'stage_note': 'seed'})
    meta = cli(prefix, work, args, body, evidence / 'save')
    if not cli_result(meta, evidence / 'save', True)[0]:
        raise ValueError('seed save failed')
    return work_id


def sample_call(copy, work, name, evidence, timeout, work_id=None):
    is_mcp = name in MCP_TOOLS
    seeded = name in ('save_success_seeded', 'mcp_save_success_seeded')
    if seeded:
        work_id = seed(copy, work, evidence / 'preparation')
    selection = ['--work-id', work_id] if work_id else []
    target = evidence / 'target'
    if not is_mcp:
        args, kind = COMMANDS[name]
        if kind in ('post_read', 'post_bash'):
            prep = evidence / 'preparation/session_start'
            prepared = cli(copy, work, selection + ['start', '--hook'], payload('hook', work), prep, timeout)
            if not cli_result(prepared, prep, False)[0]:
                raise ValueError('hook session preparation failed')
        meta = cli(copy, work, selection + args, payload(kind, work), target, timeout)
        ok, reason = cli_result(meta, target, '--json' in args)
        all_traces = traces((target / 'stderr').read_text(errors='replace'))
        t = all_traces[0] if len(all_traces) == 1 else {}
    else:
        tool = MCP_TOOLS[name]
        args = dict(workspace=str(work))
        if work_id:
            args['work_id'] = work_id
        host = MCP(copy, work, target, timeout)
        meta, ok, reason, call = {}, False, 'not_called', None
        try:
            meta['startup_initialize_us'] = host.initialize()
            if tool != 'memory_start':
                setup = host.tool('memory_start', args)
                if not business(setup['response'], True)[0]:
                    raise ValueError('task selection failed before target')
            targs = dict(args)
            if tool == 'memory_save':
                targs['stage_note'] = 'measurement run'
            elif tool == 'verify':
                targs.update(command='true', timeout_s=30)
            call = host.tool(tool, targs)
            meta['outer_us'] = call['outer_us']
            ok, reason = business(call['response'], True)
        except (ValueError, TimeoutError, OSError) as exc:
            meta['transport_error'] = str(exc)
            reason = str(exc)
        finally:
            meta.update(host.close())
        meta['boundary'] = 'initialized_connection_request_to_matching_response'
        all_traces = traces((target / 'stderr').read_text(errors='replace'))
        # All completed tool calls (including setup) must correspond one-to-one
        # to trace lines. Do not mistake a setup trace for the measured call.
        calls = [c for c in host.calls if c['method'] == 'tools/call']
        t = all_traces[-1] if call and len(all_traces) == len(calls) else {}
        if t.get('context') != 'mcp ' + tool:
            t = {}
        if meta['returncode'] != 0 or meta.get('shutdown_error'):
            ok, reason = False, 'server_exit_or_shutdown_failed'
    issues = trace_issues(t)
    record = dict(meta, business_success=ok, business_reason=reason, trace_issues=issues,
                  status='pass' if ok and not issues else ('inconclusive' if ok else 'failed'),
                  trace_total_us=t.get('total_us'), rows=flatten(t), trace_count=len(all_traces),
                  scenario='new_explicit_task_on_copied_history' if seeded else 'selected_original_task_on_relocated_copy',
                  work_id=work_id, evidence=str(evidence))
    (evidence / 'result.json').write_text(json.dumps(record, indent=1))
    return record


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for key in ('source-prefix', 'workspace', 'native-dir', 'out'):
        ap.add_argument('--' + key, type=Path, required=True)
    ap.add_argument('--compare-native-dir', type=Path)
    ap.add_argument('--entry-root', type=Path, required=True, help='matching package or checkout with bin/ and policies/')
    ap.add_argument('--compare-entry-root', type=Path)
    ap.add_argument('--runs', type=int, default=10)
    ap.add_argument('--mcp', action='store_true')
    ap.add_argument('--only', help='comma-separated known commands; seeded saves are separate scenarios')
    ap.add_argument('--work-id')
    ap.add_argument('--timeout', type=float, default=300)
    ap.add_argument('--max-load', type=float, default=8)
    ap.add_argument('--keep-going', action='store_true', help='retain failures and continue (default: stop after first unsuccessful sample)')
    a = ap.parse_args()
    if bool(a.compare_native_dir) != bool(a.compare_entry_root):
        ap.error("comparison requires both --compare-native-dir and --compare-entry-root")
    names = list(COMMANDS) + (list(MCP_TOOLS) if a.mcp else [])
    if a.only:
        names = a.only.split(',')
    if a.runs < 1 or a.timeout <= 0 or not names or any(n not in COMMANDS and n not in MCP_TOOLS for n in names):
        ap.error('positive runs/timeout and known command names required')
    source, out, work = a.source_prefix.expanduser().absolute(), a.out.absolute(), a.workspace.resolve()
    # Check every symlink including root before resolve/copy/chmod.
    if source.resolve() != source or out.resolve() != out:
        ap.error('use physical paths, without symlink components')
    separate(source, out)
    out.mkdir(parents=True, exist_ok=False, mode=0o700)
    groups, failed, stop_early = {}, False, False
    pairs = [('A', a.native_dir.resolve())] + ([('B', a.compare_native_dir.resolve())] if a.compare_native_dir else [])
    entries = {'A': a.entry_root.resolve(), 'B': a.compare_entry_root.resolve() if a.compare_entry_root else None}
    pair_sha = {label: digest(native / 'cord-plg-native') for label, native in pairs}
    try:
        snapshot = out / 'snapshot'
        original = clone(source, snapshot)
        (out / 'snapshot-inventory.json').write_text(json.dumps(original, sort_keys=True))
        modes(snapshot, False)
        frozen = inventory(snapshot)
        for run in range(a.runs):
            # Alternate pair order to avoid always giving B a warmed filesystem.
            for label, native in (pairs if run % 2 == 0 else list(reversed(pairs))):
                for name in names:
                    tag = f'{run:02d}-{label}-{name}'
                    evidence, copy = out / 'evidence' / tag, out / 'runs' / tag
                    evidence.mkdir(parents=True)
                    clone(snapshot, copy)
                    modes(copy, True)
                    changes = relocate(copy, source)
                    (evidence / 'relocations.json').write_text(json.dumps(changes))
                    entry_inventory = install_entry(copy, entries[label])
                    (evidence / "entry-inventory.json").write_text(json.dumps(entry_inventory, sort_keys=True))
                    install_pair(copy, native)
                    if digest(copy / 'bin/cord-plg-native') != pair_sha[label]:
                        raise ValueError('candidate native changed between samples')
                    before = load()
                    try:
                        sample = sample_call(copy, work, name, evidence, a.timeout, a.work_id)
                    except (ValueError, OSError) as exc:
                        sample = {'status': 'failed', 'business_reason': str(exc), 'outer_us': None, 'rows': []}
                    sample.update(run=run, arm=label, command=name, native_sha256=pair_sha[label], load_before=before, load_after=load(),
                                  load_above_advisory=before['load_avg'][0] > a.max_load)
                    # Full-copy records and raw outputs stay local, including failures.
                    sample['raw_files'] = {str(p.relative_to(evidence)): digest(p) for p in sorted(evidence.rglob('*')) if p.is_file() and p.name != 'result.json'}
                    (evidence / 'result.json').write_text(json.dumps(sample, indent=1))
                    with (out / 'samples.jsonl').open('a') as f:
                        f.write(json.dumps(sample) + '\n')
                    groups.setdefault(f'{label}:{name}', []).append(sample)
                    print(json.dumps({'sample': tag, 'status': sample['status'], 'reason': sample['business_reason']}), flush=True)
                    if sample['status'] != 'pass':
                        failed = True
                        if not a.keep_going:
                            stop_early = True
                            break
                if stop_early:
                    break
            if stop_early:
                break
        if inventory(snapshot) != frozen:
            raise ValueError('read-only baseline changed')
        # Detect source changes, but never restore/overwrite a live writer's data.
        if inventory(source) != original:
            raise ValueError('source changed during measurement; causal isolation not established')
    except (ValueError, OSError) as exc:
        failed = True
        (out / 'error.json').write_text(json.dumps({'error': str(exc)}))
    summary = {'schema': 'cord-w4-timing-measure/v2', 'result': 'failed' if failed else 'pass',
               'requested_runs': a.runs, 'commands': names, 'stopped_early': stop_early,
               'native_sha256': pair_sha,
               'groups': {k: summarize(v) for k, v in groups.items()},
               'scope': 'quiescent-copy check (not atomic snapshot); single writer; page cache/load uncontrolled; no model calls; verify command true is transport-only'}
    (out / 'summary.json').write_text(json.dumps(summary, indent=1))
    print(json.dumps({'result': summary['result'], 'out': str(out)}))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
