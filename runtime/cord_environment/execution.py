"""Owned execution, containers and host transport for the optional environment.

Task identity and completion remain native Cord responsibilities. Importing this
module does not install signal handlers, start services or launch a container.
"""
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
import uuid

from . import cord_task, feedback_loop, round_identity, start_state
from .cord_task import material_digest

ACTIVE = {"pgid": None, "container": None, "services": [], "networks": []}

CANCEL_SIGNAL = None

CANCEL_CLEANUP_DEADLINE = None

RUN_DEADLINE = None

RUN_CLEANUP_S = 10

def run_timeout(timeout=None, reserve=RUN_CLEANUP_S):
    """Clip an existing action budget to the run's one absolute deadline."""
    if RUN_DEADLINE is None:
        return timeout
    left = max(0, RUN_DEADLINE - time.monotonic() - reserve)
    return left if timeout is None else min(timeout, left)

def preparation_timeout(timeout=None):
    left = run_timeout(timeout)
    if left is not None and left <= 0:
        raise TimeoutError("total run deadline exhausted before preparation")
    return left

def cleanup_deadline():
    deadline = CANCEL_CLEANUP_DEADLINE or time.monotonic() + RUN_CLEANUP_S
    return min(deadline, RUN_DEADLINE) if RUN_DEADLINE is not None else deadline

def remove_container(name, timeout=1):
    # Cancellation must not wait forever for an unresponsive Docker daemon.
    deadline = time.monotonic() + timeout
    try:
        result = subprocess.run(["docker", "rm", "-f", name], capture_output=True, timeout=timeout)
        if result.returncode == 0:
            return True
        # `docker run --rm` may already have removed it. Confirm absence with
        # a successful daemon query; an inspect error alone could be a daemon
        # or permission failure. Both calls share the original cleanup budget.
        remaining = deadline - time.monotonic()
        if remaining > 0:
            present = subprocess.run(["docker", "ps", "-aq", "--filter", f"name=^/{re.escape(name)}$"],
                                     capture_output=True, timeout=remaining)
            if present.returncode == 0 and not present.stdout.strip():
                return True
        print(f"container cleanup not confirmed for {name}: {result.stderr.decode(errors='replace')}", file=sys.stderr)
    except (OSError, subprocess.TimeoutExpired) as exc:
        print(f"container cleanup not confirmed for {name}: {exc}", file=sys.stderr)
    return False

def stop_active(*_):
    started = time.monotonic()
    if ACTIVE["pgid"]:
        try:
            os.killpg(ACTIVE["pgid"], signal.SIGKILL)
            os.killpg(ACTIVE["pgid"], 0)
        except ProcessLookupError:
            ACTIVE["pgid"] = None
        except PermissionError as exc:
            print(f"process cleanup not confirmed for {ACTIVE['pgid']}: {exc}", file=sys.stderr)
    deadline = cleanup_deadline()
    names = list(dict.fromkeys(filter(None, [ACTIVE["container"], *ACTIVE["services"]])))
    for name in names:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            print(f"container cleanup budget exhausted for {name}", file=sys.stderr)
            continue
        if remove_container(name, remaining):
            if name == ACTIVE["container"]:
                ACTIVE["container"] = None
            if name in ACTIVE["services"]:
                ACTIVE["services"].remove(name)
    for name in list(ACTIVE["networks"]):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            print(f"network cleanup budget exhausted for {name}", file=sys.stderr)
            continue
        try:
            removed = subprocess.run(["docker", "network", "rm", name], capture_output=True, timeout=remaining)
            if removed.returncode == 0:
                ACTIVE["networks"].remove(name)
            else:
                print(f"network cleanup not confirmed for {name}: {removed.stderr.decode(errors='replace')}", file=sys.stderr)
        except (OSError, subprocess.TimeoutExpired) as exc:
            print(f"network cleanup not confirmed for {name}: {exc}", file=sys.stderr)
    pending = {key: value for key, value in ACTIVE.items() if value}
    return {"result": "inconclusive" if pending else "pass", "unconfirmed": pending,
            "elapsed_s": round(time.monotonic() - started, 3),
            "scope": "registered process group/container/network handles; detached host processes excluded"}

def on_signal(signum, _frame):
    global CANCEL_SIGNAL, CANCEL_CLEANUP_DEADLINE
    CANCEL_SIGNAL = CANCEL_SIGNAL or signum
    CANCEL_CLEANUP_DEADLINE = CANCEL_CLEANUP_DEADLINE or time.monotonic() + 10

