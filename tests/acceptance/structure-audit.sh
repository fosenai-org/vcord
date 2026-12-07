#!/bin/sh
# W5 step 6: `memory audit-structure` and memory_start(details:{field:
# structure_audit}) read the relations in force at one capsule and name
# risks with today's rules. They write nothing, approve nothing and lift
# nothing; a risk is a question for the user, an empty list is not proof.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/structure-audit.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home" "$BOX/work/docs" "$BOX/work/src"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=structure-audit\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
git -C "$BOX/work" init -q; git -C "$BOX/work" config user.email t@example.invalid; git -C "$BOX/work" config user.name t
printf 'x\n' >"$BOX/work/docs/a.md"; printf 'y\n' >"$BOX/work/src/m.py"; git -C "$BOX/work" add -A; git -C "$BOX/work" commit -qm fixture
python3 -B - "$BOX" <<'PY'
import hashlib, json, os, shutil, subprocess, sys
from pathlib import Path
b = Path(sys.argv[1]); p = b / 'prefix'; w = b / 'work'; cli = str(p / 'bin/cord-plg'); checks = []
env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
env.update(HOME=str(p / 'home'), CORD_PLG_PREFIX=str(p), CORD_PLG_HOST='claude-code')
def check(name, ok, detail=None):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ('' if ok or detail is None else ' ' + json.dumps(detail, ensure_ascii=False, default=str)[:600]), flush=True)
def run(args, data=None):
    r = subprocess.run([cli, *args], cwd=w, env=env, input=json.dumps(data) if data is not None else '', text=True, capture_output=True, timeout=120)
    try: return r.returncode, json.loads(r.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError): return r.returncode, {'raw': r.stdout, 'stderr': r.stderr}
def hook(sub, sid, **payload):
    return run(['hook', sub], dict(session_id=sid, cwd=str(w), **payload))[1]
def start(sid):
    return run(['start', '--hook'], dict(session_id=sid, cwd=str(w), hook_event_name='SessionStart', source='startup'))[1]
def prompt(sid, text):
    hook('user-prompt', sid, hook_event_name='UserPromptSubmit', prompt=text)
def display(sid, delta, message):
    out = hook('message-display', sid, hook_event_name='MessageDisplay', turn_id='t-1', message_id=message, index=0, final=True, delta=delta)
    return (out.get('hookSpecificOutput') or {}).get('displayContent') if isinstance(out, dict) else None
def save(data):
    return run(['--json', 'memory', 'save', '--merge'], data)
def saved(sid, data, use):
    rc, reply = save(data)
    if rc == 0 and reply.get('result') == 'pass':
        hook('post-tool', sid, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save', tool_use_id=use,
             tool_input={'workspace': str(w)}, tool_response={'structuredContent': reply})
    return rc, reply
def selected():
    return run(['--json', 'start'])[1].get('continuation', {}).get('capsule_sha256')
def capsule(sha):
    return json.loads((p / 'workspace-checkpoints' / sha[7:] / 'capsule.json').read_text())
def structure():
    cur = selected()
    return capsule(cur).get('structure', {}) if cur else {}
def rel(rid):
    return next((r for r in structure().get('relations', []) if r['id'] == rid), {})
def revision():
    return structure().get('revision', 0)
def delta(*changes):
    return {'structure_delta': {'read_revision': revision(), 'changes': list(changes)}}
def audit():
    return run(['--json', 'memory', 'audit-structure'])
def row(report, rid):
    return next((r for r in report.get('relations', []) if r['id'] == rid), {})
def store_fingerprint():
    h = hashlib.sha256()
    for f in sorted((p / 'workspace-checkpoints').rglob('*')):
        if f.is_file():
            h.update(str(f.relative_to(p)).encode()); h.update(f.read_bytes())
    return h.hexdigest()

