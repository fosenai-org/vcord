"""Pause real source reads, mutate outside Cord, then check finite work/refusal.

The shared interposer pauses at read(2), after the native descriptor boundary
was captured. No sleeps decide the ordering. Its watchdog only detects a hung
fixture; it is not a latency gate.
"""
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import time

from ledger_projection_race import SHIM

box = Path(sys.argv[1]).resolve()
prefix = box / 'prefix'
work = box / 'work'
work.mkdir()
cli = str(prefix / 'bin/cord-plg')
native = str(prefix / 'bin/cord-plg-native')
checks = []


def check(name, ok, detail=''):
    checks.append(bool(ok))
    print(('ok ' if ok else 'not ok ') + name + ((' -- ' + str(detail)[:500]) if not ok else ''), flush=True)


def call(args, payload=None):
    return subprocess.run([cli, '--json', *args], cwd=work, text=True,
                          input=None if payload is None else json.dumps(payload),
                          capture_output=True, timeout=120)


for args in [('init', '-q'), ('config', 'user.email', 'x@y'), ('config', 'user.name', 'x')]:
    subprocess.run(['git', *args], cwd=work, check=True, capture_output=True)
(work / 'f').write_text('fixture\n')
subprocess.run(['git', 'add', 'f'], cwd=work, check=True)
subprocess.run(['git', 'commit', '-qm', 'fixture'], cwd=work, check=True)
saved = call(['memory', 'save'], dict(objective='source boundary', stage='initial',
             constraints=[], unresolved=[], evidenceRefs=[], next='read'))
assert saved.returncode == 0, saved.stdout + saved.stderr
sid = 'source-boundary'
dir_ = prefix / 'sessions' / sid
dir_.mkdir(parents=True)
meta = dict(schema='cord-plg-session/v1', session_id=sid, workspace=str(work),
            host='fixture', source='startup', started='2000-01-01T00:00:00Z',
            ended='2000-01-01T00:00:01Z', end_kind='stopped', events=1)
(dir_ / 'meta.json').write_text(json.dumps(meta))
log = dir_ / 'events.jsonl'
original = b'{"kind":"prompt","text":"fixture","ts":"2000-01-01T00:00:00Z"}\n'
log.write_bytes(original)
source = box / 'pause.c'
source.write_text(SHIM)
lib = box / ('pause.dylib' if platform.system() == 'Darwin' else 'pause.so')
flags = ['-dynamiclib'] if platform.system() == 'Darwin' else ['-shared', '-fPIC', '-ldl']
subprocess.run(['cc', '-O0', str(source), *flags, '-o', str(lib)], check=True, capture_output=True)

for mode in ('audit', 'report'):
    for mutation in ('unchanged', 'append', 'truncate', 'replace'):
        label = mode + '_' + mutation
        race = box / label
        race.mkdir()
        log.write_bytes(original)
        # Warm only validation. The report must still use its strict source
        # parser; removing this disposable view leaves the authority untouched.
        warm = call(['memory', 'audit', '--session', sid])
        assert warm.returncode == 0, warm.stdout + warm.stderr
        (dir_ / '.report-inputs/current.json').unlink(missing_ok=True)
        (race / 'release-2').touch()
        env = dict(os.environ, CORD_PLG_TIMING='1', LEDGER_TEST_SOURCE=str(log),
                   LEDGER_TEST_BARRIER=str(race), LEDGER_TEST_PHASE='read')
        env['DYLD_INSERT_LIBRARIES' if platform.system() == 'Darwin' else 'LD_PRELOAD'] = str(lib)
        args = ['session-audit', '--session', sid] if mode == 'audit' else ['report']
        with (race / 'stdout').open('w') as out, (race / 'stderr').open('w') as err:
            proc = subprocess.Popen([native, '--prefix', str(prefix), '--mode', 'json', *args],
                                    cwd=work, env=env, stdout=out, stderr=err)
            try:
                deadline = time.monotonic() + 120
                while not (race / 'ready-1').exists() and proc.poll() is None and time.monotonic() < deadline:
                    time.sleep(.01)
                arrived = (race / 'ready-1').exists()
                check(label + '_production_read_barrier', arrived)
                if arrived:
                    if mutation == 'append':
                        with log.open('ab') as f:
                            f.write(original * 512)
                    elif mutation == 'truncate':
                        log.write_bytes(b'')
                    elif mutation == 'replace':
                        replacement = race / 'replacement'
                        replacement.write_bytes(original)
                        replacement.replace(log)
            finally:
                (race / 'release-1').touch()
                try:
                    proc.wait(timeout=120)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
        output = (race / 'stdout').read_text()
        traces = [json.loads(line) for line in (race / 'stderr').read_text().splitlines()
                  if line.startswith('{"schema":"cord-plg-timing/')]
        counters = traces[-1].get('counters', {}) if traces else {}
        metric = 'session.validation_bytes' if mode == 'audit' else 'session.events_bytes'
        if mutation == 'unchanged':
            check(label + '_complete_success', proc.returncode == 0, output)
        else:
            check(label + '_refuses_partial_success', proc.returncode != 0 and proc.returncode not in (91, 92, 93, 94, 95)
                  and 'result_part' not in output and bool(output), output)
        if mutation == 'append':
            check(label + '_does_not_read_concurrent_tail', counters.get(metric) == len(original), counters)
        if mode == 'report' and mutation != 'unchanged':
            check(label + '_no_contribution_publication', not (dir_ / '.report-inputs/current.json').exists())
        # Restore only this fixture's original, for the next independent case.
        log.write_bytes(original)

# Stable parser rules are unchanged: complete authorization and strict report
# parsing are tested by their existing suites, including duplicate keys.
p = call(['memory', 'report'])
check('restored_source_report_recovers', p.returncode == 0, p.stdout)
log.write_bytes(original.rstrip(b'\n'))
p = call(['memory', 'report'])
check('stable_unterminated_report_tail_keeps_legacy_policy', p.returncode == 0, p.stdout)
log.write_bytes(b'{"kind":"prompt","kind":"tool"}\n')
p = call(['memory', 'report'])
check('duplicate_keys_still_refuse_report', p.returncode != 0 and 'result_part' not in p.stdout, p.stdout)
print(f'summary pass={sum(checks)} failed={len(checks)-sum(checks)}', flush=True)
raise SystemExit(0 if all(checks) else 1)