@contextmanager
def cancellation_scope():
    """Only an active call owns these handlers; importing never changes them.

    The runner is sequential and uses the main thread. Worker-thread callers
    retain their caller's signal policy; their ordinary exceptions still clean
    up, but cancellation by a process signal is not covered by this scope.
    """
    state = {"signal": CANCEL_SIGNAL, "cleaning": False, "launching": False}
    previous = {}

    def cancel(signum, _frame):
        on_signal(signum, _frame)
        state["signal"] = CANCEL_SIGNAL

    try:
        if threading.current_thread() is threading.main_thread():
            for signum in (signal.SIGTERM, signal.SIGINT):
                previous[signum] = signal.getsignal(signum)
                signal.signal(signum, cancel)
        yield state
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)

def finish_group(proc, graceful, deadline):
    # A Docker build client needs an opportunity to cancel daemon-side work.
    # The live backend must still be tested; client exit alone is not proof.
    if graceful and proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
            # Native verify owns a separate group and needs its 5s TERM
            # grace, then receipt publication, before its server is killed.
            proc.wait(timeout=min(7, max(0, deadline - time.monotonic())))
        except (ProcessLookupError, subprocess.TimeoutExpired):
            pass
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    except PermissionError as exc:
        # macOS may deny a signal after the leader has already disappeared.
        # Preserve the cancellation cause; do not label cleanup as confirmed.
        if proc.poll() is None:
            raise
        print(f"process-group cleanup not confirmed for {proc.pid}: {exc}", file=sys.stderr)
    try:
        proc.wait(timeout=max(0, deadline - time.monotonic()))
    except subprocess.TimeoutExpired:
        print(f"process cleanup not confirmed for {proc.pid}: deadline exhausted", file=sys.stderr)

def run_group(argv, cwd, env=None, timeout=None, stdin=None):
    """Run in a new process group; kill the whole group when the leader exits
    or times out. Wait for the leader, not for its pipes: a background child
    that inherited stdout must not turn a finished round into a timeout."""
    started = time.monotonic()
    timeout = run_timeout(timeout)
    chunks = {"stdout": [], "stderr": []}

    def drain(name, stream):
        for block in iter(lambda: stream.read(65536), b""):
            chunks[name].append(block)

    with cancellation_scope() as cancel:
        proc, readers, timed_out = None, [], False
        try:
            # Defer a signal until Popen has returned its owned PID. Otherwise
            # an interrupt between spawn and assignment could lose the handle.
            cancel["launching"] = True
            if cancel["signal"] is None and (timeout is None or timeout > 0):
                proc = subprocess.Popen(argv, cwd=cwd, env=env,
                                        stdin=subprocess.PIPE if stdin is not None else subprocess.DEVNULL,
                                        stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
                ACTIVE["pgid"] = proc.pid
            cancel["launching"] = False
            if proc is not None:
                readers = [threading.Thread(target=drain, args=(n, getattr(proc, n)), daemon=True) for n in chunks]
                for reader in readers:
                    reader.start()
                if stdin is not None:
                    try:
                        proc.stdin.write(stdin.encode())
                        proc.stdin.close()
                    except BrokenPipeError:
                        pass
                while proc.poll() is None and cancel["signal"] is None:
                    if timeout is not None and time.monotonic() - started >= timeout:
                        timed_out = True
                        break
                    try:
                        proc.wait(timeout=.025)
                    except subprocess.TimeoutExpired:
                        pass
            elif cancel["signal"] is None:
                timed_out = True
        finally:
            cancel["cleaning"] = True
            group_cleanup_deadline = cleanup_deadline()
            if proc is not None:
                finish_group(proc, timed_out or cancel["signal"] is not None or sys.exc_info()[0] is not None,
                             group_cleanup_deadline)
                if proc.returncode is not None:
                    ACTIVE["pgid"] = None
                for reader in readers:
                    reader.join(timeout=min(1, max(0, group_cleanup_deadline - time.monotonic())))
                # Closing a pipe while a blocked reader owns its lock can hang.
                # Detached descendants are outside this group contract; report
                # unfinished readers rather than block beyond the deadline.
                if not any(reader.is_alive() for reader in readers):
                    proc.stdout.close()
                    proc.stderr.close()
    wall = time.monotonic() - started
    text = {n: b"".join(c).decode("utf-8", "replace") for n, c in chunks.items()}
    return {"rc": (128 + cancel["signal"]) if cancel["signal"] else (proc.returncode if proc else 124),
            "stdout": text["stdout"], "stderr": text["stderr"], "timed_out": timed_out,
            "cancelled": cancel["signal"] is not None, "signal": cancel["signal"],
            "wall_s": round(wall, 3), "timeout_s": timeout, "launched": proc is not None,
            "cleanup": {"scope": "owned process group; detached groups excluded",
            "deadline_monotonic": group_cleanup_deadline,
            "leader_reaped": proc is not None and proc.returncode is not None,
            "output_drained": not any(reader.is_alive() for reader in readers)}}

def in_container(run_args, cwd, timeout, env=None, stdin=None):
    """docker run --rm; the container is removed however the round ends
    (killing the docker client does not stop the container)."""
    name = f"cordbench-{os.getpid()}-{int(time.time() * 1000)}"
    ACTIVE["container"] = name
    result = None
    try:
        interactive = ["-i"] if stdin is not None else []
        result = run_group(["docker", "run", "--rm", "--name", name, *interactive, *run_args],
                           cwd=cwd, env=env, timeout=timeout, stdin=stdin)
        return result
    finally:
        if ACTIVE["container"] == name:
            # Client-group and container cleanup share one deadline. A fixed
            # one-second rm can lose the raw result even when Docker is healthy.
            deadline = CANCEL_CLEANUP_DEADLINE or (result or {}).get("cleanup", {}).get(
                "deadline_monotonic", time.monotonic() + 10)
            remaining = deadline - time.monotonic()
            if remaining > 0 and remove_container(name, timeout=remaining):
                ACTIVE["container"] = None
                if result is not None:
                    result["container_cleanup"] = "pass"
            else:
                if result is None:
                    raise RuntimeError(f"container cleanup not confirmed for {name}")
                # Preserve spent stdout/usage even when cleanup is unconfirmed.
                # Keep the handle for final cleanup; never return a green rc.
                result["container_cleanup"] = "inconclusive"
                result["rc"] = result["rc"] or 125
                result["stderr"] += f"\ncontainer cleanup not confirmed for {name}"

NODE_VERSION = "22.23.3"

MODEL_ENV = ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_MODEL",
             "ANTHROPIC_DEFAULT_HAIKU_MODEL", "ANTHROPIC_DEFAULT_OPUS_MODEL", "ANTHROPIC_DEFAULT_SONNET_MODEL",
             "ANTHROPIC_SMALL_FAST_MODEL", "CLAUDE_CODE_SUBAGENT_MODEL", "API_TIMEOUT_MS")

