#!/usr/bin/env python3
"""Isolated repository task consumers, through the real CLI/MCP/hook entries.
No host subscription or production prefix is used. Keep failed transcripts.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import select
import subprocess
import time


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--native-dir', type=Path, required=True)
    ap.add_argument('--output', type=Path, required=True)
    a = ap.parse_args()
    root = Path(__file__).resolve().parents[3]
    out = a.output.resolve(); out.mkdir(parents=True, exist_ok=False)
    prefix = out / 'prefix'; home = prefix / 'home'; home.mkdir(parents=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith(('CORD_PLG_', 'PLG_TEST_'))}
    env.update(HOME=str(home), CORD_PLG_PREFIX=str(prefix),
               PLG_TEST_NATIVE_DIR=str(a.native_dir.resolve()),
               GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
    subprocess.run(['sh', '-eu', '-c', '''ROOT=$1; PREFIX=$2
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=repo-consumers\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
''', 'setup', str(root), str(prefix)], env=env, check=True, timeout=120)
    cli = str(prefix / 'bin/cord-plg'); checks = []; calls = []; connections = []
    def check(name, ok, detail=None):
        checks.append(dict(name=name, pass_=bool(ok), detail=detail if not ok else None))
        print(('ok ' if ok else 'not ok ') + name + ((' '+str(detail)[:1200]) if not ok else ''), flush=True)
    def run(ws, argv, payload=None):
        p = subprocess.run([str(v) for v in argv], cwd=ws, env=env, text=True,
                           input=json.dumps(payload) if payload is not None else None,
                           capture_output=True, timeout=180)
        try: value = json.loads(p.stdout)
        except ValueError: value = dict(text=p.stdout, stderr=p.stderr)
        calls.append(dict(argv=[str(v) for v in argv], cwd=str(ws), exit=p.returncode, value=value, stderr=p.stderr))
        return p.returncode, value
    def hook(ws, sid, kind, **extra):
        return run(ws, [cli, 'hook', kind], dict(session_id=sid, cwd=str(ws), **extra))
    def hook_start(ws, sid, wid=None):
        argv = [cli] + (['--work-id', wid] if wid else []) + ['start', '--hook']
        return run(ws, argv, dict(session_id=sid, cwd=str(ws), hook_event_name='SessionStart'))
    def save(ws, payload, wid=None):
        return run(ws, [cli, '--json']+(['--work-id',wid] if wid else [])+['memory','save','--merge'], payload)
    def cap(receipt):
        return json.loads(Path(receipt['capsule_locator'].removeprefix('file://')).read_text())
    def rows(sid):
        path = prefix / 'sessions' / sid / 'events.jsonl'
        return [json.loads(s) for s in path.read_text().splitlines()] if path.exists() else []
    def sc(result): return result.get('structuredContent', {})
    class Conn:
        def __init__(self, ws, detail):
            self.ws = ws; self.i = 0
            self.stderr = (out / ('mcp-'+str(len(connections))+'.stderr')).open('w')
            self.p = subprocess.Popen([cli,'mcp'], cwd=ws,
                env=dict(env, CORD_PLG_MCP_DETAIL=detail), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=self.stderr, text=True)
            connections.append(self)
            self.rpc('initialize',dict(protocolVersion='2025-06-18',capabilities={},clientInfo=dict(name='acceptance',version='0')))
            self.p.stdin.write(json.dumps(dict(jsonrpc='2.0',method='notifications/initialized'))+'\n');self.p.stdin.flush()
        def rpc(self, method, params):
            self.i += 1; msg=dict(jsonrpc='2.0',id=self.i,method=method,params=params)
            self.p.stdin.write(json.dumps(msg)+'\n'); self.p.stdin.flush()
            if not select.select([self.p.stdout],[],[],180)[0]: raise TimeoutError('MCP response deadline')
            line = self.p.stdout.readline()
            result=json.loads(line) if line else dict(dead=True)
            calls.append(dict(mcp=len(connections),request=msg,reply=result))
            return result
        def call(self, name, **args): return self.rpc('tools/call',dict(name=name,arguments=args)).get('result',{})
        def close(self):
            if self.p.poll() is None:
                self.p.stdin.close()
                try:self.p.wait(timeout=30)
                except subprocess.TimeoutExpired:self.p.terminate();self.p.wait(timeout=30)
            self.stderr.close()
    def init_repo(path):
        path.mkdir()
        for args in [('init','-q'),('config','user.name','fixture'),('config','user.email','fixture@example.invalid')]:
            subprocess.run(['git','-C',str(path),*args],env=env,check=True,capture_output=True)
        (path/'f').write_text('fixture\n')
        for args in [('add','f'),('-c','commit.gpgsign=false','commit','-qm','fixture')]:
            subprocess.run(['git','-C',str(path),*args],env=env,check=True,capture_output=True)
    work=out/'a'; peer=out/'b'; init_repo(work)
    subprocess.run(['git','-C',str(work),'worktree','add','-qb','peer',str(peer)],env=env,check=True,capture_output=True)
    fields=dict(objective='shared task',constraints=[],stage='progress',unresolved=[],evidenceRefs=[],next='continue')
    try:
        rc, receipt=run(work,[cli,'--json','memory','save'],fields);assert rc==0,receipt
        hook_start(work,'before-a')
        hook(work,'before-a','user-prompt',hook_event_name='UserPromptSubmit',prompt='Keep the public API stable.')
        rc, receipt=save(work,dict(structure_delta=dict(read_revision=0,changes=[dict(kind='requirement',text='API stable',quote='Keep the public API stable.')])));assert rc==0,receipt
        relation=cap(receipt)['structure']['relations'][-1]['id']
        hook(work,'before-a','user-prompt',hook_event_name='UserPromptSubmit',prompt='Drop the API requirement.')
        rc, receipt=save(work,dict(structure_delta=dict(read_revision=1,changes=[dict(op='revoke',target=relation,quote='Drop the API requirement.')])));assert rc==0,receipt
        old=Conn(work,'full'); started=old.call('memory_start',workspace=str(work))
        wid=sc(started).get('task_context',{}).get('work_id');assert wid,started
        before=old.call('memory_save',stage_note='before registration',report=True)
        report=sc(before).get('user_report',{})
        check('original_report_provided',not before.get('isError') and bool(report.get('text_sha256')),before)
        # A real accepted request before registration; repeated at B must not launch twice.
        command="printf 'once\\n' >> verification-count"
        request=old.call('verify',operation='submit',request_id='before-registration',command=command,timeout_s=120)
        handle=sc(request).get('continuation',{}).get('execution_id');assert handle,request
        for _ in range(120):
            done=old.call('verify',operation='query',execution_id=handle,workspace=str(work),work_id=wid)
            if sc(done).get('continuation',{}).get('execution_complete'):break
            time.sleep(.1)
        check('original_worker_finished',sc(done).get('result')=='pass',done)
        hook(work,'before-a','post-tool',hook_event_name='PostToolUse',tool_name='mcp__cord-memory__verify',tool_use_id='original-verification',tool_input=dict(command=command),tool_response=done)
        ready=out/'worker-ready'; gate=out/'worker-gate'; once=out/'worker-after-registration'
        import shlex
        running_command=f"printf ready > {shlex.quote(str(ready))}; while [ ! -f {shlex.quote(str(gate))} ]; do sleep 0.05; done; printf once >> {shlex.quote(str(once))}"
        active=old.call('verify',operation='submit',request_id='during-registration',command=running_command,timeout_s=300)
        active_id=sc(active).get('continuation',{}).get('execution_id');assert active_id,active
        deadline=time.monotonic()+60
        while not ready.exists() and time.monotonic()<deadline:time.sleep(.05)
        assert ready.exists(),'worker did not reach handshake'
        check('worker_is_running_before_registration',not sc(active).get('continuation',{}).get('execution_complete'),active)
        cancel_ready=out/'cancel-ready'
        cancel_command=f"printf ready > {shlex.quote(str(cancel_ready))}; sleep 120"
        cancellable=old.call('verify',operation='submit',request_id='cancel-registration',command=cancel_command,timeout_s=300)
        cancel_id=sc(cancellable).get('continuation',{}).get('execution_id');assert cancel_id,cancellable
        deadline=time.monotonic()+60
        while not cancel_ready.exists() and time.monotonic()<deadline:time.sleep(.05)
        assert cancel_ready.exists(),'cancellable worker did not reach handshake'
        rc, latest=run(work,[cli,'--json','start']);assert rc==0,latest
        # Native start exposes the selected digest under capsule_sha256.
        head=latest.get('continuation',{}).get('capsule_sha256') or latest.get('capsule_sha256') or sc(before).get('capsule_sha256')
        assert head,latest
        args=[cli,'--json','memory','register-task','--workspace',work,'--work-id',wid,'--expected-capsule',head]
        rc, preview=run(work,[*args,'--dry-run']);assert rc==0,preview
        rc, registered=run(work,[*args,'--apply-plan',preview['plan_sha256']]);assert rc==0,registered
        gate.write_text('release\n')
        for _ in range(120):
            active_done=old.call('verify',operation='query',execution_id=active_id,workspace=str(work),work_id=wid)
            if sc(active_done).get('continuation',{}).get('execution_complete'):break
            time.sleep(.1)
        check('running_worker_survives_registration_once',sc(active_done).get('continuation',{}).get('execution_complete') and once.read_text()=='once',active_done)
        cancelled=old.call('verify',operation='cancel',execution_id=cancel_id,workspace=str(work),work_id=wid)
        for _ in range(120):
            cancel_done=old.call('verify',operation='query',execution_id=cancel_id,workspace=str(work),work_id=wid)
            if sc(cancel_done).get('continuation',{}).get('execution_complete'):break
            time.sleep(.1)
        check('registration_keeps_original_cancel_handle',not cancelled.get('isError') and sc(cancel_done).get('cancelled') is True,cancel_done)
        migrated=old.call('memory_save' ,stage_note='old connection after registration')
        check('old_default_connection_requires_explicit_reselection',migrated.get('isError') and 'task_registration_reselect_required' in json.dumps(migrated),migrated)
        reselected=old.call('memory_start',workspace=str(work),work_id=wid)
        check('explicit_reselection_preserves_original_task',not reselected.get('isError') and sc(reselected).get('task_context',{}).get('work_id')==wid,reselected)
        hook(work,'before-a','post-tool',hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='source-reselect',tool_input=dict(workspace=str(work),work_id=wid),tool_response=reselected)
        rc,fresh=run(work,[cli,'--json','start','--fresh']);assert rc==0,fresh
        after=old.call('memory_save',stage_note='still original task')
        check('new_default_does_not_steal_old_connection',not after.get('isError') and sc(after).get('task_context',{}).get('work_id')==wid,after)
        for detail in ['full','compact']:
            other=Conn(peer,detail)
            chosen=other.call('memory_start',workspace=str(peer),work_id=wid)
            check(detail+'_explicit_peer_start',not chosen.get('isError') and sc(chosen).get('task_context',{}).get('work_id')==wid,chosen)
            if detail=='full':
                hook_start(peer,'peer-first',wid)
                hook(peer,'peer-first','post-tool',hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='peer-first-start',tool_input=dict(workspace=str(peer),work_id=wid),tool_response=chosen)
                hook(peer,'peer-first','user-prompt',hook_event_name='UserPromptSubmit',prompt='Preserve the first peer instruction.')
                got=other.call('memory_save',structure_delta=dict(read_revision=2,changes=[dict(kind='requirement',text='Preserve the first peer instruction.',quote='Preserve the first peer instruction.')]))
                check('peer_words_before_first_peer_save_are_usable',not got.get('isError'),got)
                for bad_sid, response, requested_ws in [('failed-start',dict(chosen,isError=True),peer),('wrong-attachment',chosen,work)]:
                    hook(peer,bad_sid,'post-tool',hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id=bad_sid,tool_input=dict(workspace=str(requested_ws),work_id=wid),tool_response=response)
                    state_path=prefix/'hook-state'/(bad_sid+'.json')
                    state=json.loads(state_path.read_text()) if state_path.exists() else {}
                    check(bad_sid+'_does_not_install_binding',state.get('task_binding',{}).get('work_id')!=wid,state)
            got=other.call('memory_save',stage_note='at peer '+detail)
            check(detail+'_save_same_task_at_peer',not got.get('isError') and sc(got).get('task_context',{}).get('work_id')==wid,got)
            duplicate=other.call('verify',operation='submit',request_id='before-registration',command=command,timeout_s=120)
            check(detail+'_old_request_cannot_reexecute_at_peer',duplicate.get('isError') and 'verification_request_conflict' in json.dumps(duplicate),duplicate)
            recovered=other.call('verify',operation='query',execution_id=handle,workspace=str(work),work_id=wid)
            check(detail+'_query_keeps_original_worker_cwd',not recovered.get('isError') and sc(recovered).get('continuation',{}).get('execution_id')==handle,recovered)
        implicit=old.call('memory_start',workspace=str(peer))
        check('connection_does_not_implicitly_jump_location',implicit.get('isError'),implicit)
        explicit=old.call('memory_start',workspace=str(peer),work_id=wid)
        check('bound_connection_keeps_attachment_even_with_same_id',explicit.get('isError') and 'task_context_resource_mismatch' in json.dumps(explicit),explicit)
        saved=old.call('memory_save',stage_note='reattached write')
        check('refused_attachment_change_preserves_original_connection',not saved.get('isError'),saved)
        rc, reread=run(peer,[cli,'--json','--work-id',wid,'memory','report','--report-id',report['text_sha256']])
        check('original_report_retrieved_verbatim_from_peer',rc==0 and reread.get('text')==report.get('text') and reread.get('scope')==report.get('scope'),reread)
        hook_start(peer,'after-b',wid)
        post=hook(peer,'after-b','post-tool',hook_event_name='PostToolUse',tool_name='mcp__cord-memory__memory_start',tool_use_id='peer-start',tool_input=dict(workspace=str(peer),work_id=wid),tool_response=chosen)
        check('post_tool_observes_real_start_receipt',post[0]==0 and any(e.get('start_accepted') is True for e in rows('after-b')),post)
        rc,current=run(peer,[cli,'--json','--work-id',wid,'start']);assert rc==0,current
        # Obtain the exact current capsule through its public receipt.
        rc, current=save(peer,dict(next='source check'),wid);assert rc==0,current
        revision=cap(current)['structure']['revision']
        rc,replay=save(peer,dict(structure_delta=dict(read_revision=revision,changes=[dict(kind='requirement',text='API stable',quote='Keep the public API stable.') ])),wid)
        check('revoked_source_cannot_replay_after_location_change',rc!=0 and 'structure_quote_revoked' in json.dumps(replay),replay)
        hook(peer,'after-b','user-prompt',hook_event_name='UserPromptSubmit',prompt='Keep the output sorted.')
        rc,changed=save(peer,dict(structure_delta=dict(read_revision=revision,changes=[dict(kind='requirement',text='Sorted output',quote='Keep the output sorted.') ])),wid)
        check('peer_original_user_words_authorize_current_task',rc==0,changed)
        if rc==0:
            rel=cap(changed)['structure']['relations'][-1]
            check('peer_source_keeps_physical_session_and_line',rel.get('source',{}).get('session')=='after-b' and isinstance(rel.get('source',{}).get('line'),int),rel)
        hook(work,'before-a','user-prompt',hook_event_name='UserPromptSubmit',prompt='Continue the registered task.')
        check('old_hook_binding_follows_verified_reselection',any(e.get('kind')=='prompt' and e.get('text')=='Continue the registered task.' and e.get('work_id')==wid and e.get('attribution')!='unassigned' for e in rows('before-a')),rows('before-a')[-3:])
        hook(peer,'after-b','post-tool',hook_event_name='PostToolUse',tool_name='Bash',tool_use_id='read-after-selection',tool_input=dict(command='cat f'),tool_response=dict(stdout='fixture\n',stderr='',exit_code=0))
        stopped=hook(peer,'after-b','stop',hook_event_name='Stop',stop_hook_active=False)
        states=[json.loads(p.read_text()) for p in (prefix/'hook-state').glob('*.json')]
        check('stop_after_verified_start_saves_selected_task',stopped[0]==0 and any(x.get('auto_saves',0)>0 for x in states) and 'task_selection_required' not in json.dumps(stopped),stopped)
        check('worker_command_executed_once_at_original_location',(work/'verification-count').read_text()=='once\n' and not (peer/'verification-count').exists())
        # Different attachment/representation must preserve the same source rules.
        rc, page_basis=save(peer,dict(next='snapshot before peer update'),wid);assert rc==0,page_basis
        stale_sha=page_basis['capsule_sha256']
        rc, advanced=save(work,dict(next='advance from original location'),wid);assert rc==0,advanced
        for field in ['unresolved','context','structure_audit']:
            stale=other.call('memory_start',workspace=str(peer),work_id=wid,
                details=dict(field=field,capsule_sha256=stale_sha,max_bytes=16384))
            check('peer_stale_'+field+'_snapshot_refused',stale.get('isError') is True,stale)
        hook(peer,'after-b','user-prompt',hook_event_name='UserPromptSubmit',prompt='Do not modify guarded/.')
        rc, guarded=save(peer,dict(structure_delta=dict(read_revision=cap(advanced)['structure']['revision'],
            changes=[dict(kind='boundary',text='Do not modify guarded/.',quote='Do not modify guarded/.',paths=['guarded/'])])),wid)
        assert rc==0,guarded
        (peer/'guarded').mkdir()
        for name,path,denied in [('registered_boundary',peer/'guarded/f',True),('unrelated_path',peer/'f',False)]:
            decision=hook(peer,'after-b','pre-tool',hook_event_name='PreToolUse',tool_name='Edit',tool_use_id=name,
                tool_input=dict(file_path=str(path),old_string='a',new_string='b'))
            check(name+'_edit_decision',decision[0]==0 and ('"deny"' in json.dumps(decision))==denied,decision)
        alias=out/'a-alias';alias.symlink_to(work,target_is_directory=True)
        sub=work/'subdirectory';sub.mkdir()
        for name,path in [('symlink',alias),('subdirectory',sub)]:
            rc, aliased=run(path,[cli,'--json','--work-id',wid,'start'])
            check(name+'_keeps_repository_task',rc==0 and aliased.get('work_id')==wid,aliased)
        clone=out/'clone'
        subprocess.run(['git','clone','-q',str(work),str(clone)],env=env,check=True,capture_output=True)
        rc,foreign=run(clone,[cli,'--json','--work-id',wid,'start'])
        check('same_commit_other_repository_cannot_select_task',rc!=0,foreign)
        exported=out/'registered-experience.jsonl'
        rc, export=run(peer,[cli,'--json','--work-id',wid,'memory','export','--experience','--with-text',exported])
        check('experience_resolves_original_receipt_at_source_location',rc==0,export)
        if rc==0:
            experience=json.loads(exported.read_text())
            content=[e for segment in experience['segments'] for e in segment.get('content',[])]
            check('experience_contains_both_locations_without_duplicate_execution',
                any(e.get('text')=='Continue the registered task.' for e in content)
                and any(e.get('text')=='Keep the output sorted.' for e in content)
                and sum(e.get('execution_id')==handle for e in experience['executions'])==1,experience)
        # A new explicit Git task is repository-addressed at birth; default stays local.
        rc, born=run(peer,[cli,'--json','start','--new-task']); assert rc==0,born
        born_id=born['work_id']
        rc, seen=run(work,[cli,'--json','--work-id',born_id,'start'])
        check('new_explicit_task_visible_from_sibling',rc==0 and seen.get('work_id')==born_id,seen)
        rc, parent_ready=save(peer,fields,born_id);assert rc==0,parent_ready
        before_id=parent_ready['capsule_sha256']
        rc, child=run(peer,[cli,'--json','--work-id',born_id,'memory','fork'],
            dict(kind='fork',expected_parent=before_id));assert rc==0,child
        child_id=child['work_id']
        rc, moved_child=save(work,dict(next='child continued at other worktree'),child_id)
        check('fork_child_can_continue_at_peer_without_changing_parent',rc==0,moved_child)
        assert rc==0,moved_child
        rc, close_parent=run(peer,[cli,'--json','--work-id',born_id,'memory','close','--carry-over'])
        check('peer_child_still_blocks_parent_completion',rc!=0 and 'child_tasks_not_returned' in json.dumps(close_parent),close_parent)
        rc, joined=run(peer,[cli,'--json','--work-id',born_id,'memory','join'],dict(kind='join',expected_parent=before_id,
            children=[dict(work_id=child_id,capsule_sha256=moved_child['capsule_sha256'])]))
        check('join_keeps_strict_resource_edge',rc!=0 and 'checkpoint_lineage_identity_mismatch' in json.dumps(joined),joined)
        # Only the source worktree goes away; its common Git directory remains.
        peer.rename(out/'removed-b')
        rc, seen=run(work,[cli,'--json','--work-id',born_id,'start'])
        check('deleted_original_worktree_does_not_delete_task',rc==0 and seen.get('continuation',{}).get('capsule_sha256')==before_id,seen)
        rc, written=save(work,dict(next='continue after original worktree removed'),born_id)
        check('save_after_original_worktree_removal',rc==0,written)
        # Isolate lookup complexity from session/chain costs, preserve all samples.
        env['CORD_PLG_TIMING']='1'
        store=prefix/'workspace-checkpoints'
        counts=[]; previous=0
        for size in [0,256,1024]:
            for i in range(previous,size):
                d=store/'repo-selections/v1'/hashlib.sha256(('unrelated-'+str(i)).encode()).hexdigest()
                d.mkdir(mode=0o700,parents=True);(d/'broken').write_text('{broken')
            previous=size
            rc, view=run(work,[cli,'--json','--work-id',born_id,'start'])
            traces=[json.loads(line) for line in calls[-1]['stderr'].splitlines() if line.startswith('{"schema":"cord-plg-timing/')]
            c=traces[-1].get('counters',{}) if traces else {}
            counts.append(c)
            check('unrelated_repository_scale_'+str(size),rc==0 and bool(c) and c.get('selection.entries_enumerated',0)==0,dict(reply=view,counters=c))
        check('exact_lookup_count_independent_of_unrelated_repositories',len({c.get('selection.repo_exact_lookups') for c in counts})==1 and counts[0].get('selection.repo_exact_lookups',0)>0,counts)

    finally:
        for c in connections:c.close()
        (out/'calls.json').write_text(json.dumps(calls,ensure_ascii=False,indent=2)+'\n')
        (out/'checks.json').write_text(json.dumps(checks,ensure_ascii=False,indent=2)+'\n')
    good=sum(x['pass_'] for x in checks);bad=len(checks)-good
    print(f'summary pass={good} failed={bad}')
    return bool(bad)


if __name__=='__main__':raise SystemExit(main())
