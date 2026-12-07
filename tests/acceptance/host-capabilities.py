#!/usr/bin/env python3
"""Installed configuration and native callbacks; no model or host UI claim."""
import argparse
import json
import os
from pathlib import Path
import sys
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tests/eval'))
from standalone_pack import Harness, PROTOCOL


def run(args):
    h = Harness(SimpleNamespace(native=args.native, legacy_native=None,
                               evidence_dir=args.evidence_dir, timeout=90))
    for key in list(h.env):
        if key.startswith('CORD_'):
            h.env.pop(key)
    def require(name, condition, detail=''):
        if not h.check(name, condition, detail):
            raise AssertionError(name + ': ' + str(detail)[:1000])
    def status(label):
        rc, out, err = h.cli_call(label, ['--json', 'doctor'], cwd=h.workspace)
        require(label + ' JSON', rc == 0, err)
        obj = json.loads(out)
        rows = obj['host_capabilities']['capabilities']
        # Two hosts; five capabilities each (W3 N5 adds first_screen).
        require(label + ' ten rows', len(rows) == 10, obj)
        return {(r['host'], r['capability']): r for r in rows}
    completed = False
    try:
        require('pack', h.make_pack())
        for hostdir in ('.claude', '.codex'):
            (h.home / hostdir).mkdir()
        (h.home / '.claude/settings.json').write_text('{"theme":"user"}\n')
        (h.home / '.codex/hooks.json').write_text('{"description":"user"}\n')
        h.setup_workspace()
        rc, out, err = h.call('install', [h.pack / 'install', '--json', '--prefix', h.prefix])
        require('install', rc == 0 and json.loads(out)['result'] == 'pass', err)
        initial = status('configured-only')
        require('configuration is not execution', all(r['configuration']=='pass' and r['runtime']=='not_run' for r in initial.values()), initial)
        points = json.loads((h.prefix / 'loading-points.json').read_text())['points']
        fields = {'objective':'preserve objective', 'constraints':['preserve constraints'],
                  'unresolved':['preserve obligation'], 'next':'preserve next action'}
        for point in points:
            host = point['name']
            commands = point['hook_commands']
            require(host + ' event contract', ('PostToolUseFailure' in commands)==(host=='claude-code'))
            def rpc(label, calls):
                messages = [{'jsonrpc':'2.0','id':1,'method':'initialize','params':{
                    'protocolVersion':PROTOCOL,'capabilities':{},'clientInfo':{'name':'mechanical-contract','version':'1'}}}]
                messages += [{'jsonrpc':'2.0','id':i,'method':'tools/call','params':{
                    'name':name,'arguments':{'workspace':str(h.workspace),**values}}}
                    for i,(name,values) in enumerate(calls,2)]
                rc, out, err = h.call(host+'-'+label, [h.cli,'mcp'], cwd=h.workspace,
                    stdin=('\n'.join(map(json.dumps,messages))+'\n').encode(), env=point['mcp_env'])
                require(label+' MCP exit', rc==0, err)
                replies={r['id']:r for r in map(json.loads,out.splitlines()) if 'id' in r}
                results=[replies[i]['result'] for i in range(2,len(calls)+2)]
                require(label+' native results', all(not r.get('isError') for r in results), results)
                return results
            def hook(event, **values):
                payload={'session_id':host+'-contract','cwd':str(h.workspace),'hook_event_name':event,**values}
                rc, out, err = h.call(host+'-'+event, ['sh','-c',commands[event]], cwd=h.workspace,
                    stdin=json.dumps(payload).encode())
                require(event+' transport', rc==0 and b'native hook:' not in err, err)
                if host=='codex' and event in ('PreCompact','Stop'):
                    require(event+' Codex JSON', isinstance(json.loads(out),dict))
                return out.decode()
            rpc('seed', [('memory_start',{}),('memory_save',{'fields':fields}),
                         ('verify',{'command':'test -f tracked.txt'})])
            restored=hook('SessionStart',source='startup')
            require(host+' startup text', all((v[0] if isinstance(v,list) else v) in restored for v in fields.values()))
            for event in ('PreCompact','Stop'):
                hook('PostToolUse',tool_name='Bash',tool_input={'command':'printf capability-fact'},
                     tool_response={'stdout':'capability-fact','stderr':'','exit_code':0})
                hook(event, **({'trigger':'manual'} if event=='PreCompact' else {'stop_hook_active':False}))
                current=status(host+'-'+event+'-observed')
                cap='compaction_save' if event=='PreCompact' else 'stop_save'
                require(host+' '+cap+' native save',current[(host,cap)]['runtime']=='pass',current[(host,cap)])
                view=rpc('readback-'+event,[('memory_start',{})])[0]
                state=view['structuredContent']
                # The installed host entry carries CORD_PLG_MCP_DETAIL=compact (C2a).
                require(host+' compact host view','view' in state and 'agent_view' not in state,sorted(state))
                text=state['view']
                require(host+' '+event+' four fields',all((v[0] if isinstance(v,list) else v) in text for v in fields.values()),text)
                hook('SessionStart',source='compact' if event=='PreCompact' else 'resume')
            final=status(host+'-final')
            require(host+' all native observations',all(final[(host,c)]['runtime']=='pass' for c in ('tools','automatic_restore','compaction_save','stop_save')),final)
            # W3 N5: the view is recorded apart from the call, as it was.
            require(host+' first screen observed apart',final[(host,'first_screen')]['runtime']=='pass'
                    and final[(host,'first_screen')]['reason']=='view_complete'
                    and final[(host,'tools')]['reason']=='mcp_tool_returned',final)
            hook('Stop',stop_hook_active=True)
            repeated=status(host+'-repeated-stop')
            require(host+' no-op does not erase save',repeated[(host,'stop_save')]['runtime']=='pass',repeated)

        # Failure controls are mechanical; host trust is checked in the host.
        # Refuse publication in a non-writable checkpoint store; restore it
        # afterwards. Reusing an already stopped session would test a no-op.
        failed_session=host+'-refused-save'
        hook('SessionStart',session_id=failed_session,source='startup')
        hook('PostToolUse',session_id=failed_session,tool_name='Bash',tool_input={'command':'printf refused-save-fact'},
             tool_response={'stdout':'refused-save-fact','exit_code':0})
        checkpoint_dir=h.prefix/'workspace-checkpoints'; checkpoint_dir.chmod(0o500)
        try:
            rc,out,err=h.call('refused-native-save',['sh','-c',commands['Stop']],cwd=h.workspace,
                stdin=json.dumps({'cwd':str(h.workspace),'session_id':failed_session,'hook_event_name':'Stop'}).encode())
        finally:
            checkpoint_dir.chmod(0o700)
        rows=status('native-save-refused')
        require('native save failure not green', rows[(host,'stop_save')]['runtime']=='failed',rows)
        config=h.home/'.claude/settings.json'
        good=config.read_bytes(); obj=json.loads(good); obj['disableAllHooks']=True
        config.write_text(json.dumps(obj))
        rows=status('disabled')
        require('disabled not green',rows[('claude-code','stop_save')]['runtime']=='blocked',rows)
        config.write_bytes(good)
        (h.workspace/'tracked.txt').write_text('changed basis\n')
        rows=status('stale-basis')
        require('stale saved basis not green',all(r['runtime']!='pass' for r in rows.values() if r['capability'] not in ('tools','first_screen')),rows)
        (h.workspace/'tracked.txt').write_text('basis\n')
        state=h.prefix/'loading-points.json'; original=state.read_bytes(); modified=json.loads(original)
        modified['points'][0]['host_binding']='f'*64
        state.write_text(json.dumps(modified)); rows=status('old-installation')
        require('wrong generation not green',all(r['runtime']!='pass' for r in rows.values() if r['host']==modified['points'][0]['name']),rows)
        state.write_bytes(original)
        modified=json.loads(original); modified['points'][0]['hook_commands'].pop('PreCompact')
        state.write_text(json.dumps(modified)); rows=status('unsupported-event')
        require('undeclared event not green',rows[(modified['points'][0]['name'],'compaction_save')]['runtime']=='not_applicable',rows)
        state.write_bytes(original)
        rc, out, err = h.cli_call('other-workspace',['--json','doctor'],cwd=h.home)
        require('other workspace not green',rc==0 and all(r['runtime']!='pass' for r in json.loads(out)['host_capabilities']['capabilities']),err)
        config.write_text('{broken')
        rows=status('broken-hook')
        require('broken hook does not mask MCP',rows[('claude-code','tools')]['runtime']=='pass' and rows[('claude-code','stop_save')]['runtime']=='blocked',rows)
        config.write_bytes(good)
        mixed=json.loads(good)
        mixed['hooks']['Stop'][0]['hooks'].append({'type':'command','command':'printf user-handler'})
        config.write_text(json.dumps(mixed))
        rc,out,err=h.call('reinstall',[h.pack/'install','--json','--prefix',h.prefix])
        require('reinstall',rc==0,err)
        hooks=json.loads(config.read_text())['hooks']
        require('no duplicate hooks',all(sum(str(h.prefix) in handler.get('command','') for e in entries for handler in e['hooks'])==1 for entries in hooks.values()))
        require('mixed user handler retained', 'printf user-handler' in config.read_text())
        rc,out,err=h.cli_call('remove',['uninstall','--prefix',h.prefix])
        require('uninstall preserves user content',rc==0 and json.loads(config.read_text())['theme']=='user' and str(h.prefix) not in config.read_text() and 'printf user-handler' in config.read_text(),err)
        completed=True
    finally:
        report={'result':'pass' if completed else 'failed','scope':'installed native callbacks, not actual host dispatch',
                'calls':h.calls,'checks':h.checks,'actual_hosts':0,'upstream_calls':0}
        (h.root/'report.json').write_text(json.dumps(report,indent=2)+'\n')
    print(json.dumps({'result':'pass','checks':len(h.checks),'actual_hosts':0}))


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--native',type=Path,required=True)
    parser.add_argument('--evidence-dir',type=Path,required=True)
    run(parser.parse_args())