AGENT_DOCKERFILE = """FROM {base}
RUN set -e; command -v apt-get >/dev/null || {{ echo "agent image needs an apt-based task image" >&2; exit 1; }}; \
    apt-get update; DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl git python3 xz-utils; rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://nodejs.org/dist/v{node}/node-v{node}-linux-x64.tar.xz | tar -xJ -C /usr/local --strip-components=1 \
    && node --version
# Do not copy host-installer downloads into every seeded home. Keep any
# offline dependency cache supplied by the task image intact.
RUN set -eu; install_cache="$(mktemp -d)"; trap 'rm -rf "$install_cache"' EXIT; \
    npm install --cache "$install_cache" -g @anthropic-ai/claude-code@{claude}; \
    claude --version
RUN git config --system safe.directory '*'
"""

def model_env(shell, shell_init):
    if not shell_init:
        return {}
    probe = subprocess.run(["env", "-i", f"HOME={Path.home()}", "PATH=/usr/bin:/bin", shell, "-c",
                            f'. "{shell_init}" >/dev/null 2>&1; env -0'], capture_output=True,
                           timeout=preparation_timeout())
    pairs = (item.split(b"=", 1) for item in probe.stdout.split(b"\0") if b"=" in item)
    return {k.decode(): v.decode() for k, v in pairs if k.decode() in MODEL_ENV}

AGENT_NETWORK = "cordbench-internal"

SENTINEL = "cordbench-sentinel-not-a-key"

SECRETS = ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN")

