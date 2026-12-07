"""Deterministic read/append races against the real native report entry.

The test-only interposer pauses before offset-zero reads of this fixture's
ledger. No product hook or timing-dependent write loop is installed.
"""
import json
import os
from pathlib import Path
import platform
import subprocess
import time

SHIM = r'''
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
static unsigned hits;
static void barrier(int fd) {
    const char *target = getenv("LEDGER_TEST_SOURCE");
    const char *dir = getenv("LEDGER_TEST_BARRIER");
    struct stat a, b;
    if (!target || !dir || fstat(fd, &a) || stat(target, &b) ||
        a.st_dev != b.st_dev || a.st_ino != b.st_ino ||
        lseek(fd, 0, SEEK_CUR) != 0) return;
    unsigned n = ++hits;
    if (n > 2) _exit(91);
    char ready[4096], release[4096];
    snprintf(ready, sizeof ready, "%s/ready-%u", dir, n);
    snprintf(release, sizeof release, "%s/release-%u", dir, n);
    int mark = open(ready, O_CREAT|O_EXCL|O_WRONLY, 0600);
    if (mark < 0) _exit(92);
    close(mark);
    struct timespec start, now, tick = {0, 1000000};
    clock_gettime(CLOCK_MONOTONIC, &start);
    while (access(release, F_OK)) {
        clock_gettime(CLOCK_MONOTONIC, &now);
        if (now.tv_sec - start.tv_sec >= 30) _exit(93);
        nanosleep(&tick, NULL);
    }
}
#ifdef __APPLE__
static ssize_t paused_read(int fd, void *buf, size_t size) {
    barrier(fd);
    return read(fd, buf, size);
}
__attribute__((used)) static const struct { const void *replacement, *original; }
interpose __attribute__((section("__DATA,__interpose"))) =
    { (const void *)paused_read, (const void *)read };
#else
ssize_t read(int fd, void *buf, size_t size) {
    static ssize_t (*real_read)(int, void *, size_t);
    if (!real_read) real_read = dlsym(RTLD_NEXT, "read");
    if (!real_read) _exit(94);
    barrier(fd);
    return real_read(fd, buf, size);
}
#endif
'''


def run(box, prefix, workspace, work_id):
    root = box / 'ledger-races'
    root.mkdir()
    source = root / 'pause.c'
    source.write_text(SHIM)
    lib = root / ('pause.dylib' if platform.system() == 'Darwin' else 'pause.so')
    flags = ['-dynamiclib'] if platform.system() == 'Darwin' else ['-shared', '-fPIC', '-ldl']
    build = subprocess.run(['cc', '-O0', str(source), *flags, '-o', str(lib)],
                           capture_output=True, text=True, timeout=60)
    (root/'build.log').write_text(build.stdout+build.stderr)
    if build.returncode:
        raise AssertionError('test read interposer failed to build')
    ledger = prefix/'ledger/projections.jsonl'
    original = ledger.read_bytes()
    checks = []
    def check(name, ok):
        checks.append((name, bool(ok)))
        print(('ok ' if ok else 'not ok ')+name, flush=True)
    def query(name, scenario, expected_attempts, success):
        state = root/name
        state.mkdir()
        ledger.write_bytes(original + (b'{' if scenario in ('finish-tail', 'keep-tail') else b''))
        if scenario == 'bad-row':
            ledger.write_bytes(original+b'broken\n')
        env = dict(os.environ, CORD_PLG_TIMING='1', CORD_PLG_WORK_ID=work_id,
                   LEDGER_TEST_SOURCE=str(ledger), LEDGER_TEST_BARRIER=str(state))
        env['DYLD_INSERT_LIBRARIES' if platform.system() == 'Darwin' else 'LD_PRELOAD'] = str(lib)
        # Direct native is the installed hook/CLI implementation; invoking a
        # system shell on macOS would strip the test interposer environment.
        cmd = [str(prefix/'bin/cord-plg-native'), '--prefix', str(prefix), '--mode', 'json',
               '--work-id', work_id, 'report']
        out = (state/'stdout').open('w')
        err = (state/'stderr').open('w')
        proc = subprocess.Popen(cmd, cwd=workspace, env=env, text=True, stdout=out, stderr=err)
        done = set()
        deadline = time.monotonic()+45
        try:
            while proc.poll() is None:
                if time.monotonic() > deadline:
                    raise TimeoutError('ledger race control exceeded outer budget')
                for n in (1, 2):
                    if n not in done and (state/f'ready-{n}').exists():
                        if scenario == 'append-always' or (scenario == 'append-once' and n == 1):
                            with ledger.open('ab') as f: f.write(b'{"kind":"fixture_append"}\n')
                        elif scenario == 'finish-tail' and n == 1:
                            with ledger.open('ab') as f: f.write(b'}\n')
                        (state/f'release-{n}').touch()
                        done.add(n)
                time.sleep(.002)  # poll an explicit barrier, not the race
            proc.wait(timeout=5)
        except BaseException:
            proc.kill()
            proc.wait(timeout=5)
            raise
        finally:
            out.close(); err.close()
        stdout = (state/'stdout').read_text()
        stderr = (state/'stderr').read_text()
        traces = [json.loads(x) for x in stderr.splitlines() if x.startswith('{"schema":"cord-plg-timing/')]
        attempts = sum(s['name']=='report.ledger_attempt' for t in traces for s in t.get('spans', []))
        check(name+'_attempts', attempts==expected_attempts and len(done)==expected_attempts)
        value = json.loads(stdout)
        check(name+'_outcome', (proc.returncode==0 and 'result_part' in value) if success
              else (proc.returncode!=0 and 'report_ledger_unavailable:' in stdout and 'result_part' not in value))
        return value
    try:
        baseline = query('stable', 'stable', 1, True)
        appended = query('one_append_recovers', 'append-once', 2, True)
        # Only ignored fixture rows were added; semantic facts must be equal.
        check('retry_does_not_duplicate_report_facts',
              'result_part' in appended and
              baseline['result_part']==appended['result_part'] and baseline['process']==appended['process'])
        query('continuous_append_bounded', 'append-always', 2, False)
        query('partial_tail_finishes', 'finish-tail', 2, True)
        query('partial_tail_stays_unavailable', 'keep-tail', 2, False)
        query('invalid_row_not_retried', 'bad-row', 1, False)
    finally:
        ledger.write_bytes(original)
    return checks
