"""File transport to the existing isolated verifier; no task or receipt reducer.

Only this supervisor writes responses/journal. The agent sees a read-only route
and response mount, plus a request inbox. Pending operations are never retried:
this journal deduplicates transport execution, not Cord's native task history.
A separate worker process reuses the Runner's resource owner without sharing
its single foreground process/container slots with the model host.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import threading
import time
from types import SimpleNamespace

from . import cord_task
from . import feedback_loop
from . import review_obligation
from . import final_verification

ROUTE = "cord-public-verification-route/v1"
REQUEST = "cord-public-verification-request/v1"
RESPONSE = "cord-public-verification-response/v1"
IDENT = re.compile(r"[A-Za-z0-9_.-]{1,128}")
HASH = re.compile(r"sha256:[0-9a-f]{64}")
MAX_BYTES = 131072
BUSINESS_OBSERVERS = {"cord-business/v1": "observer.py",
                      "cord-construction-maintenance/v1": "maintenance.py"}


def installed_observer(run):
    """Resolve only registered contracts; load_observer still verifies source pins."""
    sample, filename = "flask_http", "observer.py"
    if run.get("business"):
        sample = "business"
        filename = BUSINESS_OBSERVERS[run["business_evidence"]["contract"]]
    local = Path(__file__).resolve().parents[2] / "examples" / sample / filename
    return load_observer({**run["inputs"]["observer"], "path": str(local)})


def encoded(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def hashed(value):
    return "sha256:" + hashlib.sha256(encoded(value)).hexdigest()


def read(path):
    if path.is_symlink():
        raise ValueError("public verification path is a symlink")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_BYTES:
            raise ValueError("public verification message is not bounded regular data")
        raw = stream.read(MAX_BYTES + 1)
    if len(raw) > MAX_BYTES:
        raise ValueError("public verification message exceeds limit")
    def pairs(items):
        value = {}
        for key, item in items:
            if key in value:
                raise ValueError("duplicate public verification field")
            value[key] = item
        return value
    return json.loads(raw, object_pairs_hook=pairs)


def write(path, value, *, exclusive=False):
    raw = encoded(value) + b"\n"
    if exclusive:
        with path.open("xb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
    else:
        temp = path.with_suffix(".publishing")
        with temp.open("wb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temp, path)


def validate_request(value, route, filename):
    fields = {"schema", "route_id", "request_id", "workspace", "work_id", "id", "command",
              "contract_sha256", "basis", "timeout_s", "fresh", "request_sha256"}
    if isinstance(value, dict) and "conditions_sha256" in value:
        fields.add("conditions_sha256")
        if not isinstance(value["conditions_sha256"], str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", value["conditions_sha256"]):
            raise ValueError("invalid public verification conditions")
    if not isinstance(value, dict) or set(value) != fields or value["schema"] != REQUEST:
        raise ValueError("invalid public verification request fields")
    ident = value["request_id"]
    if not isinstance(ident, str) or not IDENT.fullmatch(ident) or ident in (".", "..") or ident.endswith(".cancel") or filename != ident + ".json":
        raise ValueError("invalid public verification request identity")
    for key in ("route_id", "workspace", "work_id", "id", "command", "contract_sha256"):
        if value[key] != route[key]:
            raise ValueError("public verification request differs: " + key)
    if (type(value["timeout_s"]) is not int or not 3 <= value["timeout_s"] <= route["timeout_s_max"]
            or type(value["fresh"]) is not bool or not isinstance(value["basis"], dict) or not value["basis"]):
        raise ValueError("invalid public verification deadline, fresh or basis")
    if value["request_sha256"] != hashed({k: v for k, v in value.items() if k != "request_sha256"}):
        raise ValueError("public verification request digest differs")
    return value


class Broker:
    def __init__(self, directory, route, execute, *, cancelled=lambda: False, quota=1, launch=None, running=lambda ident: False, restore=True, epoch=None):
        self.directory, self.route, self.execute = Path(directory), route, execute
        self.cancelled, self.quota, self.executions = cancelled, quota, []
        self.seen, self.rejected = {}, set()
        self.launch, self.running = launch, running
        self.epoch, self.recovered_claims = epoch, []
        if restore and (quota == 2 or launch):
            claimed = {}
            for path in (self.directory / "journal").glob("*.request.json"):
                value = read(path)
                if value["route_id"] != route["route_id"]:
                    continue
                validate_request(value, route, value["request_id"] + ".json")
                result = path.with_name(value["request_id"] + ".result.json")
                if not result.exists():
                    raise ValueError("public claim outcome unknown; restart cannot restore quota")
                saved = read(result)
                if saved.get("request_sha256") != value["request_sha256"]:
                    raise ValueError("public claim digest differs")
                if "sequence" in saved:
                    self.recovered_claims.append(value["request_id"])
                    # Missing legacy epoch is ambiguous: conservatively retain quota.
                    if launch and saved.get("epoch", epoch) != epoch:
                        continue
                    sequence = saved["sequence"]
                    if type(sequence) is not int or not 1 <= sequence <= quota or sequence in claimed:
                        raise ValueError("public claim sequence differs")
                    claimed[sequence] = value["request_id"]
            if sorted(claimed) != list(range(1, len(claimed) + 1)):
                raise ValueError("public claim sequence is incomplete")
            self.executions = [claimed[k] for k in sorted(claimed)]

    def handle(self, path):
        value = validate_request(read(path), self.route, path.name)
        ident, digest = value["request_id"], value["request_sha256"]
        request = self.directory / "journal" / (ident + ".request.json")
        result = self.directory / "journal" / (ident + ".result.json")
        response = self.directory / "view/responses" / (ident + ".json")
        envelope = {"schema": RESPONSE, "route_id": self.route["route_id"],
                    "request_id": ident, "request_sha256": digest}
        cancelled_path = self.directory / "view/requests" / (ident + ".cancel.json")
        if cancelled_path.exists() or cancelled_path.is_symlink():
            write(response, {**envelope, "error": "request cancellation is retained; execution and receipt reuse refused"})
            return
        if request.exists():
            if read(request) != value:
                # Do not overwrite the original response with another payload.
                raise ValueError("public verification request id was reused with changed payload")
            if result.exists():
                saved = read(result)
                if "response" not in saved and self.running(ident):
                    return
                write(response, saved.get("response", {**envelope,
                    "error": "previous execution outcome unknown; automatic rerun refused"}))
                return
            write(response, {**envelope, "error": "previous execution outcome unknown; automatic rerun refused"})
            return
        write(request, value, exclusive=True)  # claim before any external effect
        claim = {}
        try:
            if self.cancelled():
                raise ValueError("public verification service cancelled")
            if len(self.executions) >= self.quota:
                count = "one" if self.quota == 1 else "two"
                raise ValueError(f"this frozen opportunity permits {count} new verifications; retry the same request id to retrieve it")
            self.executions.append(ident)
            if self.quota == 2 or self.launch:
                claim = {"sequence": len(self.executions)}
                if self.launch:
                    claim["epoch"] = self.epoch
                write(result, {"request_sha256": digest, **claim}, exclusive=True)
            if self.launch:
                self.launch(value)
                return
        except (ValueError, OSError, KeyError, TypeError) as exc:
            reply = {**envelope, "error": str(exc)}
            write(result, {"request_sha256":digest, "response":reply, "error":str(exc), **claim}, exclusive=not bool(claim))
            write(response, reply)
            return
        self.complete(value, claim)

    def complete(self, value, claim):
        ident, digest = value["request_id"], value["request_sha256"]
        result = self.directory / "journal" / (ident + ".result.json")
        response = self.directory / "view/responses" / (ident + ".json")
        envelope = {"schema":RESPONSE, "route_id":self.route["route_id"], "request_id":ident, "request_sha256":digest}
        cancelled_path = self.directory / "view/requests" / (ident + ".cancel.json")
        try:
            item = self.execute(value)
            receipt = item["receipt"]
            if self.cancelled() or cancelled_path.exists() or cancelled_path.is_symlink():
                raise ValueError("public verification cancelled; no success delivered")
            if (receipt.get("verification_request_id") != ident or receipt.get("basis") != value["basis"]
                    or receipt.get("id") != self.route["id"] or receipt.get("command") != self.route["command"]
                    or receipt.get("recording", {}).get("work_id") != self.route["work_id"]
                    or receipt.get("recording", {}).get("status") != "recorded"
                    or receipt.get("timed_out") or receipt.get("cancelled") or receipt.get("reused")):
                raise ValueError("isolated native receipt differs from the request or is inconclusive")
            reply = {**envelope, "receipt": receipt}
            saved = {"request_sha256": digest, "response": reply, "check": item}
        except (ValueError, OSError, KeyError, TypeError) as exc:
            reply = {**envelope, "error": str(exc)}
            saved = {"request_sha256": digest, "response": reply, "error": str(exc)}
        write(result, {**saved, **claim}, exclusive=not bool(claim))
        write(response, reply)

    def poll(self):
        for path in sorted((self.directory / "view/requests").glob("*.json")):
            if self.cancelled():
                break
            if path.name.endswith(".cancel.json"):
                continue
            try:
                info = path.lstat()
                identity = (info.st_ino, info.st_size, info.st_mtime_ns)
                response = self.directory / "view/responses" / path.name
                if self.running(path.stem):
                    continue
                if self.seen.get(path.name) == identity and (response.exists() or path.name in self.rejected):
                    continue
                self.seen[path.name] = identity
                self.handle(path)
            except (ValueError, OSError, KeyError, TypeError) as exc:
                self.rejected.add(path.name)
                # Malformed/unbound messages cannot select an output path or
                # cause an execution. Retain their rejection for the audit.
                with (self.directory / "rejected.jsonl").open("a") as stream:
                    stream.write(json.dumps({"file": path.name, "error": str(exc)}) + "\n")


def load_observer(artifact):
    import importlib.util
    path = Path(artifact["path"]).resolve()
    judge = path.with_name("judge.py")
    if (not path.is_file() or judge.is_symlink() or not judge.is_file()
            or cord_task.material_digest(path) != artifact["sha256"]
            or cord_task.material_digest(judge) != artifact["judge_sha256"]):
        raise ValueError("observer material changed")
    dependencies = artifact.get("dependencies", {})
    if (not isinstance(dependencies, dict) or len(dependencies) > 8
            or any(not isinstance(name, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*\.py", name)
                   or name in (path.name, "judge.py") for name in dependencies)):
        raise ValueError("invalid observer dependency inventory")
    for name, expected in dependencies.items():
        dependency = path.parent / name
        if dependency.is_symlink() or not dependency.is_file() or cord_task.material_digest(dependency) != expected:
            raise ValueError("observer dependency changed: " + name)
    name = "cord_environment_sample_" + hashlib.sha256(encoded(artifact)).hexdigest()[:24]
    spec = importlib.util.spec_from_file_location(name, path, submodule_search_locations=[str(path.parent)])
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def factory_for(module):
    """Sample adapters supply observations; native verification owns verdicts."""
    return getattr(module, "Feedback", None) or module.HttpFeedback


def serve(settings, epoch, observer_factory=None, request_id=None):
    from . import execution as bench
    directory = Path(settings["directory"])
    route = read(directory / "view/config.json")
    app, home, out = (Path(settings[k]) for k in ("app", "home", "out"))
    task = cord_task.CordTask(app, home, out, bench.run_group,
                             SimpleNamespace(image=settings["image"]), verify_tiers_off=True)
    task.work_id = route["work_id"]
    module = None if observer_factory else load_observer(settings["observer"])
    factory = observer_factory or factory_for(module)
    observer = factory(settings["task"], out, bench, settings["contract"])
    observer.runtime_sha256, observer.judge_image = settings["runtime_sha256"], settings["judge_image"]
    observer.context = settings["context"]
    bench.RUN_DEADLINE = settings.get("deadline")

    def execute(request):
        feedback_loop.check_materials(settings["feedback"], app, bench.material_digest)
        label = settings["label"]
        if feedback_loop.public_quota(settings["feedback"]) == 2:
            label += "." + request["request_sha256"][7:]
        return observer.check(app, home, task, label, request["timeout_s"] - 2,
            verify_id=route["id"], verify_command=route["command"],
            request_id=request["request_id"], expected_basis=request["basis"],
                              **({"expected_conditions": request["conditions_sha256"]} if "conditions_sha256" in request else {}))

    return run_service(directory, route, execute, epoch, bench,
                       quota=feedback_loop.public_quota(settings["feedback"]), request_id=request_id,
                       child_command=[*settings["worker_command"], str(directory / (epoch + ".settings.json")), epoch])


def run_service(directory, route, execute, epoch, bench, *, quota=1, child_command=None, request_id=None):
    """Own one broker's cancellation and cleanup, independent of its verifier.

    The installed acceptance uses the same owner with a small native command;
    production supplies HttpFeedback.check. Neither supplies native verdicts.
    """
    directory = Path(directory)
    active = {"request": None}
    finished = threading.Event()
    children = {}
    child_cleanup_unknown = []
    def launch(request):
        # Popen handles remain owned/unreaped here; never signal a reconstructed PID.
        if len(children) >= 2:
            raise ValueError("managed parallel capacity exhausted; no execution launched")
        env = cord_task.clean_env()
        env["PYTHONPATH"] = str(Path(__file__).resolve().parents[1])
        children[request["request_id"]] = subprocess.Popen([*child_command, request["request_id"]],
            env=env, start_new_session=True)

    def watch_cancel():
        while not finished.wait(.05):
            request = active["request"]
            if request is None:
                continue
            path = directory / "view/requests" / (request["request_id"] + ".cancel.json")
            if not path.exists():
                continue
            try:
                value = read(path)
                if (set(value) == {"request_sha256", "reason"}
                        and value["request_sha256"] == request["request_sha256"]
                        and value["reason"] in ("cancelled", "timed_out")):
                    os.kill(os.getpid(), signal.SIGTERM)
                    return
            except (ValueError, OSError, TypeError):
                continue

    def execute_active(request):
        active["request"] = request
        try:
            return execute(request)
        finally:
            active["request"] = None

    broker = Broker(directory, route, execute_active, cancelled=lambda: bool(bench.CANCEL_SIGNAL)
                    or bool(bench.RUN_DEADLINE and time.monotonic() >= bench.RUN_DEADLINE), quota=quota,
                    launch=launch if child_command and request_id is None else None,
                    running=lambda ident: ident in children, restore=request_id is None, epoch=epoch)
    if child_command and request_id is None:
        # A recovered claim supplies no process handle. Never claim cleanup
        # from a PID in a file or from the mere existence of a response.
        for ident in broker.recovered_claims:
            saved = read(directory / "journal" / (ident + ".result.json"))
            reports = directory.glob("*." + ident + ".cleanup.json")
            if "response" not in saved or not any(read(p).get("result") == "pass" for p in reports):
                child_cleanup_unknown.append(ident)
    watcher = threading.Thread(target=watch_cancel, daemon=True)
    with bench.cancellation_scope():
        try:
            watcher.start()
            if request_id is not None:
                value = validate_request(read(directory / "journal" / (request_id + ".request.json")), route, request_id + ".json")
                claim = read(directory / "journal" / (request_id + ".result.json"))
                broker.complete(value, {k:claim[k] for k in ("sequence", "epoch") if k in claim})
                return 0
            write(directory / (epoch + ".ready.json"), {"pid": os.getpid(), "route_id": route["route_id"]})
            while not bench.CANCEL_SIGNAL:
                if bench.RUN_DEADLINE and time.monotonic() >= bench.RUN_DEADLINE:
                    break
                for ident, child in list(children.items()):
                    if child.poll() is not None:
                        report = directory / (epoch + "." + ident + ".cleanup.json")
                        if child.returncode or not report.is_file() or read(report).get("result") != "pass":
                            child_cleanup_unknown.append(ident)
                        del children[ident]
                broker.poll()
                time.sleep(.05)
        finally:
            for child in children.values():
                child.send_signal(signal.SIGTERM)
            pending = list(child_cleanup_unknown)
            for ident, child in children.items():
                try:
                    child.wait(timeout=max(.01, bench.cleanup_deadline() - time.monotonic()))
                except subprocess.TimeoutExpired:
                    child.kill(); child.wait(timeout=2); pending.append(ident)
            finished.set()
            watcher.join(timeout=1)
            cleanup = bench.stop_active()
            for ident in children:
                path = directory / (epoch + "." + ident + ".cleanup.json")
                if not path.is_file() or read(path).get("result") != "pass":
                    pending.append(ident)
            if pending:
                cleanup.update(result="inconclusive", child_cleanup_unknown=pending)
            cleanup_epoch = epoch + "." + request_id if request_id else epoch
            write(directory / (cleanup_epoch + ".cleanup.json"), {**cleanup, "executions": broker.executions,
                "cancel_signal": bench.CANCEL_SIGNAL,
                "cancel_cleanup_deadline": bench.CANCEL_CLEANUP_DEADLINE})
    return 0 if cleanup["result"] == "pass" else 3


class PublicVerification:
    """One frozen route across sessions, one isolated worker per opportunity."""
    def __init__(self, observer, task, feedback, *, deadline=None, observer_validator=None, worker=None):
        artifact = getattr(observer, "artifact", None)
        if artifact is None and (worker is None or observer_validator is None):
            raise ValueError("public verification requires a bound observer or explicit worker and validator")
        self.observer_validator, self.worker = observer_validator, worker
        self.observer, self.task = observer, task
        self.directory = observer.out / "public-verification"
        self.directory.mkdir()
        (self.directory / "view").mkdir()
        for name in ("view/requests", "view/responses", "journal"):
            (self.directory / name).mkdir()
        route = {"schema": ROUTE, "route_id": os.urandom(32).hex(), "workspace": "/app",
                 "work_id": task.work_id, "id": feedback["id"], "command": feedback["command"],
                 "contract_sha256": hashed({"contract": observer.contract, "feedback": feedback}),
                 "timeout_s_max": feedback_loop.stage_limits(feedback)["public_s"]}
        if review_obligation.settings(feedback):
            route["managed_ids"] = ["overall", "review"]
        if final_verification.settings(feedback):
            route["managed_ids"].append(final_verification.IDENT)
        if not 3 <= route["timeout_s_max"] <= 3600:
            raise ValueError("public verification route needs a bounded public budget of at least 3s")
        write(self.directory / "view/config.json", route, exclusive=True)
        write(self.directory / "initial-route.json", route, exclusive=True)
        self.settings = {"directory": str(self.directory), "task": str(observer.task),
            "app": str(task.app), "home": str(task.home), "out": str(observer.out),
            "image": task.container.image, "contract": observer.contract,
            "runtime_sha256": observer.runtime_sha256, "judge_image": observer.judge_image,
            "feedback": feedback, "deadline": deadline}
        if artifact is not None:
            self.settings["observer"] = artifact
        self.process, self.log = None, None
        self.route = route

    def mounts(self):
        # The root is itself a read-only mountpoint: an agent cannot rename
        # it away to turn a missing route into local execution fallback.
        return [f"{self.directory / 'view'}:/cord-public:ro",
                f"{self.directory / 'view/requests'}:/cord-public/requests:rw"]

    def begin(self, label, *, opportunity=1):
        if self.process is not None:
            raise ValueError("public verification worker already active")
        self.epoch = label
        if review_obligation.settings(self.settings["feedback"]):
            ident, command = review_obligation.opportunity(self.settings["feedback"], opportunity)
            self.route = {**self.route, "route_id": os.urandom(32).hex(), "id": ident, "command": command}
            write(self.directory / "view/config.json", self.route)
        self.route_path = self.directory / (label + ".route.json")
        write(self.route_path, self.route, exclusive=True)
        settings = {**self.settings, "context": self.observer.context, "label": label}
        path = self.directory / (label + ".settings.json")
        write(path, settings, exclusive=True)
        self.log = (self.directory / (label + ".worker.log")).open("xb")
        worker_env = cord_task.clean_env()
        worker_env["PYTHONPATH"] = str(Path(__file__).resolve().parents[1])
        worker = self.worker or [sys.executable, "-B", "-m", "cord_environment.public_verification"]
        settings["worker_command"] = worker
        write(path, settings)
        self.process = subprocess.Popen([*worker, str(path), label],
            cwd=self.task.app, stdout=self.log, stderr=subprocess.STDOUT, start_new_session=True,
            env=worker_env)
        until = time.monotonic() + 30
        while not (self.directory / (label + ".ready.json")).exists():
            if self.process.poll() is not None or time.monotonic() >= until:
                self.end()
                raise ValueError("public verification worker did not become ready")
            time.sleep(.05)

    def end(self):
        if self.process is None:
            return
        process, self.process = self.process, None
        try:
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
            process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=2)
            raise ValueError("public verification worker cleanup unconfirmed")
        finally:
            self.log.close()
        report = read(self.directory / (self.epoch + ".cleanup.json"))
        if process.returncode != 0 or report["result"] != "pass":
            raise ValueError("public verification worker cleanup failed")
        self.executions = report["executions"]

    def collect(self):
        if len(self.executions) != 1:
            raise ValueError("model opportunity did not execute exactly one public verification")
        return self.collect_one(self.executions[0])

    def collect_all(self):
        return [self.collect_one(ident) for ident in self.executions]

    def collect_one(self, ident):
        result_path = self.directory / "journal" / (ident + ".result.json")
        saved = read(result_path)
        if "check" not in saved:
            raise ValueError("model public verification has no valid result: " + saved.get("error", "unknown"))
        item = saved["check"]
        # This receipt describes its sealed source. A later allowed edit does
        # not erase that observation; the Runner checks current qualification
        # separately before completion or its last independent final.
        validator = self.observer_validator or load_observer(self.observer.artifact).validate_check
        validator(self.observer.out, item, self.task.work_id,
                  self.observer.contract, self.route["id"], self.route["command"])
        item["public_request"] = {"request_id": ident, "route_id": self.route["route_id"],
            "request_sha256": saved["request_sha256"],
            "request": cord_task.sealed(self.observer.out, self.directory / "journal" / (ident + ".request.json")),
            "response": cord_task.sealed(self.observer.out, self.directory / "view/responses" / (ident + ".json")),
            "journal": cord_task.sealed(self.observer.out, result_path)}
        if review_obligation.settings(getattr(self, "settings", {}).get("feedback", {})):
            item["public_request"]["route"] = cord_task.sealed(self.observer.out, self.route_path)
        return item


def validate_delivery(directory, item, work_id, route):
    from .material import material
    ref = item["public_request"]
    request, response, saved = [json.loads(material(Path(directory), ref[k]["path"], ref[k]["sha256"]))
                                for k in ("request", "response", "journal")]
    validate_request(request, route, ref["request_id"] + ".json")
    if (request["request_id"] != ref["request_id"] or request["request_sha256"] != ref["request_sha256"]
            or request["route_id"] != ref["route_id"] or request["work_id"] != work_id
            or request["request_sha256"] != hashed({k: v for k, v in request.items() if k != "request_sha256"})
            or response != saved["response"] or response.get("receipt") != item["receipt"]
            or response["request_sha256"] != request["request_sha256"]
            or response["route_id"] != request["route_id"] or response["request_id"] != request["request_id"]
            or saved["check"] != {k: v for k, v in item.items() if k not in ("public_request", "index", "budget")}
            or item["receipt"].get("verification_request_id") != request["request_id"]
            or item["receipt"].get("basis") != request["basis"]):
        raise ValueError("public verification delivery differs from native request/receipt")


if __name__ == "__main__":
    raise SystemExit(serve(read(Path(sys.argv[1])), sys.argv[2], request_id=sys.argv[3] if len(sys.argv) > 3 else None))