class AgentContainer:
    """The agent works inside the task's own image and sees only /app (the
    workspace) and /root (its home): no dataset, tests, logs, other runs or
    shared /tmp. Builds, like tests, are native to the task's platform.

    Network: the agent is on an internal network with no route out; its only
    external peer is a proxy (model_proxy.py) that forwards to the model endpoint and
    swaps the sentinel credentials the agent holds for the real ones. The real
    key never enters the agent's container. Declared business services may share
    the internal network; no other host is reachable."""

    def __init__(self, base_image, claude_version, env, log_dir=None, *, allow_build=True):
        import hashlib
        dockerfile = AGENT_DOCKERFILE.format(base=base_image, node=NODE_VERSION, claude=claude_version)
        self.image = "cordbench/agent:" + hashlib.sha256(dockerfile.encode()).hexdigest()[:16]
        self.env = env
        if subprocess.run(["docker", "image", "inspect", self.image], capture_output=True,
                          timeout=preparation_timeout()).returncode != 0:
            if not allow_build:
                raise ValueError("cached agent image unavailable; implicit build is disabled")
            import tempfile
            with tempfile.TemporaryDirectory() as context:
                Path(context, "Dockerfile").write_text(dockerfile)
                built = run_group(["docker", "build", "-q", "-t", self.image, context], cwd=context, timeout=3600)
            if built["rc"] != 0:
                sys.exit(f"agent image build failed:\n{built['stderr'][-3000:]}")
        # One run owns one network: an old/shared name is not isolation proof.
        self.network = AGENT_NETWORK + "-" + uuid.uuid4().hex
        ACTIVE["networks"].append(self.network)
        subprocess.run(["docker", "network", "create", "--internal", self.network],
                       check=True, capture_output=True, timeout=preparation_timeout(10))
        self.proxy = None
        self.service_peers = set()
        self.public_mounts = []
        self.log_dir = log_dir
        if env.get("ANTHROPIC_BASE_URL"):
            self.proxy = self._start_proxy()

    def _start_proxy(self):
        import atexit
        name = "cordbench-proxy-" + uuid.uuid4().hex
        code = Path(__file__).with_name("model_proxy.py").read_text()
        secrets = [k for k in SECRETS if k in self.env]
        argv = ["docker", "run", "-d", "--rm", "--name", name, "-e", "BENCH_UPSTREAM"]
        if self.log_dir:
            Path(self.log_dir).mkdir(parents=True, exist_ok=True)
            argv += ["-v", f"{self.log_dir}:/proxy-log", "-e", "BENCH_PROXY_LOG=/proxy-log/requests.jsonl"]
        for k in secrets:
            argv += ["-e", k]
        env = dict(os.environ, BENCH_UPSTREAM=self.env["ANTHROPIC_BASE_URL"], **{k: self.env[k] for k in secrets})
        ACTIVE["services"].append(name)
        started = subprocess.run(argv + [self.image, "python3", "-c", code], env=env, capture_output=True,
                                 text=True, timeout=preparation_timeout())
        if started.returncode != 0:
            sys.exit(f"model proxy failed to start: {started.stderr.strip()}")
        atexit.register(stop_active)
        subprocess.run(["docker", "network", "connect", self.network, name], check=True, capture_output=True,
                       timeout=preparation_timeout())
        return name

    def network_state(self, timeout=10):
        observed = self.inspect(["network", "inspect", self.network], timeout)
        network = json.loads(observed)[0]
        peers = sorted(v.get("Name") for v in network.get("Containers", {}).values())
        expected = sorted([*self.service_peers, *([self.proxy] if self.proxy else [])])
        if network.get("Internal") is not True or peers != expected:
            raise ValueError("agent network is not internal or contains an unowned peer")
        return {"id": network["Id"], "internal": True, "peers": peers}

    def inspect(self, args, timeout):
        # Preparation obeys the same signal ownership as execution. A blocking
        # subprocess.run here could consume the entire cancellation allowance.
        result = run_group(["docker", *args], cwd=Path.cwd(), timeout=timeout)
        if result.get("cancelled"):
            raise InterruptedError("container inspection cancelled")
        if result["timed_out"]:
            raise TimeoutError("container inspection timed out")
        if result["rc"]:
            raise ValueError("container inspection failed: " + result["stderr"])
        return result["stdout"]

    def protect_public(self, config, app, directory):
        feedback_loop.check_materials(config, app, material_digest)
        directory.mkdir()
        for name in config["materials"]:
            source, target = app / name, directory / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if source.is_dir():
                shutil.copytree(source, target)
            else:
                shutil.copy2(source, target)
            self.public_mounts.append(f"{target}:/app/{name}:ro")
        feedback_loop.check_materials(config, directory, material_digest)

    def seed_home(self, home):
        """The agent's home is mounted at /root; seed it with the image's own
        /root first, so tool caches the task image put there (a Go module
        cache, for one: the agent has no network) are not hidden by the mount."""
        name = f"cordbench-home-{os.getpid()}-{int(time.time() * 1000)}"
        ACTIVE["services"].append(name)
        try:
            subprocess.run(["docker", "create", "--name", name, self.image, "true"], check=True,
                           capture_output=True, timeout=preparation_timeout())
            # A tar stream, not `docker cp` to a directory: module caches are
            # read-only trees, and tar sets directory modes after filling them.
            copied = run_group(["/bin/bash", "-o", "pipefail", "-c",
                'docker cp "$1:/root" - | tar -x -f - -C "$2" --strip-components=1',
                "seed-home", name, str(home)], cwd=home, timeout=preparation_timeout())
        finally:
            left = cleanup_deadline() - time.monotonic()
            if left > 0 and remove_container(name, left):
                ACTIVE["services"].remove(name)
        if copied["rc"] != 0 or copied["timed_out"]:
            sys.exit(f"cannot seed the agent home from {self.image}: {copied['stderr'].strip()}")

    def describe(self):
        return {"home": "/root, seeded from the image's /root",
                "path": "image PATH excluding writable or relative locations",
                "network": f"{self.network} (internal; only declared proxy and business services)",
                "network_observation": self.network_state(),
                "credentials": "sentinel in agent; real key only in the proxy" if self.proxy else "none"}

    def image_path(self, timeout=10):
        """The image's own PATH (the task's toolchain: Go under /usr/local/go/bin,
        for one). Replacing it hides the toolchain from the agent and from
        Cord's verify, which inherits the agent's environment."""
        if hasattr(self, "_image_path"):
            return self._image_path
        env = self.inspect(["image", "inspect", "-f", "{{json .Config.Env}}", self.image], timeout)
        for item in json.loads(env or "[]") or []:
            if item.startswith("PATH="):
                paths = [p for p in map(os.path.normpath, item[5:].split(":")) if p.startswith("/")
                         and not any(Path(p).is_relative_to(root) for root in ("/root", "/app", "/tmp"))]
                self._image_path = ":".join(paths)
                return self._image_path
        self._image_path = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
        return self._image_path

    def run(self, app, home, argv, timeout, mounts=(), work_id=None, stdin=None):
        started = time.monotonic()
        deadline = started + timeout
        def remaining():
            if CANCEL_SIGNAL:
                raise InterruptedError("cancelled before container launch")
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError("container preparation exhausted the action budget")
            return left
        try:
            self.network_state(timeout=min(10, remaining()))
            path = self.image_path(timeout=min(10, remaining()))
            remaining()
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            timed_out = isinstance(exc, (TimeoutError, subprocess.TimeoutExpired))
            return {"rc": 128 + CANCEL_SIGNAL if CANCEL_SIGNAL else (124 if timed_out else 125),
                    "stdout": "", "stderr": str(exc), "timed_out": timed_out,
                    "cancelled": bool(CANCEL_SIGNAL), "signal": CANCEL_SIGNAL,
                    "wall_s": round(time.monotonic() - started, 3), "launched": False}
        args = ["-w", "/app", "-v", f"{app}:/app", "-v", f"{home}:/root", "-e", "HOME=/root",
                "--network", self.network, "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
                "--pids-limit", "256", "--read-only", "--tmpfs", "/tmp:rw,nosuid,nodev,size=256m",
                "-e", "PATH=" + path,
                "-e", "IS_SANDBOX=1", "-e", "DISABLE_AUTOUPDATER=1", "-e", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"]
        for mount in [*mounts, *self.public_mounts]:
            args += ["-v", mount]
        # Installation happens before this path exists. Afterwards the model
        # can use the runtime but cannot replace its executables to forge MCP.
        runtime = home / ".cord-plg/bin"
        if runtime.is_dir():
            args += ["-v", f"{runtime}:/root/.cord-plg/bin:ro"]
            # A real install puts `cord-plg` on the user's PATH, and Cord's own
            # first screen tells the agent to run it. Expose the read-only
            # runtime directory (after the image PATH, so nothing shadows the
            # toolchain); the writable ~/.local/bin shim stays off PATH.
            args[args.index("PATH=" + path)] = "PATH=" + path + ":/root/.cord-plg/bin"
        for k, v in getattr(self, "extra_env", {}).items():
            args += ["-e", f"{k}={v}"]
        if work_id:
            args += ["-e", f"{cord_task.BINDING_ENV}={work_id}"]
        visible = {k: v for k, v in self.env.items() if k not in SECRETS and k != "ANTHROPIC_BASE_URL"}
        for name in visible:
            args += ["-e", name]
        if self.proxy:
            args += ["-e", f"ANTHROPIC_BASE_URL=http://{self.proxy}:8080"]
            for k in SECRETS:
                if k in self.env:
                    args += ["-e", f"{k}={SENTINEL}"]
        try:
            left = remaining()
        except (InterruptedError, TimeoutError) as exc:
            return {"rc": 128 + CANCEL_SIGNAL if CANCEL_SIGNAL else 124,
                    "stdout": "", "stderr": str(exc), "timed_out": not bool(CANCEL_SIGNAL),
                    "cancelled": bool(CANCEL_SIGNAL), "signal": CANCEL_SIGNAL,
                    "wall_s": round(time.monotonic() - started, 3), "launched": False}
        result = in_container(args + [self.image, *argv], cwd=app, timeout=left,
                              env=dict(cord_task.clean_env(), **visible), stdin=stdin)
        return {**result, "wall_s": round(time.monotonic() - started, 3)}

def prepare_run_directory(directory, *, create=True):
    """Accept only an empty, owned run root; retained runs are never reset.

    The wrapper checks without creating before entering its cleanup handler,
    so even a refused invocation cannot overwrite an earlier cleanup receipt.
    """
    path = Path(directory).absolute()
    if path.is_symlink() or (path.exists() and (not path.is_dir() or any(path.iterdir()))):
        raise ValueError(f"output directory is not empty or is an alias: {path}")
    if path.exists() and path.stat().st_uid != os.geteuid():
        raise ValueError(f"output directory is not owned by the current user: {path}")
    if create:
        path.mkdir(parents=True, exist_ok=True)
    return path.resolve()

def fresh_workspace(task, out, image=None, files=(), manifest=None):
    """The starting workspace. With a task image it is the image's /app: some
    tasks put their starting files there from the Dockerfile (COPY go.mod ...)
    rather than in environment/app, and mounting a workspace over /app would
    hide them."""
    app = out / "app"
    if app.exists():
        shutil.rmtree(app)
    if manifest:
        start_state.restore(Path(manifest), app)
    elif image:
        app.mkdir()
        name = f"cordbench-seed-{os.getpid()}-{int(time.time() * 1000)}"
        ACTIVE["services"].append(name)
        try:
            subprocess.run(["docker", "create", "--name", name, image, "true"], check=True,
                           capture_output=True, timeout=preparation_timeout())
            copied = subprocess.run(["docker", "cp", f"{name}:/app/.", str(app)], capture_output=True,
                                    text=True, timeout=preparation_timeout())
        finally:
            left = cleanup_deadline() - time.monotonic()
            if left > 0 and remove_container(name, left):
                ACTIVE["services"].remove(name)
        if copied.returncode != 0 and "Could not find the file" not in copied.stderr:
            sys.exit(f"cannot copy /app out of {image}: {copied.stderr.strip()}")
    elif task.app.is_dir():
        shutil.copytree(task.app, app, symlinks=True)
    else:
        app.mkdir()
    # Project files the batch adds to the starting workspace (committed with
    # it, so the agent and Cord see them as the project's own), e.g. a
    # declared .cord/verify.json. Same bytes in every arm of a batch.
    for dest, src in (() if manifest else files):
        target = app / dest
        if target.resolve().is_relative_to(app.resolve()) is False or ".git" in Path(dest).parts:
            sys.exit("workspace file must stay in app outside .git")
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, target)
    git = ["git", "-C", str(app), "-c", "user.email=bench@local", "-c", "user.name=bench"]
    if os.path.lexists(app / ".git"):
        sys.exit("task seed must not supply Git metadata")
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    subprocess.run(["git", "init", "-q", "--template=", "-b", "main", str(app)], env=env, check=True,
                   timeout=preparation_timeout())
    subprocess.run(git + ["add", "-A"], env=env, check=True, timeout=preparation_timeout())
    subprocess.run(git + ["commit", "-q", "--allow-empty", "-m", "task start"], env=env, check=True,
                   timeout=preparation_timeout())
    return app