# --- Relations registered on today's rules: a verified boundary and a
# requirement from the user's complete words carry no risk.
sid = 's6-main'
start(sid)
prompt(sid, 'Keep the public API stable.')
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Public API stays stable', 'quote': 'Keep the public API stable.'}), 'u-1')
assert rc == 0 and rel('r1.1')['accepted'] == 'accepted', rel('r1.1')
prompt(sid, 'Do not modify docs/.')
rc, r = saved(sid, delta({'kind': 'boundary', 'text': 'Do not modify docs/', 'quote': 'Do not modify docs/.', 'paths': ['docs/']}), 'u-1b')
assert rc == 0 and rel('r2.1')['accepted'] == 'accepted' and rel('r2.1')['mapping']['status'] == 'verified', rel('r2.1')
rc, a = audit()
check('audit_runs_read_only', rc == 0 and a.get('result') == 'pass' and a.get('writes') == 'none' and a.get('complete') is True, a)
check('audit_names_rule_and_capsule', a.get('rule') == 'structure-audit/v1' and a.get('capsule_sha256') == selected()
      and a.get('rules', {}).get('boundary_map') == 'boundary-map/v1' and a.get('rules', {}).get('prompt_source') == 'prompt-source/v1'
      and a.get('work_id') == (run(['--json', 'start'])[1].get('task') or {}).get('work_id'), a)
check('clean_relations_have_no_risk', row(a, 'r1.1').get('risk') == [] and row(a, 'r2.1').get('risk') == [] and a.get('concerns') == []
      and row(a, 'r1.1')['source'].get('class_now') == 'user' and row(a, 'r2.1').get('mapping') == 'verified', a)
check('audit_scope_counts_only_relations_in_force', a.get('scope') == {'relations': 2, 'accepted': 2, 'unknown': 0}, a)

# --- D4: the agent proposed, Cord displayed it, the user said 同意. In force
# by confirmation; its first source is the agent's and that is no risk.
rc, r = saved(sid, delta({'kind': 'requirement', 'text': 'Add half a day to the estimate'}), 'u-2')
req = f'r{revision()}.1'
shown = display(sid, f'My reading.\n\nCord proposal: {req}\n', 'm-prop')
prompt(sid, '同意')
rc, x = saved(sid, delta({'op': 'approve', 'target': req, 'quote': '同意'}), 'u-3')
assert rc == 0 and rel(req).get('interpretation') == 'user_confirmed', x
rc, a = audit()
check('user_confirmed_by_approval_is_not_a_risk', rc == 0 and row(a, req).get('risk') == [] and row(a, req).get('interpretation') == 'user_confirmed'
      and row(a, req)['source'].get('kind') == 'agent' and row(a, req).get('confirmed', {}).get('method') == 'approval'
      and row(a, req)['confirmed'].get('source_now', {}).get('class') == 'user', a)

# Scoped confirmation must not be replaced by any other identical answer.
prompt(sid, '同意')
rc, repeated = audit()
check('scoped_confirmation_survives_repeated_answer', row(repeated, req).get('risk') == [] and row(repeated, req).get('unknown') is None, repeated)
start('s6-other-answer'); prompt('s6-other-answer', '同意')
rc, repeated = audit()
check('scoped_confirmation_survives_cross_session_same_text', row(repeated, req).get('risk') == [] and row(repeated, req).get('unknown') is None, repeated)
source = rel(req)['confirmed']['source']; source_log = p/'sessions'/source['session']/'events.jsonl'
original = source_log.read_bytes(); lines = original.decode().splitlines(); damaged = json.loads(lines[source['line']-1])
damaged['text'] = 'Different instruction.'; damaged['sha256'] = 'sha256:' + hashlib.sha256(damaged['text'].encode()).hexdigest()
lines[source['line']-1] = json.dumps(damaged); source_log.write_text('\n'.join(lines)+'\n')
rc, misplaced = audit()
check('scoped_confirmation_never_borrows_another_answer', row(misplaced, req).get('risk') == ['source_unlocatable'], misplaced)
source_log.write_bytes(original)
# Removing disposable views must not cause the audit to repopulate any file.
for path in (p/'sessions').glob('*/.validated-v1.json'): path.unlink()
shutil.rmtree(p/'workspace-checkpoints'/'.task-generation-v1', ignore_errors=True)
def prefix_fingerprint():
    return {str(f.relative_to(p)): hashlib.sha256(f.read_bytes()).hexdigest() for f in p.rglob('*')
            if f.is_file() and f.relative_to(p).parts[0] not in ('bin','home')}
fp_all = prefix_fingerprint(); rc, cold = audit()
check('cold_cli_audit_leaves_sources_views_and_ledger_unchanged', rc == 0 and cold.get('result') == 'pass' and prefix_fingerprint() == fp_all, cold)

# --- A proposal left proposed is not in force: not audited. A revoked one neither.
rc, r = saved(sid, delta({'kind': 'suggestion', 'text': 'Rename the helper'}), 'u-4')
sug = f'r{revision()}.1'
rc, a = audit()
check('proposed_relations_are_outside_the_audit', rc == 0 and row(a, sug) == {} and a['scope']['relations'] == 4 and a['scope']['accepted'] == 3, a)

