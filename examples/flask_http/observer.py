"""One fixed Flask HTTP contract, outside submitted Python and inside native verify.

Runner owns isolated processes and sealed observations; Rust alone owns receipts
and task facts. Source identity excludes Python bytecode, which is never mounted.
"""
import hashlib
import ipaddress
import json
import math
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tarfile
import time
import uuid

from cord_environment import cord_task, start_state
from .judge import CASE_IDS, CONTRACT, OVERALL_CONTRACT, compact

COMMAND = "python3 -I /http/check.py"
DEV = "1aa75bf283c5b78149756381998ad35705d0c6e675136e519656bd3836cc162e"
MANIFEST = "43df642aa06e4f437582c7746865af7369d202ac31881f6cea135f5e176d7cfa"
RUNTIME = "8d697ee40840f4b79ca5aee86d1574295f190335a344316f61b51f264ed15795"
BEFORE = "6f2014d353d514e404c1f40e8f0a24e2bf62b941"
REFERENCE = "ce08bc704e24c01582052f5c544fae181d08386f"
OVERALL_REFERENCE = "a20bcff8dc4e263312cfd74c11e432bfe8c194c1"
IMAGE = "sha256:d2d1d27088a7661a5270f65d7b8c7e6a97db523a4346ac1505d5d98114bbfd62"
# Exact qualified dependency versions, not caller-supplied override authority.
# Keep the original runtime and its historical observations readable.
RUNTIME_PROFILES = {RUNTIME: {
    "image_id": IMAGE,
    "venv_sha256": "sha256:94c299f39c04e78fbabfff61b1016d4b3157fe3616e022d66fc475d7a9223133",
    "freeze_sha256": "sha256:5134323bf9c0ceb5e339946ae1c179eb55144cea4b9d22c37b292bc8de1cbc88",
    "requirements_sha256": "sha256:853f099d8f3c65b8a74eff2995c6421d1c0a9eee131d57fb09730d3f425d53cf"},
    # Rebuilt v2 material: docs/runs/bounded-recovery-entry-2026-10-08.md.
    # Same 16 package versions; new bytes are not the missing original venv.
    "d72ea0253ecaebbb3b88b860dc57237b0e6c0dcd91edee4c9f58c24e2ff198f3": {
        "image_id": IMAGE,
        "venv_sha256": "sha256:fd4b2ad892f1b2911321329273e2a9ce8922451badb7718b470acdca96fa05da",
        "freeze_sha256": "sha256:5134323bf9c0ceb5e339946ae1c179eb55144cea4b9d22c37b292bc8de1cbc88",
        "requirements_sha256": "sha256:853f099d8f3c65b8a74eff2995c6421d1c0a9eee131d57fb09730d3f425d53cf"}}
PUBLIC_MANIFEST = '335649ef2ca6a8192b1265a696aa4212e095515238f55bbecbd395799a5b1b17'
PUBLIC_RUNTIME = '902b28722bfdd35a90fff921d60240261872aeb1d0445e9874b9625981c37389'
PUBLIC_PROFILE = {'image_id': 'sha256:2333bd330d12de02514770b3585cad313644316047cdee24a7acfdece6de6efb', 'venv_sha256': 'sha256:530212f08f55476414e1e493bc091ae7d28fb1aac4adcb1c8db4d53cb8e742d0', 'freeze_sha256': 'sha256:ab5e5c4dd58a23fab8ccfcc3c058c830b789dec4b3426fe17d6a898ea54ec8c3', 'requirements_sha256': 'sha256:529f85d689df4b8b02230ea4dd887e4fdd521ba52a0d5799deeca1c63812b5a3'}
PATH = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
GIT_CONFIG = "[core]\nrepositoryformatversion = 0\nbare = false\nlogallrefupdates = true\n"
SERVICE = '''from pathlib import Path
import sys
sys.path.insert(0, '/sut/src')
import flask
assert Path(flask.__file__).resolve().is_relative_to(Path('/sut/src'))
from werkzeug.middleware.dispatcher import DispatcherMiddleware
from wsgiref.simple_server import make_server
app = flask.Flask(__name__)
app.secret_key = 'test key'
app.config.update(TESTING=True, SERVER_NAME='www.example.com:8080',
    APPLICATION_ROOT='/test', SESSION_COOKIE_DOMAIN='.example.com',
    SESSION_COOKIE_HTTPONLY=False, SESSION_COOKIE_SECURE=True,
    SESSION_COOKIE_PARTITIONED=True, SESSION_COOKIE_SAMESITE='Lax',
    SESSION_COOKIE_PATH='/')
@app.route('/')
def index():
    flask.session['testing'] = 42
    return 'Hello World'
@app.route('/clear')
def clear():
    flask.session.pop('testing', None)
    return 'Goodbye World'
def missing(environ, start_response):
    start_response('404 Not Found', [])
    return [b'']
server = make_server('0.0.0.0', 8080, DispatcherMiddleware(missing, {'/test': app}))
print('LISTENING', flush=True)
server.serve_forever()
'''
ROTATION_APPS = '''
# Session opening precedes the handler: each key configuration has its own app.
def rotation(name, key, fallbacks):
    other = flask.Flask(name)
    other.config.update(app.config)
    other.config.update(SECRET_KEY=key, SECRET_KEY_FALLBACKS=fallbacks)
    @other.route('/')
    def read():
        return dict(flask.session)
    if name == 'old':
        @other.route('/seed')
        def seed():
            flask.session['a'] = 1
            return ''
    return other
applications.update({
    '/rotation/old': rotation('old', 'test key', None),
    '/rotation/new': rotation('new', 'new test key', None),
    '/rotation/fallback': rotation('fallback', 'new test key', ['test key'])})
'''