class Transcripts:
    """New assistant messages since the last read, deduplicated by id."""

    def __init__(self, home):
        self.root = Path(home) / ".claude" / "projects"
        self.offsets = {}
        self.seen = set()
        self.tool_inputs = []
        self.last = {}

    def take_tool_inputs(self):
        taken, self.tool_inputs = self.tool_inputs, []
        return taken

    def read_new(self, cursor=None):
        usage = {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0,
                 "cache_creation_input_tokens": 0}
        turns = tool_calls = compactions = 0
        models = set()
        touched = []
        for path in sorted(self.root.glob("*/*.jsonl")) if self.root.is_dir() else []:
            old = (cursor or {}).get("files", {}).get(str(path.relative_to(self.root.parent.parent)))
            start = old["offset"] if old else (0 if cursor is not None else self.offsets.get(path, 0))
            data, _ = round_identity._read(path, self.root.parent.parent)
            data = data[start:]
            if old and old["partial"]:
                skip = data.find(b"\n") + 1
                data = data[skip:] if skip else b""
                start += skip
            # Only whole lines; a partial last line is read next time.
            end = data.rfind(b"\n") + 1
            self.offsets[path] = start + end
            if end:
                touched.append(path)
            for raw in data[:end].splitlines():
                try:
                    row = json.loads(raw)
                except ValueError:
                    continue
                if not isinstance(row, dict):
                    raise ValueError("transcript record is not an object")
                if row.get("type") == "system" and row.get("subtype") == "compact_boundary":
                    compactions += 1
                if row.get("type") != "assistant":
                    continue
                message = row.get("message") or {}
                if not isinstance(message, dict) or not isinstance(message.get("usage") or {}, dict):
                    raise ValueError("transcript message/usage is not an object")
                message_usage = message.get("usage") or {}
                self.last[path] = (message.get("stop_reason"), message_usage.get("output_tokens"))
                content = message.get("content") if isinstance(message.get("content"), list) else []
                uses = [block for block in content if isinstance(block, dict) and block.get("type") == "tool_use"]
                tool_calls += len(uses)
                self.tool_inputs += [json.dumps(block.get("input"), ensure_ascii=False) for block in uses]
                key = message.get("id") or row.get("uuid")
                if key in self.seen:
                    continue
                self.seen.add(key)
                turns += 1
                if message.get("model"):
                    models.add(message["model"])
                for field in usage:
                    value = message_usage.get(field)
                    # Missing usage is unknown, not a measured zero. Both
                    # execution entries retain raw output before this reader.
                    if type(value) is not int or value < 0:
                        raise ValueError("transcript usage is not a nonnegative integer: " + field)
                    usage[field] += value
        # A session whose last reply has no stop reason and no output was cut
        # off mid-stream (the host took the truncated reply as the end).
        truncated = any(self.last.get(p, ("x", 1))[0] is None and not self.last.get(p, ("x", 1))[1]
                        for p in touched)
        return {"turns": turns, "tool_calls": tool_calls, "compactions": compactions,
                "models": sorted(models), "truncated_ending": truncated, **usage}

