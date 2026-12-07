#!/usr/bin/env python3
"""cord-plg gate -- the merge gate (run in CI as a required check).

An agent can skip `verify`; it cannot skip the merge. The gate judges only
what CI can see for itself and trusts no local record:

1. The declared checks (.cord/verify.json, as committed) may not be weakened
   without a human: compared with the merge base, removing a check or
   changing its command is a widening and fails unless approved
   (--approved, or CORD_GATE_APPROVED=true, e.g. from a PR label).
   Adding a check is not a widening.
2. CI runs every declared check itself, with the same rules as `verify`
   (real exit code, pipefail, process group killed, timeout).
3. It fails closed: no declared checks, an unreadable file, a dirty tree, or
   an unresolvable base is a failure with its reason, never a silent pass.

Usage: cord-plg gate [--base REF] [--approved] [--timeout SECONDS] [--json]
       python3 plg-gate.py ...   (bundled native, or CORD_PLG_GATE_NATIVE)
Exit: 0 pass, 1 failed, 2 usage.
"""
import argparse
import json
import os
import re
import signal
import subprocess
import sys

DECLARED = ".cord/verify.json"
TIMEOUT_DEFAULT, TIMEOUT_MAX = 900, 3600
TAIL = 2000


class NativeVerification:
    """Transport only: the native use case owns execution and its receipt."""
    def __init__(self):
        self.path = os.environ.get("CORD_PLG_GATE_NATIVE") or os.path.join(
            os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "cord-plg-native")
        self.child = None
        self.cancelled = None

    def cancel(self, signum, _frame):
        self.cancelled = signum
        if self.child is not None:
            try:
                self.child.send_signal(signum)
            except ProcessLookupError:
                pass

    def plan(self, root, head, base):
        """Native interprets declarations; Python supplies committed Git inputs."""
        if self.cancelled:
            raise ValueError("gate cancelled before declaration read")
        try:
            self.child = subprocess.Popen([self.path, "--mode", "json", "verification-plan"],
                cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            if self.cancelled:
                self.cancel(self.cancelled, None)
            stdout, stderr = self.child.communicate(json.dumps({"head": head, "base": base}), timeout=35)
            code = self.child.returncode
        except OSError as error:
            raise ValueError(f"native verifier unavailable: {error}; use the current source or pack") from error
        except subprocess.TimeoutExpired as error:
            self.child.kill()
            self.child.communicate()
            raise ValueError("native declaration plan timed out") from error
        finally:
            self.child = None
        if code != 0:
            reason = stderr[-TAIL:]
            try:
                failure = json.loads(stdout)
                if failure.get("result") == "failed" and isinstance(failure.get("reason"), str):
                    reason = failure["reason"][-TAIL:]
            except (ValueError, AttributeError):
                pass
            raise ValueError(f"native declaration plan failed (exit {code}): {reason}")
        try:
            value = json.loads(stdout)
            commands = value["commands"]
            if (value["schema"] != "cord-verification-plan/v1" or not isinstance(commands, dict)
                    or not isinstance(value["widenings"], list)
                    or not all(isinstance(k, str) and k and isinstance(v, dict)
                        and isinstance(v.get("run"), str) and v["run"].strip()
                        and v.get("scope") in ("focused", "full") for k, v in commands.items())):
                raise ValueError("invalid declaration plan")
            for change in value["widenings"]:
                if (not isinstance(change, dict) or not isinstance(change.get("id"), str)
                        or change.get("change") not in ("removed", "changed")
                        or "was" not in change or (change["change"] == "changed" and "now" not in change)):
                    raise ValueError("invalid declaration change")
        except (ValueError, KeyError, TypeError) as error:
            raise ValueError("native declaration plan produced no usable receipt") from error
        return value

    def run(self, root, key, command, timeout):
        if self.cancelled:
            raise ValueError("gate cancelled before verification")
        try:
            self.child = subprocess.Popen(
                [self.path, "--mode", "json", "verify", "--stateless"], cwd=root,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            if self.cancelled:
                self.cancel(self.cancelled, None)
            stdout, stderr = self.child.communicate(json.dumps(
                {"id": key, "command": command, "timeout_s": timeout, "fresh": True}))
            code = self.child.returncode
        except OSError as error:
            raise ValueError(f"native verifier unavailable: {error}; build the current source or use its pack") from error
        finally:
            self.child = None
        try:
            receipt = json.loads(stdout)
            if (type(receipt["exit_code"]) is not int or not 0 <= code <= 255
                    or receipt["exit_code"] != code or receipt["command"] != command
                    or receipt["kind"] != "cord-plg-verify"
                    or receipt["result"] != ("pass" if code == 0 else "fail")
                    or receipt.get("id") != key or receipt.get("reused") is True
                    or type(receipt["duration_ms"]) is not int or receipt["duration_ms"] < 0
                    or not re.fullmatch(r"sha256:[0-9a-f]{64}", receipt["output_sha256"])
                    or not isinstance(receipt["output_tail"], str)
                    or not isinstance(receipt["timed_out"], bool)
                    or not isinstance(receipt["pipefail"], bool)
                    or not isinstance(receipt["cancelled"], bool)
                    or receipt["recording"] != {"status": "not_applicable", "reason": "stateless"}
                    or (receipt["timed_out"] and not receipt["cancelled"] and code != 124)
                    or (receipt["cancelled"] and (type(receipt["signal"]) is not int
                        or receipt["signal"] not in (signal.SIGTERM, signal.SIGINT)
                        or code != 128 + receipt["signal"]))
                    or (not receipt["cancelled"] and receipt["signal"] is not None)):
                raise ValueError("inconsistent native receipt")
        except (ValueError, KeyError, TypeError) as error:
            raise ValueError(f"native verification produced no usable receipt (exit {code}): {stderr[-TAIL:]}") from error
        return receipt


def git(root, *args):
    return subprocess.run(["git", "-C", root, *args], capture_output=True, text=True, stdin=subprocess.DEVNULL)


def declared_at(root, rev):
    """The committed checks at rev: (commands or None if absent, error)."""
    shown = git(root, "show", f"{rev}:{DECLARED}")
    if shown.returncode != 0:
        exists = git(root, "cat-file", "-e", f"{rev}:{DECLARED}")
        return (None, None) if exists.returncode != 0 else (None, f"{DECLARED} unreadable at {rev}")
    return shown.stdout, None


def resolve_base(root, requested):
    candidates = [requested] if requested else []
    target = os.environ.get("GITHUB_BASE_REF")
    if not requested and target:
        candidates += [f"origin/{target}", target]
    if not requested:
        candidates += ["origin/HEAD", "origin/main"]
    for ref in candidates:
        merged = git(root, "merge-base", "HEAD", ref)
        if merged.returncode == 0 and merged.stdout.strip():
            return merged.stdout.strip(), ref
    return None, None


def truthy(value):
    return str(value or "").strip().lower() in ("1", "true", "yes")


def gate(args, native):
    top = git(os.getcwd(), "rev-parse", "--show-toplevel")
    if top.returncode != 0:
        return {"result": "failed", "reasons": ["not inside a Git repository"]}
    root = top.stdout.strip()
    out = {"result": "failed", "reasons": [], "declared": DECLARED, "checks": [], "widenings": []}
    out["head"] = git(root, "rev-parse", "HEAD").stdout.strip() or None
    dirty = git(root, "status", "--porcelain", "--untracked-files=no")
    if dirty.returncode != 0 or dirty.stdout.strip():
        out["reasons"].append("tracked files differ from HEAD: the gate judges committed code only")
    base_rev, base_ref = resolve_base(root, args.base)
    out["base"], out["base_ref"] = base_rev, base_ref
    if base_rev is None:
        out["reasons"].append("cannot resolve the merge base (fetch the target branch, or pass --base)")
    head_doc, head_error = declared_at(root, "HEAD")
    base_doc, base_error = declared_at(root, base_rev) if base_rev else (None, None)
    for error in (head_error, base_error):
        if error:
            out["reasons"].append(error)
    out["approved"] = bool(args.approved or truthy(os.environ.get("CORD_GATE_APPROVED")))
    if head_error or base_error:
        return out
    try:
        plan = native.plan(root, head_doc, base_doc)
    except ValueError as error:
        out["reasons"].append(str(error))
        return out
    head_checks, out["widenings"] = plan["commands"], plan["widenings"]
    if out["widenings"] and not out["approved"]:
        out["reasons"].append("declared checks were removed or changed since the base: a human must approve "
                              "(label the pull request, or --approved)")
    if not head_error and not head_checks:
        out["reasons"].append(f"no checks declared in {DECLARED}: nothing to judge")
    for key, declared in sorted(head_checks.items()):
        command = declared["run"]
        try:
            receipt = native.run(root, key, command, args.timeout)
        except ValueError as error:
            out["reasons"].append(str(error))
            break
        code, timed_out = receipt["exit_code"], receipt["timed_out"]
        check = {"id": key, "command": command, "result": "pass" if code == 0 else "fail", "exit_code": code,
                 "scope": declared["scope"],
                 "output_sha256": receipt["output_sha256"], "duration_ms": receipt["duration_ms"],
                 "timed_out": timed_out, "pipefail": receipt["pipefail"],
                 "output_tail": receipt["output_tail"][-TAIL:], "cancelled": receipt.get("cancelled", False)}
        out["checks"].append(check)
        if code != 0:
            out["reasons"].append(f"check {key!r} failed: exit {code}" + (" (timed out)" if timed_out else ""))
        if native.cancelled:
            break
    if native.cancelled:
        out["reasons"].append(f"gate cancelled: signal {native.cancelled}")
    if not out["reasons"]:
        out["result"] = "pass"
    return out


def render(out):
    lines = [f"cord gate: {out['result']}"]
    if out.get("head"):
        lines.append(f"  head {out['head'][:12]}  base {(out.get('base') or '?')[:12]} ({out.get('base_ref') or '-'})")
    for w in out.get("widenings", []):
        detail = f"{w['was']!r} -> {w['now']!r}" if w["change"] == "changed" else f"was {w['was']!r}"
        lines.append(f"  widening: {w['id']} {w['change']} ({detail})" + ("  [approved]" if out.get("approved") else ""))
    for c in out.get("checks", []):
        lines.append(f"  {c['result']:4}  {c['id']}: exit {c['exit_code']}, {c['duration_ms']} ms  ({c['command']})")
    for reason in out.get("reasons", []):
        lines.append(f"  reason: {reason}")
    return "\n".join(lines)


def step_summary(out):
    path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not path:
        return
    rows = "\n".join(f"| {c['id']} | `{c['command']}` | {c['result']} | {c['exit_code']} |" for c in out.get("checks", []))
    text = [f"### Cord gate: {out['result']}", "", "| check | command | result | exit |", "|---|---|---|---|", rows, ""]
    text += [f"- widening: `{w['id']}` {w['change']}" for w in out.get("widenings", [])]
    text += [f"- {r}" for r in out.get("reasons", [])]
    try:
        with open(path, "a", encoding="utf-8") as fh:
            fh.write("\n".join(text) + "\n")
    except OSError:
        pass


def main(argv=None):
    parser = argparse.ArgumentParser(prog="cord-plg gate", description=__doc__.split("\n")[0])
    parser.add_argument("--base", help="merge base ref (default: $GITHUB_BASE_REF, origin/HEAD, origin/main)")
    parser.add_argument("--approved", action="store_true", help="a human approved removed/changed checks")
    parser.add_argument("--timeout", type=int, default=TIMEOUT_DEFAULT, help="seconds per check (default 900)")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    if not 1 <= args.timeout <= TIMEOUT_MAX:
        parser.error(f"--timeout must be 1..{TIMEOUT_MAX}")
    native = NativeVerification()
    previous = {sig: signal.signal(sig, native.cancel) for sig in (signal.SIGTERM, signal.SIGINT)}
    try:
        out = gate(args, native)
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    print(json.dumps(out, ensure_ascii=False) if args.json else render(out))
    step_summary(out)
    return 0 if out["result"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
