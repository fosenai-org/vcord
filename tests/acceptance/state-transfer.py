#!/usr/bin/env python3
"""Two installed prefixes and local clones; retain receipts; no builds or models.

Run with --pack an existing standalone pack and --out a new directory. All
negative inputs are synthetic Git objects; published capsule files are read only.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shlex
import subprocess
import time
from urllib.parse import unquote, urlparse


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--pack', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    args = parser.parse_args()
    pack = args.pack.resolve(strict=True)
    box = args.out.resolve()
    box.mkdir(parents=True, exist_ok=False)
    checks = []
    began = time.monotonic()
    git_home = box / 'git-home'
    (git_home / '.local/bin').mkdir(parents=True)
    (box / 'tmp').mkdir()
    # Match the existing installed-workflow fixture: no host PATH, bindings,
    # credentials, Git overrides or real host configuration enter this box.
    base_env = dict(HOME=str(git_home), LANG='C', LC_ALL='C',
                    PATH=f'{git_home}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin',
                    XDG_CONFIG_HOME=str(git_home / '.config'),
                    XDG_DATA_HOME=str(git_home / '.local/share'),
                    TMPDIR=str(box / 'tmp'), GIT_CONFIG_NOSYSTEM='1',
                    GIT_CONFIG_GLOBAL='/dev/null', GIT_ALLOW_PROTOCOL='file',
                    PYTHONDONTWRITEBYTECODE='1')
    worlds, envs, clis = {}, {}, {}

    def record(row):
        with (box / 'calls.jsonl').open('a') as out:
            out.write(json.dumps(row, ensure_ascii=False) + '\n')

    def check(name, ok):
        checks.append({'name': name, 'result': 'pass' if ok else 'failed'})
        (box / 'checks.json').write_text(json.dumps(checks, indent=2) + '\n')
        print(('ok ' if ok else 'not ok ') + name, flush=True)
        if not ok:
            raise RuntimeError(name)

    def execute(argv, cwd, env, text=None, timeout=45):
        p = subprocess.run(list(map(str, argv)), cwd=cwd, env=env, input=text,
                           capture_output=True, text=True, timeout=timeout)
        record({'argv': list(map(str, argv)), 'cwd': str(cwd), 'stdin': text,
                'exit_code': p.returncode, 'stdout': p.stdout, 'stderr': p.stderr})
        return p

    def git(work, *argv, text=None):
        p = execute(['git', *argv], work, base_env, text)
        if p.returncode:
            raise RuntimeError('fixture git failed: ' + ' '.join(argv))
        return p.stdout.strip()

    def call(side, argv, payload=None, wid=None, env_override=None, cwd=None):
        p = execute([clis[side], '--json', *([] if wid is None else ['--work-id', wid]),
                     *argv], cwd or worlds[side], {**envs[side], **(env_override or {})},
                    None if payload is None else json.dumps(payload))
        try:
            value = json.loads(p.stdout) if p.stdout.strip() else {}
        except ValueError as error:
            raise RuntimeError('non-JSON product response') from error
        return p.returncode, value

    def ok_call(side, argv, payload=None, wid=None):
        rc, value = call(side, argv, payload, wid)
        if rc:
            raise RuntimeError('product call failed: ' + json.dumps(value))
        return value

    def verify(side, wid):
        # The public verification entry is MCP, not a shell verify subcommand.
        messages = [dict(jsonrpc='2.0', id=0, method='initialize',
                         params={'protocolVersion': '2025-06-18'}),
                    dict(jsonrpc='2.0', id=1, method='tools/call', params={
                        'name': 'verify', 'arguments': dict(workspace=str(worlds[side]),
                            work_id=wid, id='delivery', timeout_s=5, fresh=True)})]
        p = execute([clis[side], 'mcp'], worlds[side], envs[side],
                    ''.join(json.dumps(row) + '\n' for row in messages))
        replies = [json.loads(line) for line in p.stdout.splitlines()]
        reply = next((row for row in replies if row.get('id') == 1), {})
        result = reply.get('result', {})
        value = result.get('structuredContent', {})
        check('native_mcp_verification_' + side, p.returncode == 0
              and 'error' not in reply and not result.get('isError')
              and value.get('result') == 'pass'
              and value.get('recording', {}).get('status') == 'recorded'
              and value['recording'].get('work_id') == wid)
        return value

    def start(side, wid):
        return ok_call(side, ['start'], wid=wid)

    def selected(side, wid):
        value = start(side, wid)
        for key in ('continuation', 'retained_checkpoint'):
            sha = value.get(key, {}).get('capsule_sha256')
            if sha:
                return sha
        raise RuntimeError('selected capsule absent')

    def raw_cap(side, sha):
        value = ok_call(side, ['memory', 'show', sha])
        path = value.get('capsule_path')
        if not path:
            path = unquote(urlparse(value['capsule_locator']).path)
        artifact = Path(path).resolve(strict=True)
        if not artifact.is_relative_to(box / ('prefix-' + side)):
            raise RuntimeError('public capsule locator escaped disposable prefix')
        raw = artifact.read_bytes()
        if 'sha256:' + hashlib.sha256(raw).hexdigest() != sha:
            raise RuntimeError('public capsule locator/digest mismatch')
        return raw

    def cap(side, sha):
        return json.loads(raw_cap(side, sha))

    def create(side, label, unresolved=None, phase=False):
        wid = ok_call(side, ['start', '--new-task'])['work_id']
        body = dict(objective=label, constraints=['retain explicit responsibilities'],
                    stage='synthetic source state', unresolved=unresolved or [],
                    evidenceRefs=[{'locator': 'f'}], next='continue the declared task')
        if phase:
            body.update(phase='work', workflow_spec='delivery-stage/v0')
        reply = ok_call(side, ['memory', 'save'], body, wid)
        return wid, reply['capsule_sha256']

    def transfer(side, body, wid=None, accepted=True, cwd=None):
        rc, value = call(side, ['memory', 'transfer'], body, wid, cwd=cwd)
        check('transfer_' + body['kind'] + '_' + str(len(checks)),
              (rc == 0) if accepted else (rc != 0 and value.get('result') != 'pass'))
        return value

    def export(wid, sha, old=None, writer='a' * 32, accepted=True):
        ref = 'refs/cord/local/' + writer + '/' + wid
        value = transfer('a', dict(kind='export', expected_source=sha,
                                  ref=ref, expected_ref=old), wid, accepted)
        return value, ref

    def import_oid(oid, accepted=True):
        return transfer('b', dict(kind='import', git_oid=oid), accepted=accepted)

    def adopt(sha, accepted=True, cwd=None):
        return transfer('b', dict(kind='adopt', source=sha,
                                  workflow_spec='delivery-stage/v0'), accepted=accepted, cwd=cwd)

    def fetch(ref):
        incoming = ref.replace('refs/cord/local/', 'refs/cord/incoming/', 1)
        git(worlds['b'], 'fetch', '--no-tags', str(worlds['a']), ref + ':' + incoming)
        return git(worlds['b'], 'rev-parse', incoming)

    def bundle(oid):
        return json.loads(git(worlds['b'], 'show', oid + ':transfer.json'))

    def commit_object(work, tree, parents=(), message='Cord state transfer v1\n',
                      extra_header='', author='Cord <cord@example.invalid> 0 +0000'):
        raw = 'tree ' + tree + '\n' + ''.join('parent ' + p + '\n' for p in parents)
        raw += 'author ' + author + '\ncommitter Cord <cord@example.invalid> 0 +0000\n'
        raw += extra_header + '\n' + message
        return git(work, 'hash-object', '-t', 'commit', '-w', '--stdin', text=raw)

    def synthetic_commit(body, mode='100644', extra=False, missing=False, parents=()):
        blob = git(worlds['b'], 'hash-object', '-w', '--stdin', text=json.dumps(body))
        lines = [] if missing else [mode + ' blob ' + blob + '\ttransfer.json']
        if extra:
            lines.append('100644 blob ' + blob + '\textra.json')
        tree = git(worlds['b'], 'mktree', text='\n'.join(lines) + ('\n' if lines else ''))
        return commit_object(worlds['b'], tree, parents)

    def probe_identity(side):
        wid = ok_call(side, ['start', '--new-task'])['work_id']
        return cap(side, selected(side, wid))['workspace_identity']

    def report(side, wid):
        return ok_call(side, ['memory', 'report'], wid=wid)

    try:
        for side in ('a', 'b'):
            home = box / ('home-' + side)
            (home / '.local/bin').mkdir(parents=True, mode=0o700)
            prefix = box / ('prefix-' + side)
            envs[side] = dict(base_env, HOME=str(home), CORD_PLG_PREFIX=str(prefix),
                              CORD_PLG_VERIFY_TIERS='0',
                              PATH=f'{home}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin',
                              XDG_CONFIG_HOME=str(home / '.config'),
                              XDG_DATA_HOME=str(home / '.local/share'))
            install = execute([pack / 'install', '--json', '--prefix', prefix], pack,
                              envs[side], timeout=180)
            installed = json.loads(install.stdout)
            check('real_install_' + side, install.returncode == 0
                  and installed.get('result') == 'pass')
            clis[side] = str(prefix / 'bin/cord-plg')
            worlds[side] = box / ('clone-' + side)
        a, b = worlds['a'], worlds['b']
        a.mkdir()
        git(a, 'init', '-q')
        git(a, 'config', 'user.name', 'Fixture')
        git(a, 'config', 'user.email', 'fixture@example.invalid')
        (a / '.cord').mkdir()
        (a / 'f').write_text('synthetic artifact\n')
        (a / '.cord/verify.json').write_text(json.dumps({'commands': {
            'delivery': {'run': 'test -s f', 'scope': 'full'}}}) + '\n')
        (a / 'cord-workflow.json').write_text('{"spec":"delivery-stage/v0"}\n')
        (a / 'default-subdir').mkdir()
        (a / 'default-subdir/.keep').write_text('synthetic directory\n')
        (a / 'override-subdir').mkdir()
        (a / 'override-subdir/cord-workflow.json').write_text('{"spec":"coding/v0"}\n')
        git(a, 'add', '.')
        git(a, 'commit', '-qm', 'fixture code')
        git(box, 'clone', '-q', '--no-local', str(a), str(b))
        git(b, 'config', 'user.name', 'Fixture')
        git(b, 'config', 'user.email', 'fixture@example.invalid')
        head = git(a, 'rev-parse', 'HEAD')
        wid, _ = create('a', 'complete synthetic delivery', phase=True)
        verify('a', wid)
        for phase in ('delivery_checked', 'finish'):
            reply = ok_call('a', ['memory', 'save', '--merge'], {'phase': phase}, wid)
            check('source_phase_' + phase, reply.get('workflow', {}).get('phase') == phase
                  and reply.get('workflow', {}).get('refused') is None)
        source = selected('a', wid)
        source_cap = cap('a', source)
        a_identity, b_identity = probe_identity('a'), probe_identity('b')
        check('default_has_no_transport_refs', not git(a, 'for-each-ref', 'refs/cord')
              and not git(b, 'for-each-ref', 'refs/cord'))
        hook_marker, signing_marker = box / 'hook-ran', box / 'signing-ran'
        fsmonitor_marker = box / 'fsmonitor-ran'
        fsmonitor = box / 'fixture-fsmonitor'
        fsmonitor.write_text('#!/bin/sh\nprintf monitor >> ' + shlex.quote(str(fsmonitor_marker)) + '\n')
        fsmonitor.chmod(0o755)
        hook = a / '.git/hooks/reference-transaction'
        hook.write_text('#!/bin/sh\nprintf hook >> ' + shlex.quote(str(hook_marker)) + '\n')
        hook.chmod(0o755)
        signer = box / 'fixture-signer'
        signer.write_text('#!/bin/sh\nprintf sign >> ' + shlex.quote(str(signing_marker)) + '\nexit 1\n')
        signer.chmod(0o755)
        git(a, 'config', 'commit.gpgSign', 'true')
        git(a, 'config', 'gpg.program', str(signer))
        git(a, 'config', 'user.signingKey', 'fixture')
        git(a, 'config', 'core.fsmonitor', str(fsmonitor))
        exported, ref = export(wid, source)
        check('transport_disables_repo_hook_signing_and_fsmonitor',
              not hook_marker.exists() and not signing_marker.exists() and not fsmonitor_marker.exists())
        hook.unlink()
        git(a, 'config', '--unset', 'commit.gpgSign')
        git(a, 'config', '--unset', 'gpg.program')
        git(a, 'config', '--unset', 'user.signingKey')
        git(a, 'config', '--unset', 'core.fsmonitor')
        oid = exported['git_oid']
        check('export_identity', exported.get('source') == source
              and bool(re.fullmatch('[0-9a-f]{40}', oid)))
        again, _ = export(wid, source, oid)
        check('exact_export_reuses_git_commit', again.get('git_oid') == oid
              and selected('a', wid) == source)
        check('export_did_not_touch_receiver', not git(b, 'for-each-ref', 'refs/cord'))
        check('loose_metadata_preserves_code_basis', probe_identity('a') == a_identity
              and git(a, 'rev-parse', 'HEAD') == head and not git(a, 'status', '--porcelain'))
        check('local_fetch_delivers_exact_commit', fetch(ref) == oid)
        wire = bundle(oid)
        check('transport_contains_only_explicit_closure', wire.get('source') == source
              and set(git(b, 'ls-tree', '--name-only', oid).splitlines()) == {'transfer.json'}
              and len(wire['capsules']) >= 3)
        # Registered transport proves historical bytes, never receiving selection.
        proofs = wire.get('registration_proofs', {})
        referenced = {json.loads(raw)['task_address']['proof_sha256']
                      for raw in wire['capsules'].values()
                      if 'task_address' in json.loads(raw)}
        check('registered_wire_has_exact_proof_closure',
              wire['schema_version'] == 'cord-plg-state-transfer/v2'
              and set(proofs) == referenced and bool(referenced)
              and all('sha256:' + hashlib.sha256(raw.encode()).hexdigest() == sha
                      for sha, raw in proofs.items()))
        store_b = box / 'prefix-b/workspace-checkpoints'
        def object_bytes():
            return {str(p.relative_to(store_b)): p.read_bytes()
                    for p in store_b.rglob('*') if p.is_file()}
        before_bad_proof = object_bytes()
        proof_sha = next(iter(proofs))
        for variant in ('missing', 'extra', 'changed', 'budget'):
            bad = json.loads(json.dumps(wire))
            if variant == 'missing':
                del bad['registration_proofs'][proof_sha]
            elif variant == 'extra':
                raw = proofs[proof_sha] + ' '
                bad['registration_proofs']['sha256:' + hashlib.sha256(raw.encode()).hexdigest()] = raw
            elif variant == 'changed':
                bad['registration_proofs'][proof_sha] += ' '
            else:
                bad['registration_proofs'] = {'sha256:' + format(i, '064x'): '{}' for i in range(256)}
            import_oid(synthetic_commit(bad), accepted=False)
            check('bad_proof_' + variant + '_writes_no_objects', object_bytes() == before_bad_proof)
        source_bytes = {sha: raw_cap('a', sha) for sha in wire['capsules']}
        check('transport_keeps_original_bytes', all(raw.encode('utf-8') == source_bytes[sha]
              for sha, raw in wire['capsules'].items()))
        git(b, 'config', 'core.fsmonitor', str(fsmonitor))
        imported = import_oid(oid)
        check('transfer_import_internal_inspection_disables_fsmonitor', not fsmonitor_marker.exists())
        git(b, 'config', '--unset', 'core.fsmonitor')
        check('import_reports_source', imported.get('source') == source)
        rc, _ = call('b', ['start'], wid=wid)
        check('import_does_not_register_or_select_task', rc != 0)
        check('imported_objects_are_exact', all(raw_cap('b', sha) == raw
              for sha, raw in source_bytes.items()))
        import_oid(oid)
        check('repeat_import_still_does_not_select', call('b', ['start'], wid=wid)[0] != 0)
        check('incoming_loose_metadata_preserves_basis', probe_identity('b') == b_identity)
        for side in ('a', 'b'):
            git(worlds[side], 'pack-refs', '--all', '--prune')
        check('packed_metadata_preserves_code_basis', probe_identity('a') == a_identity
              and probe_identity('b') == b_identity)
        transfer('b', dict(kind='adopt', source=source, workflow_spec='missing/v0'), accepted=False)
        (b / 'f').write_text('dirty receiving world\n')
        adopt(source, accepted=False)
        check('dirty_receiver_does_not_register_task', call('b', ['start'], wid=wid)[0] != 0)
        git(b, 'checkout', '--', 'f')
        rc, _ = call('b', ['memory', 'transfer'], dict(kind='import', git_oid=oid), wid)
        check('import_rejects_explicit_task_override', rc != 0)
        rc, _ = call('a', ['memory', 'transfer'], dict(kind='export', expected_source=source,
                     ref=ref, expected_ref=oid))
        check('export_requires_explicit_task', rc != 0)
        for subdir in ('default-subdir', 'override-subdir'):
            rc, _ = call('b', ['memory', 'transfer'], dict(kind='adopt', source=source,
                         workflow_spec='coding/v0'), cwd=b / subdir)
            check('subdirectory_cannot_override_root_workflow_' + subdir, rc != 0
                  and call('b', ['start'], wid=wid)[0] != 0)
        git(b, 'config', 'core.fsmonitor', str(fsmonitor))
        adopted = adopt(source, cwd=b / 'override-subdir')
        check('transfer_adopt_internal_inspection_disables_fsmonitor', not fsmonitor_marker.exists())
        git(b, 'config', '--unset', 'core.fsmonitor')
        local = selected('b', wid)
        check('adopt_exits_registration_domain', 'task_address' not in cap('b', local))
        local_cap = cap('b', local)
        check('native_adopt_preserves_task_and_source_edge', adopted.get('work_id') == wid
              and adopted.get('capsule_sha256') == local and local != source
              and local_cap['work_id'] == wid
              and local_cap['lineage']['parent_capsule_sha256'] == source)
        check('subdirectory_adopt_binds_actual_git_root', local_cap['workspace_identity']['workspace'] == str(b)
              and local_cap['workflow']['spec'] == 'delivery-stage/v0')
        check('native_adopt_binds_receiver', local_cap['workspace_identity'] == b_identity
              and local_cap['workspace_identity'] != source_cap['workspace_identity'])
        check('adopt_copies_goal_constraints_obligations_and_next', all(
            local_cap['fields'][k] == source_cap['fields'][k]
            for k in ('objective', 'constraints', 'unresolved', 'next')))
        check('source_completion_is_not_local_completion', 'closed' not in local_cap
              and local_cap['workflow']['phase'] == 'work'
              and all(local_cap['fields'][k]['state'] == 'unknown' for k in ('stage', 'evidenceRefs'))
              and report('b', wid)['result_part']['current_completion']['eligible'] is False)
        refused = ok_call('b', ['memory', 'save', '--merge'], {'phase': 'delivery_checked'}, wid)
        check('old_green_does_not_allow_local_phase', refused.get('workflow', {}).get('refused') is not None
              and refused['workflow']['phase'] == 'work')
        progress = ok_call('b', ['memory', 'save', '--merge'],
                           {'stage_note': 'receiver progress', 'unresolved_add': ['receiver obligation']}, wid)
        progressed = progress['capsule_sha256']
        adopt(source)
        check('retry_after_local_save_never_rewinds', selected('b', wid) == progressed
              and cap('b', progressed)['fields']['unresolved']['value'] == ['receiver obligation'])
        verified = verify('b', wid)
        check('receiver_verification_is_real_local_execution', verified.get('result') == 'pass'
              and verified.get('reused') is not True)
        advanced = ok_call('b', ['memory', 'save', '--merge'], {'phase': 'delivery_checked'}, wid)
        check('local_verification_allows_local_phase', advanced.get('workflow', {}).get('phase') == 'delivery_checked'
              and advanced['workflow'].get('refused') is None)
        check('open_receiver_obligation_still_blocks_finish',
              ok_call('b', ['memory', 'save', '--merge'], {'phase': 'finish'}, wid)
              .get('workflow', {}).get('refused') is not None)
        ok_call('b', ['memory', 'save', '--merge'], {'unresolved_done': [
            {'index': 0, 'evidence': {'locator': 'f', 'note': 'local artifact checked'}}]}, wid)
        finished = ok_call('b', ['memory', 'save', '--merge'], {'phase': 'finish'}, wid)
        check('native_receiver_can_finish_after_local_evidence',
              finished.get('workflow', {}).get('phase') == 'finish'
              and finished['workflow'].get('refused') is None
              and report('b', wid)['result_part']['current_completion']['eligible'] is True)

        # All malformed payloads stay in Git's synthetic object database.
        before = selected('b', wid)
        malformed = json.loads(json.dumps(wire))
        del malformed['capsules'][next(sha for sha in malformed['capsules'] if sha != source)]
        import_oid(synthetic_commit(malformed), accepted=False)
        malformed = json.loads(json.dumps(wire))
        malformed['capsules'][source] += ' '
        import_oid(synthetic_commit(malformed), accepted=False)
        import_oid(synthetic_commit(wire, extra=True), accepted=False)
        import_oid(synthetic_commit(wire, missing=True), accepted=False)
        import_oid(synthetic_commit(wire, mode='120000'), accepted=False)
        extra_id, extra_sha = create('a', 'unrelated published object')
        malformed = json.loads(json.dumps(wire))
        malformed['capsules'][extra_sha] = raw_cap('a', extra_sha).decode('utf-8')
        import_oid(synthetic_commit(malformed), accepted=False)
        rc, _ = call('a', ['memory', 'transfer'], dict(kind='export', expected_source=extra_sha,
                     ref='refs/cord/local/' + 'd' * 32 + '/' + extra_id, expected_ref=None),
                     extra_id, env_override={'CORD_PLG_WORK_ID': wid})
        check('process_binding_refuses_different_explicit_export_task', rc != 0)

        # A valid tip does not authorize arbitrary Git parent history.
        private_parent = synthetic_commit(malformed)
        private_tip = synthetic_commit(wire, parents=(private_parent,))
        import_oid(private_tip, accepted=False)
        code_tip = synthetic_commit(wire, parents=(git(b, 'rev-parse', 'HEAD'),))
        import_oid(code_tip, accepted=False)
        independent_parent = synthetic_commit(wire)
        import_oid(synthetic_commit(wire, parents=(oid, independent_parent)), accepted=False)
        tree = git(b, 'rev-parse', oid + '^{tree}')
        for mutation in ({'message': 'PRIVATE_CANARY\n'},
                         {'extra_header': 'private PRIVATE_CANARY\n'},
                         {'author': 'PRIVATE_CANARY <private@example.invalid> 0 +0000'},
                         {'message': 'PRIVATE_CANARY' + 'x' * 4096 + '\n'}):
            import_oid(commit_object(b, tree, **mutation), accepted=False)
        private_meta_parent = commit_object(b, tree, message='PRIVATE_CANARY\n')
        private_meta_tip = commit_object(b, tree, (private_meta_parent,))
        import_oid(private_meta_tip, accepted=False)
        chain = None
        for _ in range(256):
            chain = commit_object(b, tree, () if chain is None else (chain,))
        import_oid(chain)
        too_long = commit_object(b, tree, (chain,))
        import_oid(too_long, accepted=False)
        # Export must inspect history even when the tip's source is unchanged.
        bad_ref = 'refs/cord/local/' + 'f' * 32 + '/' + wid
        git(b, 'update-ref', 'refs/cord/incoming/fixture-private', private_tip)
        git(a, 'fetch', '--no-tags', str(b), 'refs/cord/incoming/fixture-private')
        git(a, 'update-ref', bad_ref, private_tip)
        export(wid, source, private_tip, writer='f' * 32, accepted=False)
        check('rejected_export_preserves_existing_ref', git(a, 'rev-parse', bad_ref) == private_tip)
        git(b, 'update-ref', 'refs/cord/incoming/fixture-metadata', private_meta_tip)
        git(a, 'fetch', '--no-tags', str(b), 'refs/cord/incoming/fixture-metadata')
        git(a, 'update-ref', bad_ref, private_meta_tip, private_tip)
        export(wid, source, private_meta_tip, writer='f' * 32, accepted=False)
        check('canonical_tip_cannot_export_private_parent_metadata',
              git(a, 'rev-parse', bad_ref) == private_meta_tip)

        # Prefix matching cannot turn an existing child ref into the exact ref.
        prefix_export, _ = export(extra_id, extra_sha, writer='e' * 32)
        requested_ref = 'refs/cord/local/' + 'd' * 32 + '/' + extra_id
        git(a, 'update-ref', requested_ref + '/suffix', prefix_export['git_oid'])
        export(extra_id, extra_sha, writer='d' * 32, accepted=False)
        exact = execute(['git', 'show-ref', '--verify', requested_ref], a, base_env)
        check('child_ref_is_not_reused_as_exact_ref', exact.returncode != 0
              and git(a, 'rev-parse', requested_ref + '/suffix') == prefix_export['git_oid'])
        check('invalid_import_never_changes_current_selection', selected('b', wid) == before)
        check('invalid_import_does_not_register_extra_task', call('b', ['start'], wid=extra_id)[0] != 0)
        export(wid, source, '0' * 40, accepted=False)
        check('same_source_stale_writer_cas_keeps_ref', git(a, 'rev-parse', ref) == oid)
        (a / 'f').write_text('dirty fixture\n')
        export(wid, source, oid, accepted=False)
        git(a, 'checkout', '--', 'f')

        # A known task with an unreturned child is rejected even if the selected
        # parent itself has linear lineage. Fork/join closure is not downgraded.
        parent, parent_sha = create('a', 'parent task', ['parent obligation'])
        child = ok_call('a', ['memory', 'fork'],
                        {'kind': 'fork', 'expected_parent': parent_sha}, parent)
        child_id, child_sha = child['work_id'], child['capsule_sha256']
        export(parent, parent_sha, accepted=False)
        export(child_id, child_sha, accepted=False)
        joined = ok_call('a', ['memory', 'join'], {'kind': 'join', 'expected_parent': parent_sha,
             'children': [{'work_id': child_id, 'capsule_sha256': child_sha}]}, parent)
        export(parent, joined['capsule_sha256'], accepted=False)

        # Two alternative source tips compete for the same receiver identity;
        # one may win, the other must refuse without overwriting obligations.
        race_id, race_one = create('a', 'concurrent adoption', ['first obligation'])
        one, race_ref = export(race_id, race_one, writer='b' * 32)
        race_two = ok_call('a', ['memory', 'save', '--merge'],
                          {'unresolved_add': ['second obligation']}, race_id)['capsule_sha256']
        two, _ = export(race_id, race_two, one['git_oid'], writer='b' * 32)
        fetch(race_ref)
        import_oid(one['git_oid'])
        import_oid(two['git_oid'])
        export(race_id, race_one, two['git_oid'], writer='b' * 32, accepted=False)
        processes = []
        for sha in (race_one, race_two):
            p = subprocess.Popen([clis['b'], '--json', 'memory', 'transfer'], cwd=b,
                                 env=envs['b'], text=True, stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            p.stdin.write(json.dumps({'kind': 'adopt', 'source': sha,
                                      'workflow_spec': 'delivery-stage/v0'}))
            p.stdin.close()
            p.stdin = None
            processes.append((sha, p))
        results = []
        for sha, p in processes:
            stdout, stderr = p.communicate(timeout=45)
            record({'concurrent_adopt': sha, 'exit_code': p.returncode,
                    'stdout': stdout, 'stderr': stderr})
            results.append((sha, p.returncode))
        check('competing_sources_have_one_winner', sum(rc == 0 for _, rc in results) == 1)
        winner = next(sha for sha, rc in results if rc == 0)
        race_cap = cap('b', selected('b', race_id))
        check('conflict_preserves_winner_obligations_and_all_originals',
              race_cap['lineage']['parent_capsule_sha256'] == winner
              and race_cap['fields']['unresolved'] == cap('a', winner)['fields']['unresolved']
              and all(raw_cap('b', sha) == raw_cap('a', sha) for sha in (race_one, race_two)))
        check('other_task_selection_is_untouched', selected('b', wid) == before)

        # An independent case leaves the original lifecycle assertions intact.
        registered_id, registered_source = create('a', 'adopt then locally register')
        shipped, shipped_ref = export(registered_id, registered_source, writer='9' * 32)
        fetch(shipped_ref)
        import_oid(shipped['git_oid'])
        adopted = adopt(registered_source)
        expected = adopted['capsule_sha256']
        preview = ok_call('b', ['memory', 'register-task', '--workspace', str(b),
                              '--work-id', registered_id, '--expected-capsule', expected, '--dry-run'])
        registered = ok_call('b', ['memory', 'register-task', '--workspace', str(b),
                                  '--work-id', registered_id, '--expected-capsule', expected,
                                  '--apply-plan', preview['plan_sha256']])
        target = selected('b', registered_id)
        check('adopt_can_register_in_receiver',
              target == registered['capsule_sha256'] and 'task_address' in cap('b', target)
              and cap('b', target)['task_address']['repo_key'] != cap('a', registered_source)['task_address']['repo_key'])
        repeated = adopt(registered_source)
        check('adopt_after_registration_remains_idempotent', repeated.get('already_adopted') is True
              and repeated['capsule_sha256'] == target and selected('b', registered_id) == target)
        check('receiver_registration_keeps_source_head', selected('a', registered_id) == registered_source)
        mismatch_id, mismatch_sha = create('a', 'different receiving HEAD')
        mismatch, mismatch_ref = export(mismatch_id, mismatch_sha, writer='c' * 32)
        fetch(mismatch_ref)
        import_oid(mismatch['git_oid'])
        git(b, 'commit', '--allow-empty', '-qm', 'different code version')
        adopt(mismatch_sha, accepted=False)
        check('head_mismatch_does_not_register_task', call('b', ['start'], wid=mismatch_id)[0] != 0)
        # A true independent code root still changes the repository fingerprint.
        old_fingerprint = probe_identity('b')['repository_fingerprint']
        empty_tree = git(b, 'mktree', text='')
        code_root = git(b, 'commit-tree', empty_tree, text='real code root fixture\n')
        git(b, 'update-ref', 'refs/heads/unrelated-code', code_root)
        check('real_code_root_still_changes_basis',
              probe_identity('b')['repository_fingerprint'] != old_fingerprint)
        check('source_originals_unchanged', all(raw_cap('a', sha) == raw
              for sha, raw in source_bytes.items()))
        check('no_public_network_or_code_push', git(a, 'rev-parse', 'HEAD') == head
              and not git(a, 'status', '--porcelain'))
        status = 'pass'
    except Exception as error:
        status = 'failed'
        record({'failure': type(error).__name__, 'detail': str(error)})
        raise
    finally:
        (box / 'result.json').write_text(json.dumps({
            'result': locals().get('status', 'failed'), 'checks': checks,
            'elapsed_s': time.monotonic() - began, 'models': 'not_run',
            'containers': 'not_run', 'promisor_missing_object_runtime': 'not_run',
            'scope': 'local synthetic linear-task transfer'}, indent=2) + '\n')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