# --- The original record of an accepted relation is gone (its session was
# removed): source_unlocatable, named, never silently clean. The audit does
# not lift it; the user may, with their own line.
s2 = 's6-gone'
start(s2)
prompt(s2, 'Keep logs quiet.')
rc, r = saved(s2, delta({'kind': 'requirement', 'text': 'Logs stay quiet', 'quote': 'Keep logs quiet.'}), 'u-5')
gone = f'r{revision()}.1'
assert rc == 0 and rel(gone)['accepted'] == 'accepted', r
rc, before = audit()
check('locatable_source_is_clean_before_removal', rc == 0 and row(before, gone).get('risk') == [], before)
shutil.rmtree(p / 'sessions' / s2)
fp = store_fingerprint(); sel = selected()
rc, a = audit()
check('missing_source_is_source_unlocatable', rc == 0 and a.get('result') == 'pass' and row(a, gone).get('risk') == ['source_unlocatable']
      and row(a, gone)['source'].get('class_now') is None, a)
concern = next((c for c in a.get('concerns', []) if c['id'] == gone), {})
check('advice_is_the_users_line_not_an_action', concern == {'id': gone, 'risk': ['source_unlocatable'], 'unknown': None}
      and 'lift rX.Y' in a.get('advice', '') and 'structure_source_unlocatable' in a.get('advice', '')
      and rel(gone)['accepted'] == 'accepted', [concern, a.get('advice')])
check('audit_writes_nothing', store_fingerprint() == fp and selected() == sel and revision() == structure()['revision'], [fp, sel])
# As the advice warns: the save refuses to lift what it cannot locate; the
# audit did not promise otherwise, and the relation stays as it was.
prompt(sid, f'lift {gone}')
rc, x = saved(sid, delta({'op': 'revoke', 'target': gone, 'quote': f'lift {gone}'}), 'u-6')
check('lift_of_an_unlocatable_source_is_refused_as_the_advice_warns', rc != 0 and 'structure_source_unlocatable' in json.dumps(x)
      and rel(gone).get('accepted') == 'accepted', x)

# --- A record that cannot be read is unknown, and an unknown row makes the
# whole audit inconclusive: a partial read never shows "no risk".
s3 = 's6-broken'
start(s3)
prompt(s3, 'Prefer small commits.')
rc, r = saved(s3, delta({'kind': 'requirement', 'text': 'Small commits', 'quote': 'Prefer small commits.'}), 'u-7')
broken = f'r{revision()}.1'
log = p / 'sessions' / s3 / 'events.jsonl'
log.write_bytes(log.read_bytes() + b'{not json\n')
rc, a = audit()
# One unreadable log makes every cold read uncertain: a record may or may
# not be in it, so no row with a recorded source is reported clean.
check('unreadable_source_is_unknown_and_inconclusive', a.get('result') == 'inconclusive' and a.get('complete') is False
      and row(a, broken).get('unknown') == 'source_unreadable' and row(a, broken).get('risk') == []
      and any(c['id'] == broken and c.get('unknown') == 'source_unreadable' for c in a.get('concerns', []))
      and a['scope']['unknown'] >= 1 and all(r.get('unknown') == 'source_unreadable' for r in a['relations'] if r['source'].get('prompt_sha256')), a)

# --- CLI arguments: no --fresh, no extra arguments.
rc1, x1 = run(['--json', 'memory', 'audit-structure', '--fresh'])
rc2, x2 = run(['--json', 'memory', 'audit-structure', 'extra'])
check('audit_cli_takes_no_arguments', rc1 != 0 and rc2 != 0, [x1, x2])

