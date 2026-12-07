#!/usr/bin/env python3
"""Black-box MCP stdio benchmark for the installed memory_start path.

The public observation is one complete ``tools/call`` request and response.
Child CLI and Git invocation counts are traced separately; they are not used
as substitutes for request latency.  This is protocol replay, not an LLM
session, so model turns and tokens are always ``not_run``.
"""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import selectors
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


SCHEMA = "cord-plg-mcp-start-benchmark/v1"
PROTOCOL = "2025-06-18"


def sha256(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def json_bytes(value):
    return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))


def percentile(values, fraction):
    ordered = sorted(values)
    return ordered[max(0, math.ceil(len(ordered) * fraction) - 1)]


def summarize(samples):
    latencies = [row["latency_ms"] for row in samples]
    startups = [row["mcp_host_startup_initialize_ms"] for row in samples]
    combined = [row["new_session_to_memory_start_ms_descriptive"] for row in samples]
    def distribution(values):
        return {
            "first": values[0],
            "min": min(values),
            "median": round(statistics.median(values), 3),
            "p95_nearest_rank": percentile(values, 0.95),
            "max": max(values),
        }
    return {
        "samples": samples,
        "latency_ms": distribution(latencies),
        "mcp_host_startup_initialize_ms": distribution(startups),
        "new_session_to_memory_start_ms_descriptive": distribution(combined),
    }


def write_executable(path, text):
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)


def read_lines(path):
    if not path.exists():
        return []
    return [line for line in path.read_text(encoding="utf-8", errors="replace").splitlines() if line]


def call_counts(lines):
    """Recognize only the exact forwarding argv; retain all other invocations."""
    transport = []
    business = []
    for line in lines:
        argv = line.removesuffix("\t").split("\t")
        is_transport = (len(argv) == 7 and argv[0] == "--prefix" and bool(argv[1])
                        and argv[2:4] == ["--mode", "json"] and argv[4] == "--cli"
                        and bool(argv[5]) and argv[6] == "mcp-call")
        (transport if is_transport else business).append(line)
    return {"raw_cli_count": len(lines), "transport_count": len(transport),
            "cli_count": len(business)}


def checkpoint_store_digests(prefix):
    root = prefix / "workspace-checkpoints"
    if not root.is_dir():
        return {}
    return {
        str(path.relative_to(root)): sha256(path)
        for path in sorted(root.rglob("*"))
        if path.is_file() and path.name != ".selection-scope-v1.lock"
    }


def read_jsonl(path):
    rows = []
    if not path.is_file():
        return rows
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            rows.append(json.loads(line))
        except json.JSONDecodeError:
            pass
    return rows


def appended_jsonl(path, before):
    after = path.read_bytes() if path.is_file() else b""
    if not after.startswith(before):
        return None
    rows = []
    for line in after[len(before):].decode("utf-8", "replace").splitlines():
        try:
            rows.append(json.loads(line))
        except json.JSONDecodeError:
            rows.append({"_invalid_json": line})
    return rows


def clean_path():
    parts = []
    for part in os.environ.get("PATH", "/usr/bin:/bin").split(os.pathsep):
        if not part or "trace-bin" in part or "poison-bin" in part:
            continue
        if part not in parts:
            parts.append(part)
    for part in ("/usr/bin", "/bin", "/usr/sbin", "/sbin", "/opt/homebrew/bin"):
        if Path(part).is_dir() and part not in parts:
            parts.append(part)
    return os.pathsep.join(parts)


def projection_shape(texts):
    text = "\n".join(texts)
    headings = [line.strip() for line in text.splitlines() if line.lstrip().startswith("#")]
    omitted = []
    in_omitted = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("## Omitted"):
            in_omitted = True
            continue
        if in_omitted and stripped.startswith("## "):
            in_omitted = False
        if in_omitted and stripped.startswith("-"):
            names = stripped[1:].split("—", 1)[0]
            omitted.extend(name.strip() for name in names.split(",") if name.strip())
    return {
        "headings": headings,
        "omitted_fields": omitted,
        "has_omitted_section": bool(omitted) or any("Omitted" in item for item in headings),
        "text_sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
    }


def selected_workspace(prefix):
    pointer = json.loads((prefix / "workspace-checkpoints/active.json").read_text(encoding="utf-8"))
    capsule = Path(pointer["capsule_path"])
    if not capsule.is_file():
        capsule = prefix / "workspace-checkpoints" / pointer["capsule_sha256"].removeprefix("sha256:") / "capsule.json"
    value = json.loads(capsule.read_text(encoding="utf-8"))
    return Path(value["workspace_identity"]["workspace"])


def rebase_selection_pointers(prefix):
    """Make copied pointer locators name capsules inside the copied prefix."""
    root = prefix / "workspace-checkpoints"
    for path in root.rglob("active.json"):
        pointer = json.loads(path.read_text(encoding="utf-8"))
        digest = pointer.get("capsule_sha256", "").removeprefix("sha256:")
        capsule = root / digest / "capsule.json"
        if digest and capsule.is_file():
            pointer["capsule_path"] = str(capsule)
            path.write_text(
                json.dumps(pointer, ensure_ascii=False, separators=(",", ":")) + "\n",
                encoding="utf-8",
            )


