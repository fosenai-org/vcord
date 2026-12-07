# Executed by timing-flag.sh with the same pair and fixture helpers. No new runner.
# F1/F3: business success and refusal both survive a broken diagnostic sink.
def native_probe(timing, cwd, broken):
    root = box / 'on'
    env = dict(os.environ, CORD_PLG_PREFIX=str(root / 'prefix'), HOME=str(root / 'prefix/home'),
               CORD_PLG_TIMING='1' if timing else '0')
    args = [str(root / 'prefix/bin/cord-plg-native'), '--prefix', str(root / 'prefix'), '--mode', 'json', 'start']
    if not broken:
        return subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True, timeout=30)
    rd, wr = os.pipe(); os.close(rd)
    try:
        return subprocess.run(args, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=wr, text=True, timeout=30)
    finally:
        os.close(wr)

nongit = box / 'nongit'; nongit.mkdir()
for label, cwd, expected in [('success', box / 'on/work', 0), ('refusal', nongit, 1)]:
    runs = [native_probe(on, cwd, broken) for on, broken in [(False, False), (False, True), (True, False), (True, True)]]
    check('broken_stderr_preserves_' + label, all(p.returncode == expected for p in runs)
          and len({normalize(p.stdout, box / 'on') for p in runs}) == 1,
          [(p.returncode, len(p.stdout)) for p in runs])
    trace = json.loads(runs[2].stderr)
    check('trace_outcome_' + label, trace['complete'] == (expected == 0), trace)

# True execution and save, not merely a memory_start protocol call. A single
# communicate() drains stderr while receiving the whole sequence (no pipe stall).
def mcp_sequence(root, on, detail, broken=False):
    work = root / 'work'
    env = dict(os.environ, CORD_PLG_PREFIX=str(root / 'prefix'), HOME=str(root / 'prefix/home'),
               CORD_PLG_MCP_DETAIL=detail, CORD_PLG_TIMING='1' if on else '0')
    ops = [('memory_start', {'workspace': str(work)}),
           ('memory_save', {'workspace': str(work), 'fields': {'objective': 'timing equivalence',
             'constraints': ['keep boundary'], 'unresolved': ['review outcome'], 'stage': 'working',
             'evidenceRefs': [], 'next': 'inspect'}}),
           ('memory_start', {'workspace': str(work)}),
           ('verify', {'workspace': str(work), 'command': 'printf timing-check', 'fresh': True}),
           ('memory_save', {'workspace': str(work), 'stage_note': 'verified'}),
           ('memory_start', {'workspace': 'relative'}),
           ('verify', {'workspace':str(work),'command':'exit 3','fresh':True}),
           ('verify', {'workspace':str(work),'command':'exec sleep 2','timeout_s':1,'fresh':True})]
    msgs = [dict(jsonrpc='2.0', id=i+1, method='tools/call', params={'name':n,'arguments':a})
            for i, (n,a) in enumerate(ops)]
    kwargs = dict(cwd=work, env=env, input=''.join(json.dumps(m)+'\n' for m in msgs), text=True, timeout=90, stdout=subprocess.PIPE)
    if broken:
        rd, wr = os.pipe(); os.close(rd)
        try:
            p = subprocess.run([str(root / 'prefix/bin/cord-plg'), 'mcp'], stderr=wr, **kwargs)
        finally:
            os.close(wr)
    else:
        p = subprocess.run([str(root / 'prefix/bin/cord-plg'), 'mcp'], stderr=subprocess.PIPE, **kwargs)
    (root / 'responses.jsonl').write_text(p.stdout)
    (root / 'traces.jsonl').write_text(p.stderr or '')
    replies = [json.loads(l) for l in p.stdout.splitlines()]
    return p, replies

def reply_projection(replies, root):
    # Explicit volatile runtime metadata only; application fields/booleans and
    # all nested response keys remain. Correlation is checked independently.
    volatile = {'duration_ms', 'elapsed_ms', 'admitted_ms', 'wall_ms', 'pid', 'start_ns', 'end_ns', 'bytes'}
    def scrub(v):
        if isinstance(v, dict):
            return {k: '<runtime>' if k in volatile and isinstance(x, (int,float)) else scrub(x) for k,x in v.items()}
        if isinstance(v, list): return [scrub(x) for x in v]
        if isinstance(v, str):
            try:
                embedded = json.loads(v)
            except (ValueError, TypeError):
                embedded = None
                first, sep, rest = v.partition('\n')
                if sep:
                    try:
                        first_json = json.loads(first)
                    except ValueError:
                        first_json = None
                    if isinstance(first_json, (dict,list)):
                        return json.dumps(scrub(first_json),sort_keys=True) + '\n' + scrub(rest)
            if isinstance(embedded, (dict,list)):
                return json.dumps(scrub(embedded),sort_keys=True)
            v = re.sub(r'(verify (?:pass|fail): exit -?\d+(?: — timed out)? \([^,\n]+, )\d+( ms\))', r'\1<runtime>\2', v)
            return re.sub(r'mcp-[0-9a-f]{32}', 'mcp-session', normalize(v, root))
        return v
    # Shared normalization map over whole structured responses retains repeated
    # digests. Text carries short display prefixes; compare it by the same map.
    projection = normalize(json.dumps(scrub(replies),sort_keys=True), root)
    (root/'normalized.txt').write_text(projection)
    return projection