# --- MCP: the same audit through details, at the same capsule, paged by
# whole rows; a stale capsule is refused; an ordinary start does not run it.
cli_rc, cli_full = audit()
menv = dict(env, CORD_PLG_MCP_TOOLS='core')
mp = subprocess.Popen([cli, 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=w, env=menv)
n = [0]
def rpc(method, params=None):
    n[0] += 1
    mp.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': n[0], 'method': method, 'params': params or {}}) + '\n'); mp.stdin.flush()
    return json.loads(mp.stdout.readline())
def call(name, args):
    return rpc('tools/call', {'name': name, 'arguments': args}).get('result', {})
rpc('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'acceptance', 'version': '0'}})
mp.stdin.write(json.dumps({'jsonrpc': '2.0', 'method': 'notifications/initialized'}) + '\n'); mp.stdin.flush()
st = call('memory_start', {'workspace': str(w)}).get('structuredContent', {})
cap = st.get('task', {}).get('capsule_sha256') or st.get('continuation', {}).get('capsule_sha256')
check('ordinary_start_does_not_run_the_audit', st.get('result') == 'ready' and 'structure_audit' not in json.dumps(st) and cap == cli_full.get('capsule_sha256'), st)
full = call('memory_start', {'workspace': str(w), 'details': {'field': 'structure_audit', 'capsule_sha256': cap, 'max_bytes': 16384}})
mf = full.get('structuredContent', {})
strip = lambda rows: [{k: r.get(k) for k in ('id', 'kind', 'interpretation', 'risk', 'unknown', 'mapping')} for r in rows]
check('mcp_audit_equals_cli_at_the_same_capsule', mf.get('rule') == 'structure-audit/v1' and mf.get('capsule_sha256') == cli_full.get('capsule_sha256')
      and strip(mf.get('relations', [])) == strip(cli_full.get('relations', [])) and mf.get('result') == cli_full.get('result')
      and mf.get('delivered', {}).get('next_from') is None and mf['delivered']['total'] == len(cli_full['relations']), [mf, cli_full])
pages = []; frm = 0; observation = None; wire_pages = []
for _ in range(10):
    q={'field':'structure_audit','capsule_sha256':cap,'from':frm,'max_bytes':4096}
    if observation: q['observation_sha256']=observation
    wire=call('memory_start',{'workspace':str(w),'details':q});wire_pages.append(wire);pg=wire.get('structuredContent',{})
    observation=pg.get('observation_sha256')
    pages.append(pg)
    if pg.get('delivered', {}).get('next_from') is None: break
    frm = pg['delivered']['next_from']
ids = [r['id'] for pg in pages for r in pg.get('relations', [])]
check('mcp_pages_are_whole_rows_at_one_capsule', len(pages) > 1 and ids == [r['id'] for r in cli_full['relations']]
      and all(pg.get('capsule_sha256') == cap and pg.get('rule') == 'structure-audit/v1' and len(json.dumps(pg, separators=(',', ':'), ensure_ascii=False).encode()) <= 4096 for pg in pages)
      and all(len(json.dumps(wire,ensure_ascii=False,separators=(',',':')).encode())<=4096 for wire in wire_pages)
      and all(pg['delivered']['from'] + pg['delivered']['count'] == (pg['delivered']['next_from'] or pg['delivered']['total']) for pg in pages), [len(pages), ids])
stale = call('memory_start', {'workspace': str(w), 'details': {'field': 'structure_audit', 'capsule_sha256': 'sha256:' + '0' * 64}})
check('mcp_audit_refuses_a_stale_capsule', stale.get('isError') is True and 'refresh memory_start' in json.dumps(stale), stale)
bad = call('memory_start', {'workspace': str(w), 'details': {'field': 'structure_audit', 'capsule_sha256': cap, 'offset': 3}})
check('mcp_audit_rejects_byte_offsets', bad.get('isError') is True, bad)
mp.stdin.close(); mp.wait(timeout=30)
check('mcp_audit_wrote_nothing', selected() == cli_full.get('capsule_sha256'), selected())

# A successful page always advances and the complete MCP result fits.
# The earlier session is repaired only inside this disposable fixture.
log.write_bytes(log.read_bytes().removesuffix(b'{not json\n'))
rc, clean = audit()
# Controlled old shape: production-verified capsule + original sources. No
# product bypass, no modifications to the original immutable capsule.
legacy_words=['好的','Do not modify src/ unless the build fails.','cap budget at 6 CNY','Keep old public names stable.']
for words in legacy_words: prompt(sid,words)
original_cap = selected(); legacy = capsule(original_cap)
for relation in legacy['structure']['relations']:
    if relation['id'] == 'r2.1':
        relation.pop('mapping', None); relation.pop('interpretation', None)
    if relation['id'] == 'r1.1':
        relation['text'] = 'Ship later'; relation['source'] = {'kind':'user','quote':'同意','prompt_sha256':'sha256:'+hashlib.sha256('同意'.encode()).hexdigest()}
        relation.pop('interpretation', None)
    if relation['id'] == req:
        relation.pop('confirmed',None); relation.pop('interpretation',None)
# Historical accepted shapes that today's add would keep proposed/refuse.
legacy['structure']['revision']=99
for legacy_index,(kind,text,words,paths) in enumerate([
    ('requirement','Ship on Friday',legacy_words[0],None),
    ('boundary',legacy_words[1],legacy_words[1],['src/']),
    ('requirement','cap budget at 7 CNY',legacy_words[2],None),
    ('requirement',legacy_words[3],legacy_words[3],None),
],1):
    legacy['structure']['relations'].append({'id':f'r99.{legacy_index}','kind':kind,'text':text,
        'source':{'kind':'user','quote':words,'prompt_sha256':'sha256:'+hashlib.sha256(words.encode()).hexdigest()},
        'target':None,'scope':None,'paths':paths,'accepted':'accepted','applicable':True,
        'inapplicable_reason':None,'stale_reasons':[],'since_revision':99,'depends_on':[],'next_edge':0})
raw = (json.dumps(legacy, ensure_ascii=False, sort_keys=True, separators=(',',':'))+'\n').encode()
legacy_sha = 'sha256:'+hashlib.sha256(raw).hexdigest(); store=p/'workspace-checkpoints'; leaf=store/legacy_sha[7:]/'capsule.json'
leaf.parent.mkdir(mode=0o700); leaf.write_bytes(raw); leaf.chmod(0o600)
pointers=[]
for f in store.rglob('*.json'):
    try: v=json.loads(f.read_text())
    except (ValueError,OSError): continue
    if v.get('schema_version')=='cord-plg-workspace-checkpoint-pointer/v1' and v.get('capsule_sha256')==original_cap:
        pointers.append((f,f.read_bytes()));v.update(capsule_sha256=legacy_sha,capsule_path=str(leaf));f.write_text(json.dumps(v)+'\n');f.chmod(0o600)
assert pointers
before=prefix_fingerprint(); rc, legacy_report=audit()
check('legacy_valid_capsule_uses_the_real_audit_reader', rc==0 and legacy_report.get('capsule_sha256')==legacy_sha, legacy_report)
check('legacy_unmapped_boundary_is_reported', 'boundary_unmapped' in row(legacy_report,'r2.1').get('risk',[]),legacy_report)
check('legacy_material_accepted_relation_is_reported', row(legacy_report,req).get('risk')==['source_material'],legacy_report)
check('legacy_ambiguous_answer_stays_unknown', row(legacy_report,'r1.1').get('unknown')=='source_ambiguous',legacy_report)
check('legacy_answer_source_is_reported_at_real_entry','quote_is_answer' in row(legacy_report,'r99.1').get('risk',[]),legacy_report)
check('legacy_conditional_mapping_uses_full_original','text_conditional' in row(legacy_report,'r99.2').get('risk',[]) and any(r.startswith('mapping_would_fail:') for r in row(legacy_report,'r99.2').get('risk',[])),legacy_report)
check('legacy_numeric_mismatch_is_reported_at_real_entry','numeric_text_mismatch' in row(legacy_report,'r99.3').get('risk',[]),legacy_report)
check('legacy_clean_relation_is_not_rejected_for_age',row(legacy_report,'r99.4').get('risk')==[] and row(legacy_report,'r99.4').get('unknown') is None,legacy_report)
check('legacy_audit_does_not_rewrite_format_or_sources', prefix_fingerprint()==before)
for f, contents in pointers: f.write_bytes(contents)
# Long but legal UTF-8 quote forces a retry; never return empty success.
words='模块保持稳定。'+('保持现有接口兼容并核对返回结果。'*28)
prompt(sid,words);rc,reply=saved(sid,delta({'kind':'requirement','text':'Keep the module stable','quote':words}),'long-audit');assert rc==0,reply
rc, clean=audit();cap=clean['capsule_sha256'];last=len(clean['relations'])-1
mp=subprocess.Popen([cli,'mcp'],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=w,env=menv)
rpc('initialize',{'clientInfo':{'name':'audit-test','version':'1'}})
call('memory_start',{'workspace':str(w)})
def audit_page(frm=0,budget=4096,observation=None):
    q={'field':'structure_audit','capsule_sha256':cap,'from':frm,'max_bytes':budget}
    if observation is not None:q['observation_sha256']=observation
    return call('memory_start',{'workspace':str(w),'details':q})
before=prefix_fingerprint();first=audit_page(0,4096); first_data=first.get('structuredContent',{})
check('mcp_audit_has_no_start_or_cache_publication',prefix_fingerprint()==before)
obs=first_data.get('observation_sha256')
check('audit_pages_bind_source_observation',isinstance(obs,str) and obs==clean.get('observation_sha256'),first)
check('complete_mcp_audit_result_obeys_budget',len(json.dumps(first,ensure_ascii=False,separators=(',',':')).encode())<=4096,first)
small=audit_page(last,2048,obs);sd=small.get('structuredContent',{});needed=sd.get('needed_bytes',0)
check('oversized_whole_audit_row_returns_needed_bytes',small.get('isError') is True and 2048<needed<=16384 and 'delivered' not in sd,small)
if 2048<needed<=16384:
    retry=audit_page(last,needed,obs);rd=retry.get('structuredContent',{})
    check('audit_budget_retry_returns_the_whole_row',rd.get('delivered',{}).get('count')==1 and rd['relations'][0]['source']['quote']==words and len(json.dumps(retry,ensure_ascii=False,separators=(',',':')).encode())<=needed,retry)
else: check('audit_budget_retry_returns_the_whole_row',False,small)
missing=audit_page(last,16384)
check('audit_continuation_requires_observation',missing.get('isError') is True and 'observation_sha256' in json.dumps(missing),missing)
# Relevant source append/removal also invalidates observation without a save.
prompt(sid,'One more original instruction.')
added=audit_page(last,16384,obs)
check('audit_rejects_source_append_at_same_capsule',added.get('isError') is True and 'audit observation changed' in json.dumps(added),added)
obs=audit_page(0,16384).get('structuredContent',{}).get('observation_sha256')
other=p/'sessions'/'s6-other-answer';moved=b/'retained-other-answer';other.rename(moved)
removed=audit_page(last,16384,obs)
check('audit_rejects_source_removal_at_same_capsule',removed.get('isError') is True and 'audit observation changed' in json.dumps(removed),removed)
moved.rename(other)
obs=audit_page(0,16384).get('structuredContent',{}).get('observation_sha256')
# Capsule remains unchanged while a relevant source log becomes unreadable.
log.write_bytes(log.read_bytes()+b'{not json\n')
changed=audit_page(last,16384,obs)
check('audit_rejects_mixed_source_pages_at_same_capsule',changed.get('isError') is True and 'audit observation changed' in json.dumps(changed),changed)
refreshed=audit_page(0,16384).get('structuredContent',{})
check('audit_refresh_names_the_unreadable_session',refreshed.get('result')=='inconclusive' and any(i.get('session')==s3 and i.get('reason')=='session_log_unreadable' and i.get('line') for i in refreshed.get('incomplete',[])),refreshed)
check('audit_advice_does_not_claim_new_proposal_lifts_old', 'does not lift the old relation' in refreshed.get('advice',''),refreshed)
mp.stdin.close();mp.wait(timeout=30)

# The installed Claude Code loading point runs the server in compact mode:
# the audit page must reach the model whole there too (found on the real host).
log.write_bytes(log.read_bytes().removesuffix(b'{not json\n'))
rc, clean = audit(); cap = clean['capsule_sha256']; last = len(clean['relations']) - 1
mp = subprocess.Popen([cli, 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=w, env=dict(menv, CORD_PLG_MCP_DETAIL='compact'))
rpc('initialize', {'clientInfo': {'name': 'audit-test', 'version': '1'}})
st = call('memory_start', {'workspace': str(w)}).get('structuredContent', {})
compact_page = audit_page(0, 16384).get('structuredContent', {})
check('compact_host_receives_whole_audit_page', st.get('result') == 'ready' and compact_page.get('command') == 'structure_audit'
      and compact_page.get('rule') == 'structure-audit/v1' and [r['id'] for r in compact_page.get('relations', [])] == [r['id'] for r in clean['relations']]
      and compact_page.get('observation_sha256') == clean.get('observation_sha256'), compact_page)
compact_small = audit_page(last, 2048, compact_page.get('observation_sha256'))
cs = compact_small.get('structuredContent', {})
check('compact_host_receives_audit_budget_error', compact_small.get('isError') is True and cs.get('command') == 'structure_audit'
      and cs.get('result') == 'budget_too_small' and 2048 < cs.get('needed_bytes', 0) <= 16384, compact_small)
mp.stdin.close(); mp.wait(timeout=30)

print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}')
sys.exit(0 if all(checks) else 1)
PY