MIDDLEWARE = r'''
import json as diagnostic_json
import traceback as diagnostic_traceback
class ApplicationDiagnostics:
    def __init__(self, application):
        self.application = application
    def __call__(self, environ, start_response):
        try:
            yield from self.application(environ, start_response)
        except Exception as exc:
            frames = [dict(file=f.filename[len('/sut/src/'):], line=f.lineno)
                      for f in diagnostic_traceback.extract_tb(exc.__traceback__)
                      if f.filename.startswith('/sut/src/')][-4:]
            clean = lambda s: ''.join(c if 32 <= ord(c) < 127 else '?' for c in s)
            error = dict(type=clean(type(exc).__name__)[:80],
                         message=clean(str(exc))[:240], frames=frames)
            for frame in error['frames']:
                frame['file'] = clean(frame['file'])[:160]
            body = b'Application error'
            start_response('500 Internal Server Error',
                           [('Content-Type', 'text/plain'), ('Content-Length', str(len(body))),
                            ('X-Cord-Application-Error', diagnostic_json.dumps(error, ensure_ascii=True))],
                           sys.exc_info())
            yield body
'''


def service_for(contract, *, diagnostics=True):
    if contract not in CASE_IDS:
        raise ValueError("unknown HTTP contract")
    service = SERVICE
    if diagnostics:
        service = service.replace("server = make_server", MIDDLEWARE + "\nserver = make_server").replace(
            "DispatcherMiddleware(missing, {'/test': app}))", "ApplicationDiagnostics(DispatcherMiddleware(missing, {'/test': app})))")
    if contract == CONTRACT:
        return service
    return service.replace("server = make_server", "applications = {'/test': app}\n" + ROTATION_APPS + "\nserver = make_server").replace(
        "DispatcherMiddleware(missing, {'/test': app})", "DispatcherMiddleware(missing, applications)")


CHECK = '''import importlib.util, json
from pathlib import Path
binding = json.loads(Path('/http/binding.json').read_text())
spec = importlib.util.spec_from_file_location('trusted_http', '/http/external_http_judge.py')
judge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(judge)
result = judge.evaluate(binding['endpoint'], binding['http_timeout_s'], binding['contract'])
if binding['contract'] == judge.OVERALL_CONTRACT:
    raw = (json.dumps(result, ensure_ascii=True) + '\\n').encode()
    Path('/http/observation.json').write_bytes(raw)
    result = judge.compact(raw)
print(json.dumps(result, ensure_ascii=True))
raise SystemExit({'pass': 0, 'failed': 1, 'inconclusive': 3}[result['status']])
'''


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def inventory(root, *, links=False, source=False):
    root = Path(root)
    if root.is_symlink() or not root.is_dir():
        raise ValueError("source/material root must be a regular directory")
    records = {}
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root)
        if source and ("__pycache__" in relative.parts or path.suffix in (".pyc", ".pyo")):
            continue
        mode = path.lstat().st_mode
        if stat.S_ISLNK(mode):
            if not links:
                raise ValueError("unsafe source symlink: " + str(relative))
            records[str(relative)] = {"symlink": os.readlink(path)}
        elif stat.S_ISREG(mode):
            records[str(relative)] = {"sha256": digest(path), "executable": bool(mode & stat.S_IXUSR)}
        elif not stat.S_ISDIR(mode):
            raise ValueError("unsupported source/material file: " + str(relative))
    encoded = json.dumps(records, sort_keys=True, separators=(",", ":")).encode()
    return "sha256:" + hashlib.sha256(encoded).hexdigest()