# Published-phase verification failures that the 10-25 diagnosis traced to the
# shared-folder file system (virtiofs reads just after a directory rename): the
# installer correctly refused; the files were intact afterwards. Only these are
# retried, once, into a restored home; every other failure stops as before.
TRANSIENT_INSTALL = ("published standalone core verification failed before command/Skill publication",)
TRANSIENT_CAUSES = ("published prefix owner is missing or mismatched",
                    "published native artifact does not match the verified pack")


def transient_install_failure(log):
    return all(m in log for m in TRANSIENT_INSTALL) and any(c in log for c in TRANSIENT_CAUSES)


def install_cord(pack, home, container=None):
    if container:
        run_dir = home.parent
        before = run_dir / "home.pre-install"
        if before.exists():
            sys.exit("pre-install home snapshot already exists: " + str(before))
        shutil.copytree(home, before, symlinks=True)
        attempts = []
        for attempt in (1, 2):
            started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
            result = _install_in_container(pack, home, container)
            log = result["stdout"] + result["stderr"]
            attempts.append({"attempt": attempt, "started": started, "rc": result["rc"],
                             "ended": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())})
            (run_dir / "cord-install.log").write_text(log)
            if result["rc"] == 0:
                shutil.rmtree(before)
                if attempt == 2:
                    # A text match, not a proof of cause: say only that the retry condition held.
                    (run_dir / "cord-install.retry.json").write_text(json.dumps(
                        {"install_retry": 1,
                         "condition": "published-phase verification failure (owner missing or native mismatch); "
                                      "suspected shared-folder transient (see the 10-25 diagnosis), not verified for this run",
                         "docker_host": os.environ.get("DOCKER_HOST", ""), "attempts": attempts,
                         "failed_attempt": {"log": "cord-install.attempt-1.log", "home": "home.failed-install-1"}}, indent=1))
                return
            if attempt == 2 or not transient_install_failure(log):
                sys.exit("cord install failed; see cord-install.log")
            # Keep the failed attempt whole, restore the home, try once more.
            (run_dir / "cord-install.attempt-1.log").write_text(log)
            home.rename(run_dir / "home.failed-install-1")
            shutil.copytree(before, home, symlinks=True)
        return  # not reached
    env = dict(cord_task.clean_env(), HOME=str(home), PATH=f"{home}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
    result = run_group([str(Path(pack) / "install"), "--prefix", str(home / ".cord-plg")], cwd=pack, env=env, timeout=600)
    (home.parent / "cord-install.log").write_text(result["stdout"] + result["stderr"])
    if result["rc"] != 0:
        sys.exit("cord install failed; see cord-install.log")


def _install_in_container(pack, home, container):
    native = Path(pack) / "bin" / "cord-plg-native"
    if native.read_bytes()[:4] != b"\x7fELF":
        sys.exit("--agent-env docker needs a Linux pack (CI artifact cord-plg-pack-linux-x86_64)")
    # The installer requires a writable user shim directory in PATH.
    # This is the trusted, image-seeded pre-agent bootstrap only; execution keeps the
    # image-only PATH and uses absolute native/host entry points.
    return container.run(home.parent / "app", home,
                         ["/usr/bin/env", "PATH=/root/.local/bin:" + container.image_path(),
                          "/opt/cord-pack/install", "--json", "--prefix", "/root/.cord-plg"],
                         timeout=600, mounts=[f"{Path(pack).resolve()}:/opt/cord-pack:ro"])


def host_command(args, app, home, command, timeout, sandbox, work_id=None, stdin=None):
    init = f'. "{args.shell_init}" >/dev/null 2>&1; ' if args.shell_init else ""
    shell = init + 'unset CORD_PLG_WORK_ID CORD_PLG_PREFIX; export HOME="$0"; export PATH="$HOME/.local/bin:$PATH"; cd "$1"; shift; exec "$@"'
    bindings = []
    if work_id:
        bindings += [f"{cord_task.BINDING_ENV}={work_id}", f"CORD_PLG_PREFIX={home}/.cord-plg"]
    if getattr(args, "feedback_config", None):
        bindings += ["CORD_PLG_VERIFY_TIERS=0"]
    if bindings:
        command = ["env", *bindings, *command]
    argv = [args.shell, "-c", shell, str(home), str(app)] + command
    if sandbox:
        argv = ["sandbox-exec", "-f", str(sandbox)] + argv
    return {**run_group(argv, cwd=app, env=cord_task.clean_env(), timeout=timeout, stdin=stdin), "argv": argv}

# Host tools that reach outside the measured environment. WebSearch runs on the
# model provider's side, so an agent container with no network still gets web
# results through it; on 2026-10-22 those results carried mirrors of the task
# corpus, hidden test ids included. Denied on every benchmark host launch.
HOST_DENIED_TOOLS = "WebSearch,WebFetch,Task,Agent"


def agent_round(args, task, index, app, home, session, sandbox, container=None, work_id=None,
                prompt=None, timeout=None, force_resume=False):
    prompt = task.text(index, "instruction.md") if prompt is None else prompt
    timeout = args.round_timeout if timeout is None else timeout
    budget = (["--max-budget-usd", str(args.agent_budget_usd)] if getattr(args, "agent_budget_usd", None) else [])
    if container:
        command = ["/usr/local/bin/claude", "-p", prompt, "--output-format", "json", "--dangerously-skip-permissions",
                   "--max-turns", str(args.max_turns), "--disallowedTools", HOST_DENIED_TOOLS, *budget]
        if session and (args.protocol == "continuous" or force_resume):
            command += ["--resume", session]
        return container.run(app, home, command, timeout=timeout, work_id=work_id)
    command = [args.agent_cmd, "-p", prompt, "--output-format", "json", "--dangerously-skip-permissions",
               "--max-turns", str(args.max_turns), "--disallowedTools", HOST_DENIED_TOOLS, *budget]
    if session and (args.protocol == "continuous" or force_resume):
        command += ["--resume", session]
    return host_command(args, app, home, command, timeout, sandbox, work_id)

def image_id(image):
    if not image:
        return None
    return subprocess.run(["docker", "image", "inspect", "-f", "{{.Id}}", image],
                          check=True, capture_output=True, text=True, timeout=preparation_timeout()).stdout.strip()
