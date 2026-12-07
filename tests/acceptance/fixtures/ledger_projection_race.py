"""Pause the production reader, not the writers, at actual read/fsync calls.

The writer must finish before the reader is released. The generous outer
deadline detects a deadlock; it is not a product latency threshold.
"""
import fcntl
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
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
static unsigned hits;
static void barrier(int fd, const char *phase) {
    const char *target = getenv("LEDGER_TEST_SOURCE");
    const char *dir = getenv("LEDGER_TEST_BARRIER");
    const char *wanted = getenv("LEDGER_TEST_PHASE");
    struct stat a, b;
    if (!target || !dir || !wanted || strcmp(phase, wanted) ||
        fstat(fd, &a) || stat(target, &b) || a.st_dev != b.st_dev ||
        a.st_ino != b.st_ino ||
        (!strcmp(phase, "read") && lseek(fd, 0, SEEK_CUR) != 0)) return;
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
        if (now.tv_sec - start.tv_sec >= 120) _exit(93);
        nanosleep(&tick, NULL);
    }
}
#ifdef __APPLE__
static ssize_t paused_read(int fd, void *buf, size_t n) {
    barrier(fd, "read"); return read(fd, buf, n);
}
static int paused_fsync(int fd) { barrier(fd, "sync"); return fsync(fd); }
// Rust sync_all first tries Apple's durable drive flush via fcntl. Forward
// the actual no-argument / integer / pointer calling conventions unchanged.
static int paused_fcntl(int fd, int cmd, ...) {
    if (cmd == F_FULLFSYNC) { barrier(fd, "sync"); return fcntl(fd, cmd); }
    if (cmd == F_GETFD || cmd == F_GETFL || cmd == F_GETOWN)
        return fcntl(fd, cmd);
    va_list ap; va_start(ap, cmd);
    int result;
    if (cmd == F_DUPFD || cmd == F_DUPFD_CLOEXEC || cmd == F_SETFD ||
        cmd == F_SETFL || cmd == F_SETOWN || cmd == F_NOCACHE) {
        int arg = va_arg(ap, int); result = fcntl(fd, cmd, arg);
    } else {
        void *arg = va_arg(ap, void *); result = fcntl(fd, cmd, arg);
    }
    va_end(ap); return result;
}
__attribute__((used)) static const struct { const void *replacement, *original; }
interpose[] __attribute__((section("__DATA,__interpose"))) = {
    {(const void *)paused_read, (const void *)read},
    {(const void *)paused_fsync, (const void *)fsync},
    {(const void *)paused_fcntl, (const void *)fcntl}
};
#else
ssize_t read(int fd, void *buf, size_t n) {
    static ssize_t (*real_read)(int, void *, size_t);
    if (!real_read) real_read = dlsym(RTLD_NEXT, "read");
    if (!real_read) _exit(94);
    barrier(fd, "read"); return real_read(fd, buf, n);
}
int fsync(int fd) {
    static int (*real_fsync)(int);
    if (!real_fsync) real_fsync = dlsym(RTLD_NEXT, "fsync");
    if (!real_fsync) _exit(95);
    barrier(fd, "sync"); return real_fsync(fd);
}
#endif
'''


def run(box, prefix, workspace, work_id):
    root = box / 'projection-races'
    root.mkdir()
    source = root / 'pause.c'
    source.write_text(SHIM)
    lib = root / ('pause.dylib' if platform.system() == 'Darwin' else 'pause.so')
    flags = ['-dynamiclib'] if platform.system() == 'Darwin' else ['-shared', '-fPIC', '-ldl']
    built = subprocess.run(['cc', '-O0', str(source), *flags, '-o', str(lib)],
                           capture_output=True, text=True, timeout=60)
    (root/'build.log').write_text(built.stdout+built.stderr)
    assert built.returncode == 0, 'projection interposer build failed'
    ledger = prefix/'ledger/projections.jsonl'
    hint = ledger.parent/'.append-coverage-v1.json'
    head = ledger.parent/'.report-fold-v1/HEAD.json'
    cli = str(prefix/'bin/cord-plg')
    env = dict(os.environ, CORD_PLG_WORK_ID=work_id, CORD_PLG_TIMING='1')
    checks = []

    def check(name, ok):
        checks.append((name, bool(ok)))
        print(('ok ' if ok else 'not ok ')+name, flush=True)

    def call(name, args, payload=None):
        try:
            mode = [] if '--agent' in args else ['--json']
            p = subprocess.run([cli, *mode, *args], cwd=workspace, env=env,
                               input=None if payload is None else json.dumps(payload),
                               text=True, capture_output=True, timeout=40)
            (root/(name+'.stdout')).write_text(p.stdout)
            (root/(name+'.stderr')).write_text(p.stderr)
            return p
        except subprocess.TimeoutExpired as e:
            (root/(name+'.timeout')).write_text(str(e))
            return None

    def good(p):
        return p is not None and p.returncode == 0

    def counters(text):
        traces = [json.loads(x) for x in text.splitlines()
                  if x.startswith('{"schema":"cord-plg-timing/')]
        return traces[-1].get('counters', {}) if traces else {}

    # Holding the source coordination lock must not hold source writes hostage,
    # and skipped coverage must not be mistaken for a managed prefix.
    assert good(call('prepare', ['memory', 'report']))
    before_hint = hint.read_bytes()
    with ledger.open('rb') as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        saved = call('locked-save', ['memory', 'save', '--merge'],
                     {'stage_note': 'source lock fallback'})
        before_start = ledger.stat().st_size
        started = call('locked-start', ['start', '--agent'])
        check('busy_source_save_finishes_before_unlock', good(saved))
        check('busy_source_start_finishes_before_unlock', good(started) and ledger.stat().st_size > before_start)
        check('busy_source_does_not_refresh_coverage', hint.read_bytes() == before_hint)
        fcntl.flock(held, fcntl.LOCK_UN)
    after = call('after-locked', ['memory', 'report'])
    check('skipped_coverage_forces_complete_rebuild', good(after) and
          counters(after.stderr).get('ledger.source_rows') == len(ledger.read_bytes().splitlines()))

    before_head = head.read_bytes()
    with (ledger.parent/'.report-fold-v1.lock').open('a+b') as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        fallback = call('busy-view-report', ['memory', 'report'])
        audited = call('busy-view-audit', ['memory', 'audit-ledger'])
        check('busy_view_reads_source_without_publishing', good(fallback) and
              counters(fallback.stderr).get('ledger.view_busy_fallbacks') == 1 and
              head.read_bytes() == before_head)
        check('busy_view_audit_requires_retry', audited is not None and audited.returncode != 0 and
              'audit_view_busy_or_unavailable' in audited.stdout)
        fcntl.flock(held, fcntl.LOCK_UN)

    for phase in ('read', 'sync'):
        state = root/phase
        state.mkdir()
        # Force a cold rebuild using a real untracked append.
        with ledger.open('ab') as f:
            f.write(b'{"kind":"fixture_untracked_append"}\n')
        before_head = head.read_bytes()
        (state/'release-2').touch()  # the existing single retry may proceed
        paused_env = dict(env, LEDGER_TEST_SOURCE=str(ledger), LEDGER_TEST_BARRIER=str(state),
                          LEDGER_TEST_PHASE=phase)
        paused_env['DYLD_INSERT_LIBRARIES' if platform.system() == 'Darwin' else 'LD_PRELOAD'] = str(lib)
        cmd = [str(prefix/'bin/cord-plg-native'), '--prefix', str(prefix), '--mode', 'json',
               '--work-id', work_id, 'report']
        with (state/'stdout').open('w') as out, (state/'stderr').open('w') as err:
            proc = subprocess.Popen(cmd, cwd=workspace, env=paused_env, stdout=out, stderr=err)
            try:
                deadline = time.monotonic()+40
                while not (state/'ready-1').exists():
                    assert proc.poll() is None and time.monotonic() < deadline, 'reader did not reach barrier'
                    time.sleep(.002)
                saved = call(phase+'-save', ['memory', 'save', '--merge'],
                             {'stage_note': phase+' concurrent progress'})
                before_start = ledger.stat().st_size
                started = call(phase+'-start', ['start', '--agent'])
                check('cold_'+phase+'_save_finishes_before_reader_release', good(saved) and proc.poll() is None)
                check('cold_'+phase+'_start_finishes_before_reader_release', good(started) and
                      ledger.stat().st_size > before_start and proc.poll() is None)
            finally:
                (state/'release-1').touch()
                try:
                    proc.wait(timeout=45)
                except subprocess.TimeoutExpired:
                    proc.kill(); proc.wait(timeout=5)
        text = (state/'stdout').read_text()
        check('cold_'+phase+'_report_remains_complete', proc.returncode == 0 and
              'result_part' in json.loads(text))
        if phase == 'sync':
            check('changed_during_sync_skips_stale_publication', head.read_bytes() == before_head and
                  counters((state/'stderr').read_text()).get('ledger.view_publish_skipped') == 1)
        followup = call(phase+'-followup', ['memory', 'report'])
        check('cold_'+phase+'_followup_includes_concurrent_save', good(followup) and
              phase+' concurrent progress' in followup.stdout)
        check('cold_'+phase+'_published_coverage_matches_source',
              json.loads(head.read_text())['body']['covered'] == ledger.stat().st_size)
    return checks