def snapshot(source, destination):
    expected = inventory(source, source=True)
    shutil.copytree(source, destination, symlinks=True,
                    ignore=lambda _, names: [n for n in names if n == "__pycache__" or n.endswith((".pyc", ".pyo"))])
    if inventory(destination, source=True) != expected or inventory(source, source=True) != expected:
        raise ValueError("source changed while sealing HTTP snapshot")
    return expected


def source_sha256(app):
    return inventory(Path(app) / "src", source=True)


def require_material_directory(value, option):
    if value is None:
        raise ValueError(option + " is required; provide the frozen experiment material explicitly")
    path = Path(value).expanduser().resolve()
    if not path.is_dir():
        raise ValueError(option + " material directory does not exist: " + str(path))
    return path


def dependency_profile(manifest, runtime):
    if manifest == PUBLIC_MANIFEST and runtime == PUBLIC_RUNTIME:
        return PUBLIC_PROFILE
    return RUNTIME_PROFILES.get(runtime) if manifest == MANIFEST else None


def material_profile(task):
    """Resolve a declared, exact dependency version without admitting its result."""
    task = Path(task)
    manifest_sha = digest(task / "manifest.json")
    if manifest_sha not in (MANIFEST, PUBLIC_MANIFEST):
        raise ValueError("HTTP contract requires the frozen Flask dev4 R2 material")
    path = task / ("runtime.json" if manifest_sha == PUBLIC_MANIFEST else "steps/round-2/tests/runtime.json")
    raw = path.read_bytes()
    runtime_sha = hashlib.sha256(raw).hexdigest()
    profile = dependency_profile(manifest_sha, runtime_sha)
    runtime = json.loads(raw)
    if (profile is None or runtime.get("schema") != "flask-four-round-runtime/v1"
            or any(runtime.get(k) != v for k, v in profile.items())):
        raise ValueError("HTTP dependency version is not registered or differs")
    if runtime_sha != RUNTIME and runtime.get("venv_host") != "runtime/venv":
        raise ValueError("versioned HTTP dependency must use the declared relative location")
    return {"manifest_sha256": manifest_sha, "runtime_sha256": runtime_sha, "runtime": runtime}