for detail in ('full', 'compact'):
    results = []
    for label, on, broken in [('off', False, False), ('on', True, False), ('broken', True, True)]:
        root = box / ('mcp-' + detail + '-' + label)
        shutil.copytree(snapshot, root, symlinks=True)
        p, replies = mcp_sequence(root, on, detail, broken)
        results.append((root, p, replies))
    check('mcp_three_tools_and_broken_pipe_' + detail, all(p.returncode == 0 and len(rs) == 8
          and all(isinstance(r.get('result'),dict) and isinstance(r['result'].get('structuredContent'),dict) and not r['result'].get('isError') for r in rs[:5])
          and rs[3]['result']['structuredContent']['result'] == 'pass'
          and rs[5].get('result',{}).get('isError')
          and all(r.get('result',{}).get('structuredContent',{}).get('result') == 'fail' for r in rs[6:]) for _,p,rs in results))
    # Check relevant durable fields against exact values, including values in
    # hook state (the base sequence compares complete records above).
    for root,p,rs in results:
        caps = [json.loads(f.read_text()) for f in (root/'prefix/workspace-checkpoints').glob('*/capsule.json')]
        check('mcp_saved_fields_' + detail + '_' + root.name.rsplit('-',1)[1], any(
            c['fields']['constraints'].get('value') == ['keep boundary']
            and c['fields']['unresolved'].get('value') == ['review outcome']
            and c['fields']['stage'].get('value') == 'verified' for c in caps))
    off, on, broken = results
    projections = [reply_projection(rs,root) for root,_,rs in results]
    check('mcp_responses_equivalent_' + detail, len(set(projections)) == 1,
          first_difference(projections[0],projections[1]) if projections[0] != projections[1] else first_difference(projections[0],projections[2]))
    traces = [json.loads(l) for l in on[1].stderr.splitlines()]
    check('mcp_failure_trace_' + detail, len(traces) == 8 and all(not t['complete'] for t in traces[5:]))
    check('mcp_child_trace_visible_' + detail, len(traces) == 8 and all(
        any(c.get('status') == 'present' and c.get('trace',{}).get('spans')
            and t['spans'][c['wait_span']]['name'] == 'mcp.subprocess'
            for c in t.get('children', [])) for t in [traces[0], traces[1], traces[4]]))
    check('diagnostics_never_enter_tool_body_' + detail,
          all('cord-plg-timing/' not in p.stdout for _,p,_ in results))
    check('mcp_off_no_diagnostic_' + detail, not off[1].stderr)
    # Operation/task lineage must agree across responses within each run; do not
    # erase the work id and accidentally accept attribution to another task.
    check('mcp_attribution_stays_on_selected_task_' + detail, all(
        len(rs) >= 5 and all(r.get('result',{}).get('structuredContent',{}).get('task_context',{}).get('work_id') for r in rs[2:5])
        and len({r['result']['structuredContent']['task_context']['work_id'] for r in rs[2:5]}) == 1
        for _,_,rs in results))

# Recursive same-clock parent arithmetic; child-process times are NOT added.
def arithmetic(t):
    spans = t['spans']
    for s in spans:
        if s['dur_us'] is None: return False
        kids = [k for k in spans if k['parent'] == s['id']]
        if s['exclusive_us'] != s['dur_us'] - sum(k['dur_us'] for k in kids): return False
        if any(k['start_us'] < s['start_us'] or k['start_us'] + k['dur_us'] > s['start_us'] + s['dur_us'] for k in kids): return False
    return all(arithmetic(c['trace']) for c in t.get('children', []) if c.get('status') == 'present')
check('exclusive_arithmetic_across_processes', all(arithmetic(t) for t in parsed.values()) and all(arithmetic(t) for t in traces))

# Failed child without a trace is reported as missing, never invented zero time.
root = box / 'missing-child'; shutil.copytree(snapshot, root, symlinks=True)
# The child reads its request before it fails: one that exits without reading
# can make the parent's write fail before the exit code is known.
wrapper = root / 'child.sh'; wrapper.write_text('#!/bin/sh\ncat > /dev/null\nexit 2\n'); wrapper.chmod(0o700)
env = dict(os.environ, CORD_PLG_PREFIX=str(root/'prefix'), HOME=str(root/'prefix/home'),
           CORD_PLG_TIMING='1', CORD_PLG_MCP_NATIVE=str(wrapper))
request = dict(jsonrpc='2.0',id=1,method='tools/call',params={'name':'memory_start','arguments':{'workspace':str(root/'work')}})
p = subprocess.run([str(root/'prefix/bin/cord-plg'),'mcp'],cwd=root/'work',env=env,input=json.dumps(request)+'\n',capture_output=True,text=True,timeout=30)
t = json.loads(p.stderr); reply = json.loads(p.stdout)
check('missing_child_trace_is_not_zero', not t['complete'] and bool(t.get('children')) and t['children'][0]['status'] == 'missing'
      and t['children'][0]['exit_code'] == 2 and t['children'][0]['trace'] is None and reply['result']['isError'])