class MCPHost:
    def __init__(self, source_prefix, runtime_prefix, workspace, surface, root, expect_bundle, policy=None, native_compat=False, trace=False):
        self.source_prefix = source_prefix
        self.runtime_prefix = runtime_prefix
        self.workspace = workspace
        self.surface = surface
        self.root = root
        self.expect_bundle = expect_bundle
        self.trace = trace
        self.cli_log = root / "cli.tsv"
        self.git_log = root / "git.tsv"
        self.poison_log = root / "python-poison.tsv"
        self.python_child_log = root / "python-child.tsv"
        self.stderr_path = root / "mcp.stderr"
        if trace:
            self._prepare_wrappers()
        env = dict(os.environ)
        for key in (
            "PYTHONPATH",
            "VIRTUAL_ENV",
            "CORD_PLG_NATIVE_COMPAT",
            "CORD_PLG_MCP_CLI",
            "CORD_PLG_MCP_NATIVE",
            "CORD_PLG_TRACE_CLI",
            "CORD_PLG_TRACE_GIT",
            "CORD_PLG_TRACE_POISON",
            "CORD_PLG_TRACE_PYTHON_CHILD",
            "CORD_PLG_POLICY",
            "CORD_PLG_PACK_ROOT",
            "CORD_PLG_PIN",
        ):
            env.pop(key, None)
        env.update({
            "CORD_PLG_PREFIX": str(runtime_prefix),
            "CORD_PLG_MCP_WORKSPACE": str(workspace),
            "CORD_PLG_MCP_TOOLS": surface,
            "HOME": str(root / "home"),
            "GIT_CONFIG_NOSYSTEM": "1",
            "LC_ALL": "C",
            "LANG": "C",
            "PATH": clean_path(),
        })
        if trace:
            env.update({
                "CORD_PLG_MCP_NATIVE": str(self.trace_bin / "cord-plg-child"),
                "CORD_PLG_TRACE_CLI": str(self.cli_log),
                "CORD_PLG_TRACE_GIT": str(self.git_log),
                "CORD_PLG_TRACE_POISON": str(self.poison_log),
                "CORD_PLG_TRACE_PYTHON_CHILD": str(self.python_child_log),
                "CORD_PLG_TRACE_REAL_CLI": str(source_prefix / "bin/cord-plg-native"),
                "CORD_PLG_TRACE_REAL_GIT": self.real_git,
                "CORD_PLG_TRACE_BASE_PATH": self.base_path,
                "CORD_PLG_TRACE_BIN": str(self.trace_bin),
                "CORD_PLG_TRACE_POISON_BIN": str(self.poison_bin),
                "PATH": str(self.trace_bin) + os.pathsep + self.base_path,
            })
        if policy is not None:
            env["CORD_PLG_POLICY"] = str(policy)
        if native_compat:
            env["CORD_PLG_NATIVE_COMPAT"] = "1"
        (root / "home").mkdir()
        self.stderr_handle = self.stderr_path.open("wb")
        command = (
            # The server itself, instrumented: tool calls go through the wrapper.
            [str(source_prefix / "bin/cord-plg-native"), "--prefix", str(runtime_prefix), "--mode", "text",
             "--cli", str(source_prefix / "bin/cord-plg"), "mcp"]
            if trace
            else [str(source_prefix / "bin/cord-plg"), "mcp"]
        )
        startup_started = time.perf_counter_ns()
        self.proc = subprocess.Popen(
            command,
            cwd=workspace,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.stderr_handle,
            env=env,
            bufsize=0,
        )
        self.request({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "rust-mcp-start", "version": "1"}},
        })
        self.notify({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self.startup_initialize_ms = round(
            (time.perf_counter_ns() - startup_started) / 1_000_000, 3
        )

    def _prepare_wrappers(self):
        self.trace_bin = self.root / "trace-bin"
        self.poison_bin = self.root / "poison-bin"
        self.trace_bin.mkdir()
        self.poison_bin.mkdir()
        self.real_git = shutil.which("git") or "/usr/bin/git"
        self.real_python3 = shutil.which("python3") or sys.executable
        self.real_python = shutil.which("python") or self.real_python3
        path_parts = [part for part in os.environ.get("PATH", "/usr/bin:/bin").split(os.pathsep) if Path(part).resolve() != self.trace_bin]
        self.base_path = os.pathsep.join(path_parts)
        write_executable(self.trace_bin / "git", """#!/bin/sh
printf '%s\\t' "$@" >>"$CORD_PLG_TRACE_GIT"; printf '\\n' >>"$CORD_PLG_TRACE_GIT"
exec "$CORD_PLG_TRACE_REAL_GIT" "$@"
""")
        write_executable(self.trace_bin / "cord-plg-child", """#!/bin/sh
printf '%s\\t' "$@" >>"$CORD_PLG_TRACE_CLI"; printf '\\n' >>"$CORD_PLG_TRACE_CLI"
if [ "${CORD_PLG_NATIVE_COMPAT:-}" != 1 ]; then
  case "$*" in
    *"--mode json"*start|*"--mode agent"*start) PATH="$CORD_PLG_TRACE_POISON_BIN:$CORD_PLG_TRACE_BIN:$CORD_PLG_TRACE_BASE_PATH"; export PATH ;;
    *) PATH="$CORD_PLG_TRACE_BIN:$CORD_PLG_TRACE_BASE_PATH"; export PATH ;;
  esac
else
  PATH="$CORD_PLG_TRACE_BIN:$CORD_PLG_TRACE_BASE_PATH"; export PATH
fi
exec "$CORD_PLG_TRACE_REAL_CLI" "$@"
""")
        for name, executable in (("python", self.real_python), ("python3", self.real_python3)):
            write_executable(self.trace_bin / name, """#!/bin/sh
printf '%s\\t' "$0" "$@" >>"$CORD_PLG_TRACE_PYTHON_CHILD"; printf '\\n' >>"$CORD_PLG_TRACE_PYTHON_CHILD"
exec """ + shlex.quote(executable) + """ "$@"
""")
        poison = """#!/bin/sh
printf '%s\\t' "$0" "$@" >>"$CORD_PLG_TRACE_POISON"; printf '\\n' >>"$CORD_PLG_TRACE_POISON"
exit 97
"""
        write_executable(self.poison_bin / "python", poison)
        write_executable(self.poison_bin / "python3", poison)

    def notify(self, value):
        raw = json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8") + b"\n"
        self.proc.stdin.write(raw)
        self.proc.stdin.flush()

    def _readline(self, timeout=120):
        selector = selectors.DefaultSelector()
        selector.register(self.proc.stdout, selectors.EVENT_READ)
        if not selector.select(timeout):
            raise TimeoutError("MCP response timed out")
        raw = self.proc.stdout.readline()
        if not raw:
            raise RuntimeError("MCP host exited before responding")
        return raw

    def request(self, value):
        raw = json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8") + b"\n"
        self.proc.stdin.write(raw)
        self.proc.stdin.flush()
        response = self._readline()
        return raw, response, json.loads(response)

    def memory_start(self):
        if self.trace:
            for path in (self.cli_log, self.git_log, self.poison_log, self.python_child_log):
                path.write_text("", encoding="utf-8")
        request = {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "memory_start", "arguments": {"workspace": str(self.workspace)}}}
        started = time.perf_counter_ns()
        request_raw, response_raw, response = self.request(request)
        latency_ms = round((time.perf_counter_ns() - started) / 1_000_000, 3)
        result = response.get("result") or {}
        texts = [item.get("text", "") for item in result.get("content", []) if item.get("type") == "text"]
        structured = result.get("structuredContent") or {}
        shape = projection_shape(texts)
        counts = call_counts(read_lines(self.cli_log)) if self.trace else {}
        return {
            "latency_ms": latency_ms,
            "mcp_host_startup_initialize_ms": self.startup_initialize_ms,
            "new_session_to_memory_start_ms_descriptive": round(
                self.startup_initialize_ms + latency_ms, 3
            ),
            "request_wire_bytes": len(request_raw),
            "response_wire_bytes": len(response_raw),
            "text_utf8_bytes": sum(len(text.encode("utf-8")) for text in texts),
            "projection_headings": shape["headings"],
            "projection_omitted_fields": shape["omitted_fields"],
            "projection_has_omitted_section": shape["has_omitted_section"],
            "projection_text_sha256": shape["text_sha256"],
            "structured_utf8_bytes": json_bytes(structured),
            "mode": structured.get("mode"),
            "result": structured.get("result"),
            "has_workflow": bool(structured.get("workflow")),
            "is_error": bool(result.get("isError")),
            "instrumentation": "trace_only_not_in_latency_distribution" if self.trace else "timed_uninstrumented_installed_entry",
            "cli_calls": read_lines(self.cli_log) if self.trace else None,
            "cli_count": counts.get("cli_count"),
            "raw_cli_count": counts.get("raw_cli_count"),
            "transport_count": counts.get("transport_count"),
            "cli_count_scope": (
                "business CLI only; exact mcp-call transport separately counted; raw count retained; nested self-invocations bypass wrapper"
                if self.trace else None
            ),
            "git_calls": read_lines(self.git_log) if self.trace else None,
            "git_count": len(read_lines(self.git_log)) if self.trace else None,
            "git_count_scope": (
                "PATH-resolved Git descendants; absolute-path Git calls would bypass the wrapper"
                if self.trace else None
            ),
            "python_poison_calls": read_lines(self.poison_log) if self.trace else None,
            "python_poison_count": len(read_lines(self.poison_log)) if self.trace else None,
            "python_child_calls": read_lines(self.python_child_log) if self.trace else None,
            "python_child_count": len(read_lines(self.python_child_log)) if self.trace else None,
            "mcp_python_host": "unavoidable_and_excluded_from_child_count",
            "response": response,
        }

    def close(self):
        if self.proc.stdin:
            self.proc.stdin.close()
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            self.proc.wait(timeout=5)
        self.stderr_handle.close()


def make_fresh_workspace(path):
    path.mkdir()
    subprocess.run(["git", "init", "-q"], cwd=path, check=True)
    subprocess.run(["git", "config", "user.name", "MCP benchmark"], cwd=path, check=True)
    subprocess.run(["git", "config", "user.email", "mcp@example.invalid"], cwd=path, check=True)
    (path / "fixture-界.txt").write_text("fresh fixture 界🦀\n", encoding="utf-8")
    subprocess.run(["git", "add", "fixture-界.txt"], cwd=path, check=True)
    subprocess.run(["git", "commit", "-qm", "fixture"], cwd=path, check=True)


def run_cli(source_prefix, runtime_prefix, workspace, args, payload=None, env_extra=None):
    env = dict(os.environ)
    for key in (
        "PYTHONPATH",
        "VIRTUAL_ENV",
        "CORD_PLG_NATIVE_COMPAT",
        "CORD_PLG_POLICY",
        "CORD_PLG_PACK_ROOT",
        "CORD_PLG_PIN",
    ):
        env.pop(key, None)
    env.update({
        "CORD_PLG_PREFIX": str(runtime_prefix),
        "GIT_CONFIG_NOSYSTEM": "1",
        "LC_ALL": "C",
        "LANG": "C",
        "PATH": clean_path(),
    })
    if env_extra:
        env.update({str(key): str(value) for key, value in env_extra.items()})
    proc = subprocess.run(
        [str(source_prefix / "bin/cord-plg"), *args],
        cwd=workspace,
        input=payload,
        capture_output=True,
        text=True,
        env=env,
        timeout=120,
    )
    try:
        value = json.loads(proc.stdout.strip().splitlines()[-1]) if proc.stdout.strip() else None
    except json.JSONDecodeError:
        value = None
    return {
        "returncode": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "json": value,
    }


def capsule_for_workspace(prefix, workspace):
    matches = []
    root = prefix / "workspace-checkpoints"
    for path in root.glob("*/capsule.json"):
        try:
            capsule = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        if (capsule.get("workspace_identity") or {}).get("workspace") == str(workspace):
            matches.append(path)
    if not matches:
        raise RuntimeError("no capsule found for fixture workspace: " + str(workspace))
    return max(matches, key=lambda path: path.stat().st_mtime_ns)


def one_mcp_call(source_prefix, runtime_prefix, workspace, surface, root, expect_bundle, policy=None, native_compat=False, trace=True):
    host = MCPHost(
        source_prefix,
        runtime_prefix,
        workspace,
        surface,
        root,
        expect_bundle,
        policy=policy,
        native_compat=native_compat,
        trace=trace,
    )
    try:
        return host.memory_start()
    finally:
        host.close()


def verify_suite(source_prefix, prefix_seed, resume, evidence, expect_bundle):
    """Functional controls. These are not included in benchmark distributions."""
    checks = []

    def record(name, passed, observed):
        checks.append({"name": name, "result": "pass" if passed else "failed", "observed": observed})

    for kind in ("malformed", "missing"):
        root = evidence / ("verify-" + kind)
        root.mkdir()
        runtime = root / "prefix"
        shutil.copytree(prefix_seed, runtime, symlinks=True)
        rebase_selection_pointers(runtime)
        capsule = capsule_for_workspace(runtime, resume)
        if kind == "malformed":
            capsule.write_text("{", encoding="utf-8")
        else:
            capsule.unlink()
        sample = one_mcp_call(source_prefix, runtime, resume, "core", root, expect_bundle)
        record(
            kind + "_capsule_no_fresh_fallback",
            sample["is_error"] and sample["result"] == "failed" and sample["mode"] != "fresh",
            sample,
        )

    basis_root = evidence / "verify-corrupt-basis"
    basis_root.mkdir()
    basis_runtime = basis_root / "prefix"
    shutil.copytree(prefix_seed, basis_runtime, symlinks=True)
    rebase_selection_pointers(basis_runtime)
    basis_workspace = basis_root / "workspace-界"
    make_fresh_workspace(basis_workspace)
    basis_fields = {
        "objective": "basis negative control",
        "constraints": [],
        "stage": "saved before rewrite",
        "unresolved": ["rewritten history must refuse"],
        "evidenceRefs": [],
        "next": "refuse without fresh fallback",
    }
    basis_saved = run_cli(
        source_prefix,
        basis_runtime,
        basis_workspace,
        ["--json", "memory", "save"],
        json.dumps(basis_fields),
    )
    subprocess.run(
        ["git", "commit", "--amend", "--allow-empty", "-qm", "rewritten fixture"],
        cwd=basis_workspace,
        check=True,
    )
    basis_call_root = basis_root / "call"
    basis_call_root.mkdir()
    basis = one_mcp_call(source_prefix, basis_runtime, basis_workspace, "core", basis_call_root, expect_bundle)
    record(
        "rewritten_basis_no_fresh_fallback",
        basis_saved["returncode"] == 0
        and basis["is_error"]
        and basis["result"] == "failed"
        and basis["mode"] != "fresh",
        {"save": basis_saved, "start": basis},
    )

    shared_root = evidence / "verify-root-rewrite-foreign-legacy"
    shared_root.mkdir()
    shared_runtime = shared_root / "prefix"
    shutil.copytree(source_prefix, shared_runtime, symlinks=True)
    shared_store = shared_runtime / "workspace-checkpoints"
    if shared_store.exists():
        shutil.rmtree(shared_store)
    workspace_a = shared_root / "workspace-a-界"
    workspace_b = shared_root / "workspace-b-界"
    make_fresh_workspace(workspace_a)
    make_fresh_workspace(workspace_b)
    saved_b = run_cli(
        source_prefix, shared_runtime, workspace_b, ["--json", "memory", "save"],
        json.dumps(dict(basis_fields, objective="foreign legacy owner")),
    )
    saved_a = run_cli(
        source_prefix, shared_runtime, workspace_a, ["--json", "memory", "save"],
        json.dumps(dict(basis_fields, objective="local scoped owner")),
    )
    legacy_owner = selected_workspace(shared_runtime)
    store_before = checkpoint_store_digests(shared_runtime)
    (workspace_a / "fixture-界.txt").write_text("rewritten content 界🦀\n", encoding="utf-8")
    subprocess.run(["git", "add", "fixture-界.txt"], cwd=workspace_a, check=True)
    subprocess.run(["git", "commit", "--amend", "-qm", "rewritten root content"],
                   cwd=workspace_a, check=True)
    shared_call_root = shared_root / "call"
    shared_call_root.mkdir()
    shared_start = one_mcp_call(
        source_prefix, shared_runtime, workspace_a, "core", shared_call_root,
        expect_bundle, trace=False,
    )
    save_after_rewrite = run_cli(
        source_prefix, shared_runtime, workspace_a, ["--json", "memory", "save"],
        json.dumps(dict(basis_fields, stage="must refuse after root rewrite")),
    )
    store_after_refusals = checkpoint_store_digests(shared_runtime)
    explicit_fresh = run_cli(
        source_prefix, shared_runtime, workspace_a, ["--json", "start", "--fresh"]
    )
    start_structured = ((shared_start["response"].get("result") or {})
                        .get("structuredContent") or {})
    record(
        "root_rewrite_foreign_legacy_refuses_mcp_and_save_without_mutation",
        saved_b["returncode"] == 0
        and saved_a["returncode"] == 0
        and legacy_owner == workspace_b.resolve()
        and shared_start["is_error"]
        and shared_start["result"] == "failed"
        and start_structured.get("reason_class") == "workspace_identity_drift"
        and save_after_rewrite["returncode"] != 0
        and (save_after_rewrite["json"] or {}).get("reason_class") == "workspace_identity_drift"
        and store_after_refusals == store_before
        and explicit_fresh["returncode"] == 0
        and (explicit_fresh["json"] or {}).get("result") == "ready"
        and (explicit_fresh["json"] or {}).get("mode") == "fresh"
        and ((explicit_fresh["json"] or {}).get("retained_checkpoint") or {})
            .get("capsule_sha256") == (saved_a["json"] or {}).get("capsule_sha256"),
        {
            "legacy_owner": str(legacy_owner),
            "save_b": saved_b,
            "save_a": saved_a,
            "start": shared_start,
            "save_after_rewrite": save_after_rewrite,
            "store_before": store_before,
            "store_after_refusals": store_after_refusals,
            "explicit_fresh": explicit_fresh,
        },
    )

    rewind_root = evidence / "verify-non-root-rewind"
    rewind_root.mkdir()
    rewind_runtime = rewind_root / "prefix"
    shutil.copytree(prefix_seed, rewind_runtime, symlinks=True)
    rebase_selection_pointers(rewind_runtime)
    rewind_workspace = rewind_root / "workspace-界"
    make_fresh_workspace(rewind_workspace)
    (rewind_workspace / "second.txt").write_text("second commit\n", encoding="utf-8")
    subprocess.run(["git", "add", "second.txt"], cwd=rewind_workspace, check=True)
    subprocess.run(["git", "commit", "-qm", "second fixture commit"], cwd=rewind_workspace, check=True)
    rewind_saved = run_cli(
        source_prefix,
        rewind_runtime,
        rewind_workspace,
        ["--json", "memory", "save"],
        json.dumps(basis_fields),
    )
    rewind_digest = rewind_saved["json"]["capsule_sha256"]
    rewind_capsule = json.loads((rewind_runtime / "workspace-checkpoints" /
                                rewind_digest.removeprefix("sha256:") / "capsule.json").read_bytes())
    rewind_task = run_cli(source_prefix, rewind_runtime, rewind_workspace,
                          ["--json", "start"])["json"]["task"]["work_id"]
    rewind_store = checkpoint_store_digests(rewind_runtime)
    subprocess.run(["git", "reset", "--hard", "HEAD^"], cwd=rewind_workspace, check=True,
                   stdout=subprocess.DEVNULL)
    rewind_call_root = rewind_root / "call"
    rewind_call_root.mkdir()
    rewind = one_mcp_call(
        source_prefix,
        rewind_runtime,
        rewind_workspace,
        "core",
        rewind_call_root,
        expect_bundle,
    )
    rewind_structured = rewind["response"]["result"]["structuredContent"]
    rewind_continuation = rewind_structured.get("continuation") or {}
    record(
        "non_root_rewind_resumes_same_checkpoint_without_redating",
        rewind_saved["returncode"] == 0
        and not rewind["is_error"]
        and rewind["result"] == "ready"
        and rewind["mode"] == "resume"
        and rewind_continuation.get("capsule_sha256") == rewind_digest
        and rewind_structured.get("task", {}).get("work_id") == rewind_task
        and rewind_continuation.get("basis_moved", {}).get("relation") == "rewind"
        and rewind_continuation.get("basis_moved", {}).get("forward") is False
        and rewind_continuation.get("basis_moved", {}).get("saved_head") == rewind_capsule["workspace_identity"]["head"][:12]
        and "### Evidence — stale" in rewind_structured.get("agent_view", {}).get("text", "")
        and checkpoint_store_digests(rewind_runtime) == rewind_store,
        {"save": rewind_saved, "start": rewind},
    )

    amend_root = evidence / "verify-non-root-amend"
    amend_root.mkdir()
    amend_runtime = amend_root / "prefix"
    shutil.copytree(prefix_seed, amend_runtime, symlinks=True)
    rebase_selection_pointers(amend_runtime)
    amend_workspace = amend_root / "workspace-界"
    make_fresh_workspace(amend_workspace)
    amended_file = amend_workspace / "second.txt"
    amended_file.write_text("tip version one\n", encoding="utf-8")
    subprocess.run(["git", "add", "second.txt"], cwd=amend_workspace, check=True)
    subprocess.run(["git", "commit", "-qm", "second fixture commit"], cwd=amend_workspace, check=True)
    amend_saved = run_cli(
        source_prefix,
        amend_runtime,
        amend_workspace,
        ["--json", "memory", "save"],
        json.dumps(basis_fields),
    )
    amend_digest = amend_saved["json"]["capsule_sha256"]
    amend_capsule = json.loads((amend_runtime / "workspace-checkpoints" /
                               amend_digest.removeprefix("sha256:") / "capsule.json").read_bytes())
    amend_task = run_cli(source_prefix, amend_runtime, amend_workspace,
                         ["--json", "start"])["json"]["task"]["work_id"]
    amend_store = checkpoint_store_digests(amend_runtime)
    amended_file.write_text("tip version two — changed bytes\n", encoding="utf-8")
    subprocess.run(["git", "add", "second.txt"], cwd=amend_workspace, check=True)
    subprocess.run(["git", "commit", "--amend", "-qm", "rewritten second fixture commit"],
                   cwd=amend_workspace, check=True)
    amend_call_root = amend_root / "call"
    amend_call_root.mkdir()
    amended = one_mcp_call(
        source_prefix,
        amend_runtime,
        amend_workspace,
        "core",
        amend_call_root,
        expect_bundle,
    )
    amended_structured = (
        (amended.get("response") or {}).get("result") or {}
    ).get("structuredContent") or {}
    record(
        "non_root_changed_tip_amend_resumes_diverged_without_redating",
        amend_saved["returncode"] == 0
        and not amended["is_error"]
        and amended["result"] == "ready"
        and amended["mode"] == "resume"
        and amended_structured.get("task", {}).get("work_id") == amend_task
        and amended_structured.get("continuation", {}).get("capsule_sha256") == amend_digest
        and amended_structured.get("continuation", {}).get("basis_moved", {}).get("relation") == "diverged"
        and amended_structured.get("continuation", {}).get("basis_moved", {}).get("forward") is False
        and amended_structured.get("continuation", {}).get("basis_moved", {}).get("saved_head") == amend_capsule["workspace_identity"]["head"][:12]
        and "### Evidence — stale" in amended_structured.get("agent_view", {}).get("text", "")
        and checkpoint_store_digests(amend_runtime) == amend_store,
        {"save": amend_saved, "start": amended},
    )

    root = evidence / "verify-workflow"
    root.mkdir()
    runtime = root / "prefix"
    shutil.copytree(prefix_seed, runtime, symlinks=True)
    rebase_selection_pointers(runtime)
    workspace = root / "workspace-界"
    make_fresh_workspace(workspace)
    fields = {
        "objective": "MCP workflow fixture 界",
        "constraints": ["same public MCP shape"],
        "stage": "frame",
        "unresolved": ["retired surfaces remain unavailable"],
        "evidenceRefs": [],
        "next": "benchmark combined start",
    }
    saved = run_cli(
        source_prefix,
        runtime,
        workspace,
        ["--json", "memory", "save", "--phase", "frame"],
        json.dumps(fields, ensure_ascii=False),
    )
    record("workflow_fixture_saved", saved["returncode"] == 0 and (saved["json"] or {}).get("result") == "pass", saved)
    workflow_root = root / "workflow-call"
    workflow_root.mkdir()
    workflow = one_mcp_call(source_prefix, runtime, workspace, "core", workflow_root, expect_bundle)
    structured = (workflow["response"].get("result") or {}).get("structuredContent") or {}
    wf = structured.get("workflow") or {}
    leaked = [key for key in ("cord_plg_start_bundle", "start", "text", "loop") if key in structured]
    record(
        "workflow_state_in_memory_start",
        workflow["result"] == "ready" and wf.get("spec") == "coding/v0" and wf.get("phase") == "frame"
        and not leaked,
        workflow,
    )
    retired_root = evidence / "verify-retired-surfaces"
    retired_root.mkdir()
    retired_runtime = retired_root / "prefix"
    shutil.copytree(prefix_seed, retired_runtime, symlinks=True)
    rebase_selection_pointers(retired_runtime)
    retired_workspace = retired_root / "workspace-界"
    make_fresh_workspace(retired_workspace)
    store_before = checkpoint_store_digests(retired_runtime)
    loop = run_cli(
        source_prefix,
        retired_runtime,
        retired_workspace,
        ["--json", "loop", "init", "--objective", "loop fixture", "--evaluator", "/usr/bin/true"],
    )
    record(
        "retired_loop_installed_entry_refuses_checkpoint_bytes_unchanged",
        loop["returncode"] != 0
        and (loop["json"] or {}).get("result") == "failed"
        and "retired from standalone Cord PLG" in (loop["json"] or {}).get("reason", "")
        and checkpoint_store_digests(retired_runtime) == store_before,
        loop,
    )
    full_env = dict(os.environ)
    for key in ("PYTHONPATH", "VIRTUAL_ENV", "CORD_PLG_NATIVE_COMPAT", "CORD_PLG_MCP_CLI"):
        full_env.pop(key, None)
    full_env.update({
        "CORD_PLG_PREFIX": str(retired_runtime),
        "CORD_PLG_MCP_WORKSPACE": str(retired_workspace),
        "CORD_PLG_MCP_TOOLS": "full",
        "HOME": str(retired_root / "home"),
        "GIT_CONFIG_NOSYSTEM": "1",
        "LC_ALL": "C",
        "LANG": "C",
        "PATH": clean_path(),
    })
    (retired_root / "home").mkdir()
    full = subprocess.run(
        [str(source_prefix / "bin/cord-plg"), "--json", "mcp"], cwd=retired_workspace,
        input="", capture_output=True, text=True, env=full_env, timeout=30,
    )
    try:
        full_json = json.loads(full.stdout.strip())
    except json.JSONDecodeError:
        full_json = None
    record(
        "retired_full_mcp_installed_entry_refuses_checkpoint_bytes_unchanged",
        full.returncode != 0
        and isinstance(full_json, dict)
        and full_json.get("command") == "mcp"
        and full_json.get("result") == "failed"
        and "full MCP is retired from standalone Cord PLG" in full_json.get("reason", "")
        and checkpoint_store_digests(retired_runtime) == store_before,
        {"returncode": full.returncode, "json": full_json, "stdout": full.stdout, "stderr": full.stderr},
    )
    record(
        "python_poison_guards_hot_core_children",
        workflow["python_poison_count"] == 0,
        {"core": workflow["python_poison_calls"]},
    )
    if expect_bundle:
        record(
            "candidate_python_child_boundary",
            workflow["python_child_count"] == 0,
            {
                "mcp_host": workflow["mcp_python_host"],
                "core_child_python": workflow["python_child_calls"],
            },
        )
    expected_core = 1 if expect_bundle else 3
    if expect_bundle:
        body = workflow["response"]["result"]
        view = body["structuredContent"].get("agent_view", {})
        text = body["content"][0]["text"]
        record("structured_agent_view_same_start", view.get("text") == text
               and view.get("text_sha256") == "sha256:" + hashlib.sha256(text.encode()).hexdigest()
               and view.get("bytes") == len(text.encode()) <= view.get("budget", 0)
               and view.get("capsule_sha256") == body["structuredContent"]["continuation"]["capsule_sha256"], view)
    record(
        "cli_count_matches_requested_path",
        workflow["cli_count"] == expected_core,
        {"expected_core": expected_core, "actual_core": workflow["cli_count"]},
    )

    if expect_bundle:
        policy_root = evidence / "verify-policy"
        policy_root.mkdir()
        policy_runtime = policy_root / "prefix"
        shutil.copytree(prefix_seed, policy_runtime, symlinks=True)
        rebase_selection_pointers(policy_runtime)
        policy_workspace = policy_root / "workspace-界"
        make_fresh_workspace(policy_workspace)
        policy = json.loads((source_prefix / "bin/policies/v0.json").read_text(encoding="utf-8"))
        policy["id"] = "mcp-bundle-policy-control"
        policy["tiers"]["unchanged"] = "needs_review"
        relative_policy = policy_workspace / "relative-policy.json"
        relative_policy.write_text(json.dumps(policy, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        subprocess.run(["git", "add", "relative-policy.json"], cwd=policy_workspace, check=True)
        subprocess.run(["git", "commit", "-qm", "add policy fixture"], cwd=policy_workspace, check=True)
        policy_fields = {
            "objective": "policy bundle control",
            "constraints": ["explicit policy must be selected"],
            "stage": "saved before policy projection",
            "unresolved": ["observe projection ledger delta"],
            "evidenceRefs": [],
            "next": "render with explicit policy",
        }
        policy_saved = run_cli(
            source_prefix,
            policy_runtime,
            policy_workspace,
            ["--json", "memory", "save"],
            json.dumps(policy_fields),
        )
        record(
            "policy_resume_fixture_saved",
            policy_saved["returncode"] == 0
            and (policy_saved["json"] or {}).get("result") == "pass",
            policy_saved,
        )
        policy_ledger = policy_runtime / "ledger/projections.jsonl"
        policy_deltas = {}
        for label, selected in (("relative", "relative-policy.json"), ("absolute", relative_policy)):
            call_root = policy_root / (label + "-call")
            call_root.mkdir()
            ledger_before = policy_ledger.read_bytes() if policy_ledger.is_file() else b""
            sample = one_mcp_call(
                source_prefix, policy_runtime, policy_workspace, "core", call_root, expect_bundle, policy=selected
            )
            delta = appended_jsonl(policy_ledger, ledger_before)
            policy_deltas[label] = delta
            text = "\n".join(
                item.get("text", "")
                for item in (sample["response"].get("result") or {}).get("content", [])
                if item.get("type") == "text"
            )
            record(
                label + "_policy_selected_by_bundle",
                sample["result"] == "ready"
                and sample["mode"] == "resume"
                and sample["cli_count"] == 1
                and "### Stage — needs_review" in text
                and "### Objective — fresh" in text,
                sample,
            )
        compat_root = policy_root / "legacy-compat-call"
        compat_root.mkdir()
        compat = one_mcp_call(
            source_prefix,
            policy_runtime,
            policy_workspace,
            "core",
            compat_root,
            expect_bundle,
            policy="relative-policy.json",
            native_compat=True,
        )
        compat_text = "\n".join(
            item.get("text", "")
            for item in (compat["response"].get("result") or {}).get("content", [])
            if item.get("type") == "text"
        )
        # The compatibility route is gone (C8): a leftover
        # CORD_PLG_NATIVE_COMPAT changes nothing, the call stays native.
        record(
            "legacy_explicit_policy_compatibility",
            compat["result"] == "ready"
            and compat["mode"] == "resume"
            and compat["cli_count"] == 1
            and "### Stage — needs_review" in compat_text
            and "### Objective — fresh" in compat_text,
            compat,
        )
        record(
            "mcp_projection_ledger_delta",
            all(
                isinstance(policy_deltas.get(label), list)
                and len(policy_deltas[label]) == 1
                and policy_deltas[label][0].get("trigger") == "mcp"
                and policy_deltas[label][0].get("workspace") == str(policy_workspace)
                and policy_deltas[label][0].get("policy") == "mcp-bundle-policy-control"
                and "text" not in policy_deltas[label][0]
                and "agent_view" not in policy_deltas[label][0]
                for label in ("relative", "absolute")
            ),
            policy_deltas,
        )

        invalid_root = evidence / "verify-missing-policy"
        invalid_root.mkdir()
        invalid_runtime = invalid_root / "prefix"
        shutil.copytree(prefix_seed, invalid_runtime, symlinks=True)
        rebase_selection_pointers(invalid_runtime)
        invalid_workspace = invalid_root / "workspace-界"
        make_fresh_workspace(invalid_workspace)
        invalid_ledger = invalid_runtime / "ledger/projections.jsonl"
        ledger_before = invalid_ledger.read_bytes() if invalid_ledger.is_file() else b""
        invalid_call_root = invalid_root / "call"
        invalid_call_root.mkdir()
        invalid = one_mcp_call(
            source_prefix,
            invalid_runtime,
            invalid_workspace,
            "core",
            invalid_call_root,
            expect_bundle,
            policy="missing-policy.json",
        )
        invalid_text = "\n".join(
            item.get("text", "")
            for item in (invalid["response"].get("result") or {}).get("content", [])
            if item.get("type") == "text"
        )
        try:
            invalid_fallback = json.loads(invalid_text)
        except json.JSONDecodeError:
            invalid_fallback = None
        record(
            "invalid_policy_preserves_observation_without_projection_retry",
            not invalid["is_error"]
            and invalid["result"] == "ready"
            and invalid["mode"] == "fresh"
            and invalid["cli_count"] == 1
            and isinstance(invalid_fallback, dict)
            and invalid_fallback.get("result") == "ready"
            and invalid_fallback.get("mode") == "fresh"
            and invalid["response"]["result"]["structuredContent"]["agent_view"]["text"] is None
            and invalid["response"]["result"]["structuredContent"]["agent_view"]["reason_class"]
            and (invalid_ledger.read_bytes() if invalid_ledger.is_file() else b"") == ledger_before,
            {"sample": invalid, "fallback_text_json": invalid_fallback},
        )

        fallback_root = evidence / "verify-provider-policy-fallback"
        fallback_root.mkdir()
        fallback_runtime = fallback_root / "prefix"
        shutil.copytree(prefix_seed, fallback_runtime, symlinks=True)
        rebase_selection_pointers(fallback_runtime)
        dataset = fallback_root / "dataset"
        dataset.mkdir()
        data = dataset / "rows.csv"
        data.write_text("id,value\n1,x\n", encoding="utf-8")
        manifest = {
            "kind": "cord-dataset-manifest",
            "dataset_id": "mcp-policy-fallback",
            "version": "1",
            "schema_version": "rows-v1",
            "files": [{"path": data.name, "sha256": hashlib.sha256(data.read_bytes()).hexdigest()}],
        }
        (dataset / "cord-basis.json").write_text(
            json.dumps(manifest, separators=(",", ":")) + "\n", encoding="utf-8"
        )
        python_log = fallback_root / "python-children.tsv"
        python_bin = fallback_root / "python-bin"
        python_bin.mkdir()
        for name in ("python", "python3"):
            executable = shutil.which(name) or sys.executable
            write_executable(
                python_bin / name,
                "#!/bin/sh\nprintf '%s\\t' \"$0\" \"$@\" >>\"$CORD_PLG_FALLBACK_PYTHON_LOG\"; printf '\\n' >>\"$CORD_PLG_FALLBACK_PYTHON_LOG\"\nexec "
                + shlex.quote(executable)
                + " \"$@\"\n",
            )
        fallback_rows = {}
        for label, selected in (
            ("valid", source_prefix / "bin/policies/v0.json"),
            ("missing", dataset / "missing-policy.json"),
        ):
            before_python = len(read_lines(python_log))
            call = run_cli(
                source_prefix,
                fallback_runtime,
                dataset,
                ["--json", "start"],
                env_extra={
                    "CORD_PLG_MCP_START_BUNDLE": "1",
                    "CORD_PLG_POLICY": selected,
                    "CORD_PLG_FALLBACK_PYTHON_LOG": python_log,
                    "PATH": str(python_bin) + os.pathsep + clean_path(),
                },
            )
            value = call["json"] or {}
            observed_start = value.get("start") if value.get("cord_plg_start_bundle") == 1 else value
            python_delta = read_lines(python_log)[before_python:]
            fallback_rows[label] = {
                "call": call,
                "observed_start": observed_start,
                "python_children": python_delta,
            }
            record(
                "provider_policy_fallback_" + label,
                call["returncode"] == 0
                and isinstance(observed_start, dict)
                and observed_start.get("result") == "ready"
                and "--policy is only valid" not in (call["stdout"] + call["stderr"])
                # A dataset workspace is served natively (C8 step 3): no Python.
                and not python_delta,
                fallback_rows[label],
            )
    else:
        checks.extend(
            {"name": name, "result": "not_applicable", "observed": "candidate-only combined bundle control"}
            for name in (
                "candidate_python_child_boundary",
                "policy_resume_fixture_saved",
                "relative_policy_selected_by_bundle",
                "absolute_policy_selected_by_bundle",
                "legacy_explicit_policy_compatibility",
                "invalid_policy_preserves_observation_without_projection_retry",
                "mcp_projection_ledger_delta",
                "provider_policy_fallback_valid",
                "provider_policy_fallback_missing",
            )
        )
    return checks


def make_continuation_seed(source_prefix, continuation_prefix, evidence):
    seed = evidence / "real-continuation-seed"
    shutil.copytree(source_prefix, seed, symlinks=True)
    target = seed / "workspace-checkpoints"
    if target.exists():
        shutil.rmtree(target)
    shutil.copytree(continuation_prefix / "workspace-checkpoints", target, symlinks=True)
    rebase_selection_pointers(seed)
    return seed


def make_resume_seed(source_prefix, workspace, evidence):
    seed = evidence / "fixture-resume-seed"
    shutil.copytree(source_prefix, seed, symlinks=True)
    rebase_selection_pointers(seed)
    fields = {
        "objective": "black-box MCP start benchmark 界",
        "constraints": ["same public MCP shape", "preserve UTF-8 🦀"],
        "stage": "resume fixture saved",
        "unresolved": ["measure the supported core surface"],
        "evidenceRefs": [],
        "next": "call memory_start",
    }
    saved = run_cli(
        source_prefix,
        seed,
        workspace,
        ["--json", "memory", "save"],
        json.dumps(fields, ensure_ascii=False),
    )
    if saved["returncode"] != 0 or (saved["json"] or {}).get("result") != "pass":
        raise RuntimeError("could not create isolated resume fixture: " + json.dumps(saved, ensure_ascii=False))
    return seed


def benchmark_case(source_prefix, prefix_seed, workspace, surface, evidence, expect_bundle, iterations):
    samples = []
    for index in range(iterations):
        case = evidence / f"{workspace.name}-{surface}-{index + 1:02d}"
        case.mkdir()
        runtime = case / "prefix"
        shutil.copytree(prefix_seed, runtime, symlinks=True)
        rebase_selection_pointers(runtime)
        host = MCPHost(source_prefix, runtime, workspace, surface, case, expect_bundle, trace=False)
        try:
            samples.append(host.memory_start())
        finally:
            host.close()
    trace_root = evidence / f"{workspace.name}-{surface}-trace"
    trace_root.mkdir()
    trace_runtime = trace_root / "prefix"
    shutil.copytree(prefix_seed, trace_runtime, symlinks=True)
    rebase_selection_pointers(trace_runtime)
    trace = one_mcp_call(
        source_prefix, trace_runtime, workspace, surface, trace_root, expect_bundle, trace=True
    )
    trace["latency_ms"] = "not_used_in_latency_distribution"
    result = summarize(samples)
    result["trace"] = trace
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--prefix", type=Path, required=True, help="installed prefix whose immutable code and seed state are exercised")
    parser.add_argument("--evidence-dir", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--iterations", type=int, default=7)
    parser.add_argument("--expect-adapter", choices=("legacy", "bundle"), required=True,
                        help="required artifact expectation; validated by observed 3 or 1 core adapter-direct CLI calls")
    parser.add_argument("--verify", action="store_true", help="run fail-closed, workflow, retired-surface, public-shape, and poison controls")
    parser.add_argument("--verify-only", action="store_true",
                        help="run functional controls without collecting benchmark samples")
    parser.add_argument("--real-workspace", type=Path, help="read-only real Git workspace to exercise with an isolated continuation copy")
    parser.add_argument("--continuation-prefix", type=Path, help="prefix whose workspace-checkpoints are copied for --real-workspace")
    parser.add_argument("--quiet", action="store_true", help="write raw JSON to --output without echoing it to stdout")
    args = parser.parse_args()
    expect_bundle = args.expect_adapter == "bundle"
    source_prefix = args.prefix.resolve()
    required = [source_prefix / "bin/cord-plg", source_prefix / "bin/cord-plg-native"]
    missing = [str(path) for path in required if not path.is_file()]
    if missing:
        parser.error("installed prefix is incomplete: " + ", ".join(missing))
    evidence = (args.evidence_dir or Path(tempfile.mkdtemp(prefix="cord-mcp-start-"))).resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    fresh = evidence / "fresh-workspace-界"
    make_fresh_workspace(fresh)
    resume = evidence / "resume-workspace-界"
    make_fresh_workspace(resume)
    resume_seed = make_resume_seed(source_prefix, resume, evidence)
    report = {
        "schema": SCHEMA,
        "result": "not_run",
        "kind": "not_run",
        "requested_comparison_side": "after" if expect_bundle else "before",
        "adapter_expectation": args.expect_adapter,
        "source_prefix": str(source_prefix),
        "source_cli_sha256": sha256(source_prefix / "bin/cord-plg"),
        "source_native_sha256": sha256(source_prefix / "bin/cord-plg-native"),
        "evidence_dir": str(evidence),
        "iterations": args.iterations,
        "measurement": {
            "latency": "uninstrumented complete tools/call memory_start request through installed bin/cord-plg mcp, after initialize/initialized; one new MCP host per sample",
            "core": "CORD_PLG_MCP_TOOLS=core",
            "retired_surface_controls": "full MCP and Loop are refusal-only controls outside latency distributions",
            "mcp_host_startup": "excluded from request latency; initialization completes before the timer starts",
            "mcp_host_startup_metric": "separate uninstrumented wall time from immediately before Popen through initialize response and initialized notification flush; fixture copy/setup excluded",
            "new_session_descriptive_sum": "per-sample startup+initialize plus tools/call latency; descriptive wall-time sum, not an LLM round metric",
            "cli_and_git_counts": "one separate instrumented trace-only call per case; never included in latency distributions; CLI count covers adapter-direct invocations and labels nested self-invocation blind spots",
            "trace_wrappers": "the native MCP server is started directly only for trace calls so CORD_PLG_MCP_NATIVE can point at the counting wrapper",
            "timed_path": "actual installed cord-plg mcp entry with sanitized inherited instrumentation variables and no wrappers or poison PATH",
            "os_cold": False,
            "p95": "nearest-rank",
            "model_turns": "not_run",
            "model_tokens": "not_run",
            "reason": "measured protocol replay only; no real LLM session was executed, so no model-round or token claim is made",
        },
        "workspaces": {"fresh": str(fresh), "resume": str(resume)},
        "cases": {},
    }
    try:
        if not args.verify_only:
            for name, workspace, seed in (("fresh", fresh, source_prefix), ("resume", resume, resume_seed)):
                report["cases"][name + "_core"] = benchmark_case(
                    source_prefix, seed, workspace, "core", evidence, expect_bundle, args.iterations
                )
        if not args.verify_only and (args.real_workspace or args.continuation_prefix):
            if not (args.real_workspace and args.continuation_prefix):
                raise ValueError("--real-workspace and --continuation-prefix must be used together")
            real_workspace = args.real_workspace.resolve()
            continuation_prefix = args.continuation_prefix.resolve()
            if not (real_workspace / ".git").exists() or not (continuation_prefix / "workspace-checkpoints").is_dir():
                raise ValueError("real workspace or continuation prefix is unavailable")
            real_seed = make_continuation_seed(source_prefix, continuation_prefix, evidence)
            report["workspaces"]["real_resume"] = str(real_workspace)
            report["cases"]["real_resume_core"] = benchmark_case(
                source_prefix, real_seed, real_workspace, "core", evidence, expect_bundle, args.iterations
            )
        report["verification"] = verify_suite(source_prefix, resume_seed, resume, evidence, expect_bundle) if (args.verify or args.verify_only) else {
            "result": "not_run", "reason": "pass --verify to execute functional controls"
        }
        bad = []
        adapter_checks = []
        for name, case in report["cases"].items():
            expected_mode = "fresh" if name.startswith("fresh_") else "resume"
            for sample in case["samples"]:
                if sample["result"] != "ready" or sample["mode"] != expected_mode or sample["is_error"]:
                    bad.append({"case": name, "sample": sample})
            expected_cli = 1 if expect_bundle else 3
            trace = case["trace"]
            trace_ok = (
                trace["result"] == "ready"
                and trace["mode"] == expected_mode
                and not trace["is_error"]
                and trace["python_poison_count"] == 0
                and trace["cli_count"] == expected_cli
                and trace["transport_count"] == (0 if os.environ.get("CORD_PLG_MCP_MODE") == "inprocess" else 1)
            )
            adapter_check = {
                "case": name,
                "result": "pass" if trace_ok else "failed",
                "expected": {
                    "mode": expected_mode,
                    "adapter_direct_cli_count": expected_cli,
                    "transport_count": 0 if os.environ.get("CORD_PLG_MCP_MODE") == "inprocess" else 1,
                    "python_poison_count": 0,
                },
                "observed": {
                    "result": trace["result"],
                    "mode": trace["mode"],
                    "is_error": trace["is_error"],
                    "adapter_direct_cli_count": trace["cli_count"],
                    "transport_count": trace["transport_count"],
                    "raw_cli_count": trace["raw_cli_count"],
                    "git_count": trace["git_count"],
                    "python_poison_count": trace["python_poison_count"],
                },
            }
            adapter_checks.append(adapter_check)
            if not trace_ok:
                bad.append(adapter_check)
        if args.verify_only:
            report["adapter_validation"] = {
                "result": "not_run",
                "reason": "verification-only run does not collect benchmark case traces",
            }
            report["kind"] = "verification_only"
        else:
            adapter_passed = bool(adapter_checks) and all(
                row["result"] == "pass" for row in adapter_checks
            )
            report["adapter_validation"] = {
                "result": "pass" if adapter_passed else "failed",
                "expectation": args.expect_adapter,
                "validated_observed_shape": (
                    "bundle_core_1" if expect_bundle else "legacy_core_3"
                ) if adapter_passed else None,
                "checks": adapter_checks,
            }
            report["kind"] = (
                "after" if expect_bundle else "before"
            ) if adapter_passed else "inconclusive"
        if args.verify or args.verify_only:
            bad.extend(row for row in report["verification"] if row["result"] == "failed")
        report["result"] = "pass" if not bad else "failed"
        report["failures"] = bad
    except Exception as exc:
        report["result"] = "failed"
        report["failures"] = [{"exception": repr(exc)}]
    raw = json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    output = args.output or evidence / ("after.json" if expect_bundle else "before.json")
    output.write_text(raw, encoding="utf-8")
    if not args.quiet:
        sys.stdout.write(raw)
    return 0 if report["result"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