def observation(receipt, work_id, contract=CONTRACT, verify_id=None, verify_command=None):
    from cord_environment import review_obligation, final_verification
    verify_command = verify_command or COMMAND
    if not (final_verification.valid_command(verify_command, verify_id)
            or verify_id != final_verification.IDENT and review_obligation.valid_command(verify_command, verify_id)):
        raise ValueError("unsupported HTTP verification command")
    if contract not in CASE_IDS:
        raise ValueError("unknown HTTP contract")
    if (receipt.get("reused") or receipt.get("timed_out") or receipt.get("cancelled")
            or receipt.get("recording", {}).get("work_id") != work_id
            or receipt.get("recording", {}).get("status") != "recorded"
            or receipt.get("command") != verify_command
            or verify_id is not None and receipt.get("id") != verify_id):
        raise ValueError("HTTP observation lacks a fresh recorded native verification")
    value = json.loads(receipt.get("output_tail", ""))
    if not isinstance(value, dict) or value.get("contract") != contract:
        raise ValueError("HTTP observation contract differs")
    cases = value.get("cases")
    ids, count = CASE_IDS[contract], len(CASE_IDS[contract])
    if (value.get("cases_total") != count or not isinstance(cases, list) or len(cases) > count
            or any(not isinstance(c, dict) for c in cases)
            or [c.get("id") for c in cases] != list(ids[:len(cases)])
            or any(c.get("status") not in ("pass", "failed", "inconclusive", "not_run") for c in cases)
            or any(type(value.get(k)) is not int or not 0 <= value[k] <= count for k in ("cases_pass", "cases_fail"))
            or value["cases_pass"] != sum(c["status"] == "pass" for c in cases)
            or value["cases_fail"] != sum(c["status"] == "failed" for c in cases)
            or value.get("status") == "pass" and (len(cases) != count or value["cases_pass"] != count or value["cases_fail"] != 0)):
        raise ValueError("HTTP observation case inventory differs")
    skipped = [c for c in cases if c["status"] == "not_run"]
    seed = value.get("rotation_seed", {})
    checks = seed.get("checks", {}) if isinstance(seed, dict) else {}
    seed_failed = (contract == OVERALL_CONTRACT and isinstance(seed, dict)
        and seed.get("status") == "failed" and seed.get("path") == "/rotation/old/seed"
        and type(seed.get("http_status")) is int and 100 <= seed["http_status"] <= 599
        and isinstance(checks, dict)
        and set(checks) == {"http_200", "one_session_cookie", "bounded_cookie_input", "nonempty_session_cookie"}
        and all(type(v) is bool for v in checks.values()) and not all(checks.values())
        and checks["http_200"] == (seed["http_status"] == 200)
        and seed.get("reason") == ("session_cookie_invalid" if checks["http_200"] else "http_status_not_200"))
    if (type(value.get("cases_not_run", 0)) is not int or value.get("cases_not_run", 0) != len(skipped)
            or skipped and (not seed_failed or value.get("status") != "failed"
                or [c["id"] for c in skipped] != list(CASE_IDS[OVERALL_CONTRACT][2:])
                or any(c.get("dependency") != "rotation_seed" or c.get("reason") != "rotation_seed_failed"
                       or "checks" in c or "http_status" in c for c in skipped))
            or isinstance(seed, dict) and seed.get("status") == "failed" and (not seed_failed or not skipped)
            or value.get("status") == "failed" and (len(cases) != count
                or any(c["status"] == "inconclusive" for c in cases)
                or value["cases_fail"] < 1 and not seed_failed)):
        raise ValueError("HTTP observation failure or dependency inventory differs")
    expected = {"pass": 0, "failed": 1, "inconclusive": 3}.get(value.get("status"))
    if (expected is None or type(receipt.get("exit_code")) is not int
            or receipt["exit_code"] != expected
            or receipt.get("result") != ("pass" if expected == 0 else "fail")):
        raise ValueError("HTTP observation and native exit/result differ")
    return value


