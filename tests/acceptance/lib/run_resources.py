#!/usr/bin/env python3
"""Workshop acceptance scratch ownership; never cleans an unregistered run."""
import argparse
import ctypes
import datetime
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import threading

SCHEMA = 'cord-acceptance-run/v1'
RUN_NAME = re.compile(r'run-\d{8}-[a-z0-9_]+\Z')


def private_dir(path, create=False):
    if create:
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
    st = path.lstat()
    if not stat.S_ISDIR(st.st_mode) or st.st_uid != os.getuid() or st.st_mode & 0o077:
        raise ValueError(f'not a private owned directory: {path}')


def open_lock(path, create=False):
    flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
    if create:
        flags |= os.O_CREAT | os.O_EXCL
    fd = os.open(path, flags, 0o600)
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode) or st.st_uid != os.getuid() or st.st_nlink != 1:
        os.close(fd)
        raise ValueError('invalid run lock')
    return fd


def write_record(run, record):
    path = run / 'record.new'
    with path.open('x') as out:
        json.dump(record, out, sort_keys=True)
        out.write('\n')
    path.replace(run / 'record.json')


def group_exists(pgid):
    if not isinstance(pgid, int) or pgid <= 1:
        return True
    try:
        os.killpg(pgid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def collect_one(run, apply=False, release=False):
    """Lock + ended process group. Only success is auto-reclaimed.

    Explicit release allows reviewed failure/crash scratch, never evidence.
    A .keep pin and unknown legacy paths remain untouched even on release.
    """
    fd = None
    try:
        private_dir(run.parent)
        private_dir(run)
        if not RUN_NAME.fullmatch(run.name):
            raise ValueError('not a managed run name')
        fd = open_lock(run / 'active.lock')
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return 'active'
        path = run / 'record.json'
        if path.is_symlink() or not path.is_file() or path.stat().st_size > 16384:
            raise ValueError('invalid run record')
        record = json.loads(path.read_text())
        if not isinstance(record, dict) or record.get('schema') != SCHEMA or record.get('run') != run.name or record.get('uid') != os.getuid():
            raise ValueError('foreign run record')
        if group_exists(record.get('pgid')):
            return 'active_or_unknown'
        if (run / '.keep').exists() or (run / '.keep').is_symlink():
            return 'pinned'
        if not release and (record.get('state') != 'exited' or record.get('exit_code') != 0 or record.get('keep')):
            return 'retained'
        scratch = run / 'scratch'
        if not scratch.exists() and not scratch.is_symlink():
            return 'already_clean'
        private_dir(scratch)
        if not shutil.rmtree.avoids_symlink_attacks:
            return 'cleanup_not_supported'
        if apply:
            shutil.rmtree(scratch)
            return 'cleaned_scratch'
        return 'eligible_scratch'
    except (OSError, ValueError, TypeError) as error:
        return f'unknown: {error}'
    finally:
        if fd is not None:
            os.close(fd)


class Interrupted(Exception):
    def __init__(self, signum):
        self.signum = signum


def interrupt(signum, _frame):
    raise Interrupted(signum)


def copy_output(stream, path, console, errors):
    # Keep draining even if evidence storage fills; never deadlock a writer or
    # silently turn missing evidence into a successful run.
    log = None
    try:
        try:
            log = path.open('wb')
        except OSError as error:
            errors.append(str(error))
        while True:
            data = stream.read1(65536)
            if not data:
                break
            if log is not None:
                try:
                    log.write(data)
                    log.flush()
                except OSError as error:
                    errors.append(str(error))
                    try:
                        log.close()
                    except OSError:
                        pass
                    log = None
            try:
                console.write(data)
                console.flush()
            except (BrokenPipeError, OSError):
                pass
    except OSError as error:
        errors.append(str(error))
    finally:
        if log is not None:
            try:
                log.close()
            except OSError as error:
                errors.append(str(error))


def execute(base, command, keep=False):
    private_dir(base, create=True)
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%d')
    run = Path(tempfile.mkdtemp(prefix=f'run-{stamp}-', dir=base)).resolve()
    for name in ('scratch', 'evidence'):
        (run / name).mkdir(mode=0o700)
    fd = open_lock(run / 'active.lock', create=True)
    fcntl.flock(fd, fcntl.LOCK_EX)
    record = {'schema': SCHEMA, 'run': run.name, 'uid': os.getuid(),
              'state': 'starting', 'pgid': None, 'exit_code': None, 'keep': keep}
    write_record(run, record)
    env = dict(os.environ, TMPDIR=str(run / 'scratch'),
               CORD_ACCEPTANCE_EVIDENCE=str(run / 'evidence'),
               CORD_ACCEPTANCE_SCRATCH=str(run / 'scratch'))
    print(f'acceptance run: {run}', flush=True)
    child = pump = None
    output_errors = []
    handlers = {s: signal.signal(s, interrupt) for s in (signal.SIGTERM, signal.SIGINT)}
    code = 125
    try:
        # Descendants retain this lock if the supervisor is killed. The group
        # check additionally protects subprocesses that close inherited FDs.
        child = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT, start_new_session=True, pass_fds=(fd,))
        record.update(state='running', pgid=child.pid)
        write_record(run, record)

        output_errors = []
        pump = threading.Thread(target=copy_output,
                                args=(child.stdout, run / 'evidence' / 'console.log',
                                      sys.stdout.buffer, output_errors), daemon=True)
        pump.start()
        code = child.wait()
        if code < 0:
            code = 128 - code
    except Interrupted as error:
        code = 128 + error.signum
        for s in handlers:
            signal.signal(s, signal.SIG_IGN)
        if child is not None:
            try:
                os.killpg(child.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                child.wait(timeout=2)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()
    finally:
        if pump is not None:
            pump.join(timeout=2)
        if pump is not None and pump.is_alive():
            output_errors.append('output stream still open after child exit')
        record['child_exit_code'] = code
        if output_errors:
            record['output_errors'] = list(output_errors)
            if code == 0:
                code = 125
        record.update(state='exited', exit_code=code)
        write_record(run, record)
        os.close(fd)
        for s, handler in handlers.items():
            signal.signal(s, handler)
    print(f"acceptance scratch: {collect_one(run, apply=True)}; evidence: {run / 'evidence'}", flush=True)
    return code


def isolated_copy(source, target):
    """Separate regular inode, optionally sharing COW blocks; no hard/symlinks."""
    source, target = Path(source), Path(target)
    if not stat.S_ISREG(source.lstat().st_mode) or target.exists() or target.is_symlink():
        raise ValueError('copy requires a regular source and an absent destination')
    if sys.platform == 'darwin':
        clone = getattr(ctypes.CDLL(None, use_errno=True), 'clonefile', None)
        if clone is not None:
            clone.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]
            clone.restype = ctypes.c_int
            if clone(os.fsencode(source), os.fsencode(target), 0) == 0:
                return 'clone'
            if target.exists() or target.is_symlink():
                raise OSError('clone failed with a destination present')
    shutil.copy2(source, target)
    return 'copy'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='op', required=True)
    default = str(Path(tempfile.gettempdir()) / 'cord-acceptance')
    run = sub.add_parser('run')
    run.add_argument('--base', default=default)
    run.add_argument('--keep', action='store_true')
    run.add_argument('command', nargs=argparse.REMAINDER)
    clean = sub.add_parser('collect')
    clean.add_argument('--base', default=default)
    clean.add_argument('--apply', action='store_true')
    clean.add_argument('--release', help='exact run name; release reviewed scratch, never evidence')
    copy = sub.add_parser('copy')
    copy.add_argument('source'); copy.add_argument('target')
    args = parser.parse_args()
    if args.op == 'copy':
        isolated_copy(args.source, args.target)
        return 0
    base = Path(args.base).absolute()
    if args.op == 'run':
        command = args.command[1:] if args.command[:1] == ['--'] else args.command
        if not command:
            parser.error('run needs a command after --')
        return execute(base, command, args.keep)
    private_dir(base)
    if args.release and not RUN_NAME.fullmatch(args.release):
        parser.error('release needs an exact managed run name')
    for path in sorted(base.iterdir()):
        if args.release and path.name != args.release:
            continue
        print(json.dumps({'run': path.name, 'status': collect_one(path, args.apply, bool(args.release))}))
    return 0


if __name__ == '__main__':
    sys.exit(main())