class HttpFeedback:
    command = COMMAND
    contract = CONTRACT

    def __init__(self, task, out, bench, contract=CONTRACT):
        if contract not in CASE_IDS:
            raise ValueError("unknown HTTP contract")
        self.contract = contract
        self.task, self.out, self.bench = Path(getattr(task, "path", task)).resolve(), Path(out).resolve(), bench
        self.context = {}
        self.runtime_sha256 = None  # Runner pins the installed native bytes before the first model call.
        self.judge_image = None
        self.material = material_profile(self.task)
        manifest, self.runtime = json.loads((self.task / "manifest.json").read_text()), self.material["runtime"]
        if self.material["manifest_sha256"] == MANIFEST and (manifest["candidate_digest"] != DEV or manifest["rounds"][1]["before"] != BEFORE
                or manifest["rounds"][1]["end"] != REFERENCE
                or contract == OVERALL_CONTRACT and manifest["rounds"][3]["end"] != OVERALL_REFERENCE):
            raise ValueError("HTTP contract source pair differs")
        self.venv = Path(self.runtime["venv_host"])
        if not self.venv.is_absolute():
            self.venv = self.task / self.venv
            if self.venv.parent.is_symlink() or not self.venv.resolve().is_relative_to(self.task):
                raise ValueError("HTTP dependency location escapes the declared material")
        self.judge = Path(__file__).with_name("judge.py").read_bytes()
        self.observer_path = str(Path(__file__).resolve())
        self.observer_sha256 = "sha256:" + digest(self.observer_path)
        self.artifact = {"path": self.observer_path, "sha256": self.observer_sha256,
                         "judge_sha256": "sha256:" + digest(Path(__file__).with_name("judge.py"))}
        if inventory(self.venv, links=True) != self.runtime["venv_sha256"]:
            raise ValueError("HTTP dependency material differs")

    def check(self, app, home, bound_task, label, timeout, *, final=False, verify_id=None,
              request_id=None, expected_basis=None, verify_command=None, expected_conditions=None):
        from cord_environment import review_obligation, final_verification
        verify_command = verify_command or COMMAND
        if not (final_verification.valid_command(verify_command, verify_id) and final
                or verify_id != final_verification.IDENT and review_obligation.valid_command(verify_command, verify_id)):
            raise ValueError("unsupported HTTP verification command")
        if not re.fullmatch(r"[A-Za-z0-9_.-]+", label) or label in (".", ".."):
            raise ValueError("unsafe HTTP evidence label")
        if not math.isfinite(timeout) or timeout <= 0 or not bound_task.container or not bound_task.work_id:
            raise ValueError("HTTP check requires a bounded, bound Docker task")
        state = self.out / "http" / label
        state.mkdir(parents=True, exist_ok=False)
        started, calls, owned = time.monotonic(), [], []
        deadline = started + timeout
        network = "cord-http-" + uuid.uuid4().hex
        network_owned = False
        row = {"receipt": None, "raw": None, "observation": None, "binding": {}, "calls": calls}
        failure = None

        def save():
            (state / "check.json").write_text(json.dumps(row, indent=2) + "\n")

        def remaining():
            if self.bench.CANCEL_SIGNAL:
                raise InterruptedError("HTTP check cancelled; no subsequent action launched")
            value = deadline - time.monotonic()
            if value <= 0:
                raise TimeoutError("HTTP check budget exhausted")
            return value

        def call(argv, limit=10):
            raw = self.bench.run_group(argv, cwd=bound_task.app, timeout=min(limit, remaining()))
            calls.append({"argv": argv, **raw})
            save()
            if raw.get("cancelled") or raw.get("timed_out") or raw["rc"]:
                raise ValueError("HTTP preparation failed; see " + str(state / "check.json"))
            return raw["stdout"]

        try:
            remaining()
            prefix, native = Path(home) / ".cord-plg", Path(home) / ".cord-plg/bin"
            if prefix.is_symlink() or not prefix.is_dir() or inventory(native) != self.runtime_sha256:
                raise ValueError("HTTP native runtime differs from the pre-agent pin")
            if start_state._source(bound_task.app) is None:
                raise ValueError("HTTP native verification requires standalone Git metadata")
            source = snapshot(Path(app) / "src", state / "src")
            (state / "service.py").write_text(service_for(self.contract, diagnostics=not final))
            # This generated, nonsecret fixture is mounted read-only for UID 65534.
            # Leave the caller's restrictive umask and all other material untouched.
            (state / "service.py").chmod(0o644)
            (state / "external_http_judge.py").write_bytes(self.judge)
            (state / "check.py").write_text(CHECK)
            (state / "trusted-git-config").write_text(GIT_CONFIG)
            if self.contract == OVERALL_CONTRACT:
                (state / "observation.json").write_text("")
            if material_profile(self.task) != self.material or inventory(self.venv, links=True) != self.runtime["venv_sha256"]:
                raise ValueError("HTTP dependency material changed")
            image = self.runtime["image_id"]
            if call(["docker", "image", "inspect", "-f", "{{.Id}}", image]).strip() != image:
                raise ValueError("HTTP service image differs")
            judge_image = call(["docker", "image", "inspect", "-f", "{{.Id}}", bound_task.container.image]).strip()
            if not re.fullmatch(r"sha256:[0-9a-f]{64}", judge_image) or judge_image != self.judge_image:
                raise ValueError("HTTP judge image differs from the pre-agent pin")
            self.bench.ACTIVE["networks"].append(network)
            network_owned = True
            call(["docker", "network", "create", "--internal", network])
            name = network + "-sut"
            self.bench.ACTIVE["services"].append(name)
            owned.append(name)
            flags = ["--network", network, "--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                     "--pids-limit", "64", "--cpus", "1", "--memory", "256m", "--tmpfs", "/tmp:rw,nosuid,nodev,size=32m"]
            call(["docker", "run", "-d", "--name", name, *flags, "--user", "65534:65534",
                  "-v", f"{state}/src:/sut/src:ro", "-v", f"{self.venv}:/venv:ro",
                  "-v", f"{state}/service.py:/fixture/service.py:ro", "--entrypoint", "/usr/bin/env", image,
                  "-i", "PATH=" + PATH, "/venv/bin/python", "-I", "-B", "/fixture/service.py"])
            ready = min(deadline, time.monotonic() + 5)

            def ready_left():
                left = min(remaining(), ready - time.monotonic())
                if left <= 0:
                    raise TimeoutError("HTTP service readiness deadline exhausted")
                return left

            while True:
                logs = call(["docker", "logs", name], ready_left())
                inspected = call(["docker", "inspect", name], ready_left())
                info = json.loads(inspected)
                if not isinstance(info, list) or len(info) != 1 or not isinstance(info[0], dict):
                    raise ValueError("HTTP service inspect is invalid")
                info = info[0]
                if info.get("State", {}).get("Running") is not True:
                    raise ValueError("HTTP service is not running; see inspect/log diagnostics")
                address = info["NetworkSettings"]["Networks"][network]["IPAddress"]
                if not isinstance(address, str) or not address:
                    raise ValueError("HTTP service network address is invalid")
                parsed = ipaddress.IPv4Address(address)
                if parsed.is_unspecified or parsed.is_loopback or parsed.is_multicast:
                    raise ValueError("HTTP service network address is invalid")
                ready_left()
                if "LISTENING" in logs.splitlines():
                    break
                time.sleep(min(.1, ready_left()))
            binding = {**self.context, "contract": self.contract, "work_id": bound_task.work_id, "label": label, "final": final,
                       "source_sha256": source, "image": image, "judge_image": judge_image,
                       "native_runtime_sha256": self.runtime_sha256,
                       "venv_sha256": self.runtime["venv_sha256"], "manifest_sha256": self.material["manifest_sha256"],
                       "runtime_sha256": self.material["runtime_sha256"], "endpoint": f"http://{address}:8080", "network": network, "container": name,
                       "http_timeout_s": min(10 if self.contract == OVERALL_CONTRACT else 3, remaining()),
                       "materials": {p: "sha256:" + digest(state / p)
                                     for p in ("service.py", "external_http_judge.py", "check.py", "trusted-git-config")}}
            if verify_id is not None:
                binding["verify_id"] = verify_id
            if verify_command != COMMAND:
                binding["verify_command"] = verify_command
            if request_id is not None:
                binding.update(request_id=request_id, expected_basis=expected_basis)
            if expected_conditions is not None:
                binding["expected_conditions"] = expected_conditions
            row["binding"] = binding
            (state / "binding.json").write_text(json.dumps(binding, indent=2) + "\n")
            save()
            def transport(argv, limit, stdin):
                # No inherited credentials, proxy, global Git hooks or writable executable search path.
                env = ["HOME=/root", "PATH=" + PATH, "CORD_PLG_PREFIX=/root/.cord-plg",
                       "CORD_PLG_WORK_ID=" + bound_task.work_id, "CORD_PLG_VERIFY_TIERS=0",
                       "GIT_CONFIG_GLOBAL=/dev/null", "GIT_CONFIG_SYSTEM=/dev/null", "GIT_CONFIG_COUNT=3",
                       "GIT_CONFIG_KEY_0=core.fsmonitor", "GIT_CONFIG_VALUE_0=false",
                       "GIT_CONFIG_KEY_1=core.hooksPath", "GIT_CONFIG_VALUE_1=/dev/null",
                       "GIT_CONFIG_KEY_2=safe.directory", "GIT_CONFIG_VALUE_2=*"]
                raw = self.bench.in_container([*flags, "-w", "/app", "-v", f"{bound_task.app}:/app:ro",
                    "-v", f"{state / 'trusted-git-config'}:/app/.git/config:ro",
                    "-v", f"{home}:/root", "-v", f"{Path(home) / '.cord-plg/bin'}:/root/.cord-plg/bin:ro",
                    *sum((["-v", f"{state / p}:/http/{p}:ro"] for p in
                           ("binding.json", "check.py", "external_http_judge.py")), []),
                    *(["-v", f"{state / 'observation.json'}:/http/observation.json:rw"]
                      if self.contract == OVERALL_CONTRACT else []),
                    "--entrypoint", "/usr/bin/env", judge_image, "-i", *env, *argv],
                    cwd=bound_task.app, timeout=min(limit, remaining()), stdin=stdin)
                calls.append({"kind": "native_mcp", **raw})
                save()
                return raw

            native_timeout = max(1, min(3600, math.floor(remaining() - 7)))
            if remaining() < 8:
                raise TimeoutError("HTTP budget cannot cover native verification and cleanup")
            arguments = {"command": verify_command, "fresh": True, "timeout_s": native_timeout}
            if verify_id is not None:
                arguments["id"] = verify_id
            if request_id is not None:
                arguments.update(request_id=request_id, expected_basis=expected_basis)
            if expected_conditions is not None:
                arguments["expected_conditions"] = expected_conditions
            receipt, raw = bound_task.mcp("verify", arguments,
                label, timeout=remaining(), execute=None, transport=transport)
            row.update(receipt=receipt, raw=raw)
            row["observation"] = observation(receipt, bound_task.work_id, self.contract, verify_id, verify_command)
            if self.contract == OVERALL_CONTRACT:
                validate_observation_file(state, row["observation"])
            if inventory(Path(app) / "src", source=True) != source or inventory(state / "src", source=True) != source:
                raise ValueError("HTTP source changed during verification")
            if prefix.is_symlink() or inventory(native) != self.runtime_sha256:
                raise ValueError("HTTP native runtime changed during verification")
            if material_profile(self.task) != self.material or inventory(self.venv, links=True) != self.runtime["venv_sha256"]:
                raise ValueError("HTTP dependency material changed during verification")
            call(["docker", "logs", name])
            remaining()
        except (ValueError, OSError, KeyError, TypeError) as exc:
            failure = exc
            row["error"] = str(exc)
            if isinstance(exc, cord_task.QueryFailure):
                row["raw"] = exc.reference
        finally:
            cleanup_started = time.monotonic()
            # A fully cleaned-up normal child no longer owns a cleanup deadline.
            native_deadlines = [c.get("cleanup", {}).get("deadline_monotonic", cleanup_started + 10)
                                for c in calls if c.get("kind") == "native_mcp" and not (
                                    c.get("rc") == 0 and c.get("cancelled") is False
                                    and c.get("timed_out") is False and c.get("container_cleanup") == "pass"
                                    and c.get("cleanup", {}).get("leader_reaped") is True
                                    and c.get("cleanup", {}).get("output_drained") is True)]
            cleanup_deadline = min([self.bench.cleanup_deadline(), *native_deadlines])
            unconfirmed = []
            for kind, name in [("container", n) for n in reversed(owned)] + ([("network", network)] if network_owned else []):
                left = cleanup_deadline - time.monotonic()
                argv = ["docker", "rm", "-f", name] if kind == "container" else ["docker", "network", "rm", name]
                try:
                    if left <= 0:
                        raise TimeoutError("HTTP cleanup deadline exhausted")
                    began = time.monotonic()
                    p = subprocess.run(argv, capture_output=True, timeout=left, text=True)
                    calls.append({"kind": "cleanup", "argv": argv, "rc": p.returncode,
                                  "stdout": p.stdout, "stderr": p.stderr, "wall_s": time.monotonic() - began})
                    if p.returncode:
                        raise ValueError("HTTP cleanup not confirmed")
                    self.bench.ACTIVE["services" if kind == "container" else "networks"].remove(name)
                except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
                    unconfirmed.append({"resource": name, "error": str(exc)})
            cleanup_wall = time.monotonic() - cleanup_started
            row["cleanup"] = {"status": "inconclusive" if unconfirmed or cleanup_wall > 10 else "pass",
                              "unconfirmed": unconfirmed, "wall_s": cleanup_wall}
            row["wall_s"] = time.monotonic() - started
            if self.bench.CANCEL_SIGNAL:
                row.update(cancelled=True, signal=self.bench.CANCEL_SIGNAL)
            save()
        if failure or row.get("cancelled") or row["cleanup"]["status"] != "pass":
            raise ValueError("HTTP check inconclusive; see " + str(state / "check.json")) from failure
        return {k: row[k] for k in ("receipt", "raw", "observation", "binding")} | {
            "evidence": cord_task.sealed(self.out, state / "check.json")}


def validate_observation_file(state, summary):
    path = Path(state) / "observation.json"
    if path.is_symlink() or not path.is_file() or path.stat().st_size > 200000 or compact(path.read_bytes()) != summary:
        raise ValueError("HTTP full observation differs from native summary")


def validate_check(directory, item, work_id, contract=CONTRACT, verify_id=None, verify_command=None):
    directory = Path(directory).resolve()
    ref = item["evidence"]
    path = directory / ref["path"]
    if not path.resolve().is_relative_to(directory) or cord_task.sealed(directory, path) != ref:
        raise ValueError("HTTP check evidence differs")
    saved = json.loads(path.read_text())
    if any(saved[k] != item[k] for k in ("receipt", "raw", "observation", "binding")) or saved.get("error") or saved.get("cancelled"):
        raise ValueError("HTTP check projection differs")
    binding = saved["binding"]
    profile = dependency_profile(binding.get("manifest_sha256"), binding.get("runtime_sha256"))
    if (binding["work_id"] != work_id or binding["contract"] != contract
            or binding.get("verify_id") != verify_id
            or profile is None
            or binding["image"] != profile["image_id"] or binding["venv_sha256"] != profile["venv_sha256"]
            or not re.fullmatch(r"sha256:[0-9a-f]{64}", binding["judge_image"])
            or not re.fullmatch(r"sha256:[0-9a-f]{64}", binding["native_runtime_sha256"])
            or set(binding["materials"]) != {"service.py", "external_http_judge.py", "check.py", "trusted-git-config"}
            or saved["cleanup"]["status"] != "pass" or saved["cleanup"]["wall_s"] > 10
            or saved["cleanup"]["unconfirmed"]):
        raise ValueError("HTTP binding or cleanup differs")
    if json.loads((path.parent / "binding.json").read_text()) != binding:
        raise ValueError("HTTP sealed binding differs")
    if inventory(path.parent / "src", source=True) != binding["source_sha256"]:
        raise ValueError("HTTP sealed source differs")
    if contract == OVERALL_CONTRACT:
        validate_observation_file(path.parent, item["observation"])
    if "request_id" in binding and (
            item["receipt"].get("verification_request_id") != binding["request_id"]
            or item["receipt"].get("basis") != binding["expected_basis"]):
        raise ValueError("HTTP request identity or native basis differs")
    if binding.get("expected_conditions") is not None and (
            item["receipt"].get("conditions_sha256") != binding["expected_conditions"]
            or item["receipt"].get("conditions_window") != "pass"):
        raise ValueError("HTTP native task conditions differ")
    for name, expected in binding["materials"].items():
        if name not in ("service.py", "external_http_judge.py", "check.py", "trusted-git-config") or "sha256:" + digest(path.parent / name) != expected:
            raise ValueError("HTTP sealed material differs")
    raw_ref = item["raw"]
    raw_path = directory / raw_ref["path"]
    if not raw_path.resolve().is_relative_to(directory) or cord_task.sealed(directory, raw_path) != raw_ref:
        raise ValueError("HTTP native evidence differs")
    raw = json.loads(raw_path.read_text())
    if (raw["arguments"].get("fresh") is not True or raw["arguments"].get("command") != (verify_command or COMMAND)
            or raw["arguments"].get("id") != verify_id
            or raw["arguments"].get("request_id") != binding.get("request_id")
            or raw["arguments"].get("expected_basis") != binding.get("expected_basis")
            or raw["arguments"].get("expected_conditions") != binding.get("expected_conditions")
            or raw["rc"] != 0 or raw.get("timed_out") or raw.get("cancelled")
            or cord_task.mcp_content(raw["stdout"]) != item["receipt"]
            or item["binding"].get("verify_command", COMMAND) != (verify_command or COMMAND)
            or observation(item["receipt"], work_id, contract, verify_id, verify_command) != item["observation"]):
        raise ValueError("HTTP native receipt or fresh observation differs")
