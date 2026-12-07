#!/bin/sh
# W1: an MCP connection that outlived an upgrade of its installation refuses
# every tool call before anything runs or is written, names both generations
# and asks for a reconnect; a rollback to the same bytes or a reinstall of the
# same pack stays compatible; a missing or unreadable manifest is unverifiable;
# a change that lands while a call runs keeps the native result, withdraws the
# in-process report and names the change; a new connection on the upgraded
# installation works. The upgrade here is real for the bootstrap: the native
# file is replaced by a wrapper (new bytes, new sidecar, new manifest digest).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${MCP_UPGRADE_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/mcp-upgrade-guard.XXXXXX")}
[ -n "${MCP_UPGRADE_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
mkdir -p "$BOX"
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; WORK="$BOX/work"
mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=w1\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
[ -f "$PREFIX/bin/cord-plg-native" ] || { echo "not_run: this suite needs the native pair (PLG_TEST_NATIVE_DIR)"; exit 0; }
CLI="$PREFIX/bin/cord-plg"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base

ok=0; bad=0
check() { name=$1; shift; if "$@" >/dev/null 2>&1; then ok=$((ok+1)); printf 'ok %s\n' "$name"; else bad=$((bad+1)); printf 'not ok %s\n' "$name" >&2; fi; }

python3 - "$CLI" "$PREFIX" "$WORK" "$BOX/log.json" <<'PY'
import hashlib, json, os, shutil, stat, subprocess, sys, shlex, time
cli, prefix, ws, out = sys.argv[1:]
env = dict(os.environ); env["CORD_PLG_MCP_TOOLS"] = "core"
# D2: this suite judges the one-process server and its fallback B; the
# forwarding layer (default) is judged by mcp-forward.sh.
env["CORD_PLG_MCP_MODE"] = "inprocess"
# The default assertions exercise full prose; compact cases opt in explicitly.
# Do not inherit the invoking MCP host's projection mode into this fixture.
env["CORD_PLG_MCP_DETAIL"] = "full"
bin_dir = os.path.join(prefix, "bin"); native = os.path.join(bin_dir, "cord-plg-native")
manifest = os.path.join(prefix, "manifest.json")
checkpoints = os.path.join(prefix, "workspace-checkpoints")
def capsules(): return len([d for d in os.listdir(checkpoints) if os.path.isfile(os.path.join(d and checkpoints, d, "capsule.json"))]) if os.path.isdir(checkpoints) else 0
def digest(p): return hashlib.sha256(open(p, "rb").read()).hexdigest()
def replace(path, data):
    tmp = path + ".new"
    with open(tmp, "wb") as f:
        f.write(data)
    os.chmod(tmp, 0o755)
    os.replace(tmp, path)
def set_manifest(**fields):
    m = json.load(open(manifest)); m.update(fields); json.dump(m, open(manifest, "w"))
original = {"native": open(native, "rb").read(), "sidecar": open(native + ".sha256", "rb").read(), "manifest": open(manifest, "rb").read()}

def upgrade():
    """Replace the native by a wrapper that execs the original bytes: new file, new sidecar, new manifest digest."""
    real = native + ".real"
    if not os.path.exists(real):
        shutil.copy2(native, real)
    # The server process is executing this file: never open it for writing
    # (Linux: ETXTBSY). Install the new bytes beside it and rename over it, as
    # an installer does.
    replace(native, ('#!/bin/sh\nexec "%s" "$@"\n' % real).encode())
    d = digest(native); open(native + ".sha256", "w").write(d + "\n"); set_manifest(native_hotpath_sha256=d, install_id="w1-upgraded")
    return d
def rollback():
    replace(native, original["native"])
    open(native + ".sha256", "wb").write(original["sidecar"]); open(manifest, "wb").write(original["manifest"])

class Conn:
    def __init__(self, extra_env=None, argv=None, client=None):
        e = dict(env); e.update(extra_env or {})
        self.p = subprocess.Popen(argv or [cli, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=ws, env=e)
        self.i = 0
        # Synthetic protocol fixture for the exact observed compatibility pair;
        # this does not itself prove the desktop host's restart behavior.
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client if client is not None else {"name": "claude-code", "version": "2.1.309"}})
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n"); self.p.stdin.flush()
    def rpc(self, method, params):
        self.i += 1
        try:
            self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.i, "method": method, "params": params}) + "\n"); self.p.stdin.flush()
        except BrokenPipeError:
            return {"dead": True}
        line = self.p.stdout.readline()
        reply = json.loads(line) if line else {"dead": True}
        with open(out + ".calls.jsonl", "a") as f:
            f.write(json.dumps({"method":method,"params":params,"reply":reply}) + "\n")
        return reply
    def call(self, name, args): return self.rpc("tools/call", {"name": name, "arguments": args}).get("result", {})
    def close(self):
        try:
            self.p.stdin.close()
        except BrokenPipeError:
            pass
        self.p.wait(timeout=60); return self.p.stderr.read()
    def exited(self):
        """The server ended the session by itself (exit status), or None."""
        try:
            return self.p.wait(timeout=30)
        except subprocess.TimeoutExpired:
            return None

log = {}
metadata = Conn(client={"name":"wire-host","version":"1.2.3","ignored":"not retained"})
metadata.rpc("initialize", {"clientInfo":{"name":"replacement","version":"2"}})
malformed = Conn(client={"name":"wire-host","version":123})
missing = Conn(client={})
A = Conn()
# A refused upgrade closes its connection, so each refused call kind has its own.
A2 = Conn(); A3 = Conn()
# R sits idle through the upgrade and is only used after the rollback.
R = Conn()
# F1: initialized but idle connections (no tool call before the upgrade), one
# full and one compact (CORD_PLG_MCP_DETAIL, the host registration).
D = Conn(); D2 = Conn(); D3 = Conn()
E = Conn({"CORD_PLG_MCP_DETAIL": "compact"})
log["a_start"] = A.call("memory_start", {"workspace": ws})
log["a_save"] = A.call("memory_save", {"workspace": ws, "stage_note": "before upgrade", "next": "n1"})
n0 = capsules()
original_sha = json.load(open(manifest))["native_hotpath_sha256"]
new_sha = upgrade()
log["first_client_preserved"] = metadata.call("memory_start", {"workspace":ws})
log["malformed_client"] = malformed.call("memory_start", {"workspace":ws})
log["missing_client"] = missing.call("memory_start", {"workspace":ws})
metadata.close(); malformed.close(); missing.close()
log["a_save_after_upgrade"] = A.call("memory_save", {"workspace": ws, "stage_note": "must not land", "next": "n2"})
# W1: the refusal is answered, then the old server exits by itself; nothing
# else is answered on that connection.
log["a_exit"] = A.exited()
log["a_after_close"] = A.rpc("tools/call", {"name": "memory_start", "arguments": {"workspace": ws}})
log["a_closed_stderr"] = A.close()
log["a_start_after_upgrade"] = A2.call("memory_start", {"workspace": ws})
log["a_verify_after_upgrade"] = A3.call("verify", {"workspace": ws, "command": "true"})
log["a23_exit"] = [A2.exited(), A3.exited()]
log["d_save_idle"] = D.call("memory_save", {"workspace": ws, "stage_note": "idle must not land", "next": "n2"})
log["d_start_idle"] = D2.call("memory_start", {"workspace": ws})
log["d_verify_idle"] = D3.call("verify", {"workspace": ws, "command": "true"})
log["e_save_idle_compact"] = E.call("memory_save", {"workspace": ws, "stage_note": "idle compact must not land", "next": "n2"})
# G1: a native loaded as the original generation (the bootstrap handed it that
# digest) that only reaches serve() after the disk was switched to the new one.
# Deterministic stand-in for the scheduling window: the original bytes are
# started directly with the bootstrap's handoff variable set to their digest.
direct = [native + ".real", "--prefix", prefix, "--cli", cli, "mcp"]
G = Conn({"CORD_PLG_BOOT_NATIVE_SHA256": original_sha}, argv=direct)
log["g_save_loaded_old"] = G.call("memory_save", {"workspace": ws, "stage_note": "loaded old must not land", "next": "n2"})
log["g_stderr"] = G.close()
G2 = Conn({"CORD_PLG_BOOT_NATIVE_SHA256": original_sha}, argv=direct)
log["g_start_loaded_old"] = G2.call("memory_start", {"workspace": ws})
G2.close()
# the same old bytes started without the bootstrap: their own digest is the identity
H = Conn(argv=direct)
log["h_save_self_digest"] = H.call("memory_save", {"workspace": ws, "stage_note": "self digest must not land", "next": "n2"})
log["h_stderr"] = H.close()
# a handoff that is not a digest: unverifiable, the manifest does not stand in
I = Conn({"CORD_PLG_BOOT_NATIVE_SHA256": "not-a-digest"}, argv=direct)
log["i_save_bad_handoff"] = I.call("memory_save", {"workspace": ws, "stage_note": "bad handoff must not land", "next": "n2"})
log["i_stderr"] = I.close()
log["capsules_unchanged"] = capsules() == n0
log["e_exit"] = E.exited()
log["d_stderr"] = D.close() + D2.close() + D3.close() + E.close() + A2.close() + A3.close()
log["new_sha"] = new_sha; log["original_sha"] = original_sha
# a new connection on the upgraded installation works, and the bootstrap's
# handoff overrides whatever digest the caller's environment carried
C = Conn({"CORD_PLG_BOOT_NATIVE_SHA256": "f" * 64})
log["c_start"] = C.call("memory_start", {"workspace": ws})
log["c_save"] = C.call("memory_save", {"workspace": ws, "stage_note": "after upgrade", "next": "n3"})
log["c_stderr"] = C.close()
# rollback to the original bytes: the old connection is compatible again
rollback()
log["a_save_after_rollback"] = R.call("memory_save", {"workspace": ws, "stage_note": "after rollback", "next": "n4"})
# reinstall of the same pack (same digest, new install id): compatible
set_manifest(install_id="w1-reinstalled")
log["a_save_after_reinstall"] = R.call("memory_save", {"workspace": ws, "stage_note": "after reinstall", "next": "n5"})
# manifest unreadable: unverifiable
saved = open(manifest, "rb").read(); open(manifest, "w").write("not json")
log["a_save_unverifiable"] = R.call("memory_save", {"workspace": ws, "stage_note": "must not land", "next": "n6"})
# F3: a manifest that parses but names no valid digest is unverifiable too
for name, body in (("empty", "{}"), ("wrong_type", '{"native_hotpath_sha256": 12}'), ("bad_hex", '{"native_hotpath_sha256": "abc"}')):
    open(manifest, "w").write(body)
    log["a_save_manifest_" + name] = R.call("memory_save", {"workspace": ws, "stage_note": "must not land", "next": "n6"})
os.remove(manifest)  # an owned prefix without a manifest is not a source install
log["a_save_manifest_missing"] = R.call("memory_save", {"workspace": ws, "stage_note": "must not land", "next": "n6"})
open(manifest, "wb").write(saved)
log["capsules_unchanged_after_unverifiable"] = capsules() == n0 + 3  # c_save, after-rollback and after-reinstall landed; nothing since
log["a_stderr"] = R.close() + log["a_closed_stderr"]
# verify runs in-process: the race is the verified command changing the manifest
# a distinct command per connection: an identical command would be reused as evidence, not run
def race_cmd(tag): return "python3 -c \"import json;p=%r;m=json.load(open(p));m['native_hotpath_sha256']='f'*64;m['install_id']=%r;json.dump(m,open(p,'w'))\"" % (manifest, "raced-verify-" + tag)
V = Conn()
log["v_verify_raced"] = V.call("verify", {"workspace": ws, "command": race_cmd("full")})
log["v_next"] = V.call("memory_save", {"workspace": ws, "stage_note": "after verify race", "next": "n9"})
log["v_stderr"] = V.close()
open(manifest, "wb").write(saved)
# a change that lands while a call runs: wrapper runs the real native, then upgrades
racer = os.path.join(prefix, "racer.sh")
with open(racer, "w") as f:
    f.write('#!/bin/sh\n"%s" "$@"; code=$?\npython3 - "%s" "%s" <<\'PY2\'\nimport sys,json,hashlib\nmanifest,native=sys.argv[1:]\nm=json.load(open(manifest)); m["native_hotpath_sha256"]="f"*64; m["install_id"]="raced"; json.dump(m,open(manifest,"w"))\nPY2\nexit $code\n' % (native, manifest, native))
os.chmod(racer, 0o755)
B = Conn({"CORD_PLG_MCP_NATIVE": racer})
log["b_start"] = B.call("memory_start", {"workspace": ws})
open(manifest, "wb").write(saved)  # the start already raced; reset so the save's own race is observed
B2 = Conn({"CORD_PLG_MCP_NATIVE": racer})
log["b2_save"] = B2.call("memory_save", {"workspace": ws, "stage_note": "raced", "next": "n7"})
log["b2_next"] = B2.call("memory_save", {"workspace": ws, "stage_note": "after race", "next": "n8"})
log["b2_exit_after_refusal"] = B2.exited()
log["b_stderr"] = B.close() + B2.close()
open(manifest, "wb").write(saved)
# F2: the same three races through the compact (host) projection
compact = {"CORD_PLG_MCP_DETAIL": "compact"}
K = Conn({**compact, "CORD_PLG_MCP_NATIVE": racer})
log["k_start"] = K.call("memory_start", {"workspace": ws})
open(manifest, "wb").write(saved)
K2 = Conn({**compact, "CORD_PLG_MCP_NATIVE": racer})
log["k2_save"] = K2.call("memory_save", {"workspace": ws, "stage_note": "raced compact", "next": "n10"})
log["k2_next"] = K2.call("memory_save", {"workspace": ws, "stage_note": "after compact race", "next": "n11"})
open(manifest, "wb").write(saved)
K3 = Conn(compact)
log["k3_verify"] = K3.call("verify", {"workspace": ws, "command": race_cmd("compact")})
log["k3_next"] = K3.call("memory_save", {"workspace": ws, "stage_note": "after compact verify race", "next": "n12"})
log["k_stderr"] = K.close() + K2.close() + K3.close()
open(manifest, "wb").write(saved)

# F1/F2: bound connections may not exit on a context-free replay. Carry the
# exact task selection into the reconnect request, then revalidate it in the
# fresh process. Run both wire projections, including verify attribution.
def sc(reply): return reply.get("structuredContent", {})
def succeeded(reply): return not reply.get("isError") and sc(reply).get("result") in ("pass", "ready")
def snapshot(reply):
    sha = sc(reply).get("capsule_sha256") or sc(reply).get("task", {}).get("capsule_sha256")
    return json.load(open(os.path.join(checkpoints, sha.split(":")[-1], "capsule.json")))
for mode in ("full", "compact"):
    rollback()
    opts = {"CORD_PLG_MCP_DETAIL": mode}
    a = Conn(opts)
    task = sc(a.call("memory_start", {"workspace":ws, "new_task":True}))["work_id"]
    first = a.call("memory_save", {"workspace":ws, "fields":{"objective":"explicit " + mode}, "stage_note":"before"})
    b = Conn(opts)
    default_before = b.call("memory_start", {"workspace":ws})
    default_digest = sc(default_before).get("capsule_sha256") or sc(default_before)["task"]["capsule_sha256"]
    default_id = sc(default_before)["task_context"]["work_id"]
    n = capsules()
    upgrade()
    replies = []
    marker = os.path.join(ws, "must-not-run-" + mode)
    for tool, arguments in (
        ("memory_save", {"workspace":ws, "stage_note":"blind replay"}),
        ("verify", {"workspace":ws, "command":"touch " + marker}),
        ("memory_start", {"workspace":ws}),
        ("memory_save", {"workspace":ws, "stage_note":"blind replay again"}),
    ):
        replies.append(a.call(tool, arguments))
    recovery = sc(replies[0])["recovery"]
    selection = recovery["next_call"]["arguments"]
    log[mode + "_bound_blind_replay_refused"] = all(x.get("isError") and sc(x).get("connection") == "open" for x in replies) and a.p.poll() is None and capsules() == n and not os.path.exists(marker)
    log[mode + "_recovery_complete"] = all(sc(x).get("human_action_required") is False and sc(x).get("recovery") == recovery and sc(x).get("next") == "memory_start" and task in x["content"][0]["text"] and "reconnect the MCP server" in x["content"][0]["text"] for x in replies)
    wrong = a.call("memory_start", {"workspace":ws,"work_id":default_id})
    preview = a.call("memory_start", {**selection, "history":{"kind":"all"}})
    log[mode + "_wrong_selection_does_not_close"] = sc(wrong).get("connection") == "open" and sc(preview).get("connection") == "open" and a.p.poll() is None
    other = b.call("memory_save", {"workspace":ws,"stage_note":"default blind replay"})
    other_selection = sc(other)["recovery"]["next_call"]["arguments"]
    log[mode + "_connections_keep_distinct_tasks"] = selection == {"workspace":ws,"work_id":task} and other_selection == {"workspace":ws,"work_id":default_id} and task != default_id
    acknowledged = a.call(recovery["next_call"]["name"], selection)
    acknowledged_default = b.call("memory_start", other_selection)
    log[mode + "_selection_ack_closes_without_write"] = sc(acknowledged).get("connection") == "closing" and sc(acknowledged_default).get("connection") == "closing" and a.exited() == 0 and b.exited() == 0 and capsules() == n
    a.close(); b.close()
    a = Conn(opts)
    restored = a.call("memory_start", selection)
    saved = a.call("memory_save", {"workspace":ws,"stage_note":"after restart " + mode})
    verified = a.call("verify", {"workspace":ws,"command":"printf restored-" + mode})
    log[mode + "_restored_explicit_save"] = succeeded(restored) and succeeded(saved) and snapshot(saved)["fields"]["objective"]["value"] == "explicit " + mode
    log[mode + "_restored_verify_attribution"] = succeeded(verified) and sc(verified).get("task_context",{}).get("work_id") == task and sc(verified).get("recording",{}).get("work_id") == task
    # Check the durable verify event too, not only the adapter projection.
    records = []
    for directory, _, names in os.walk(os.path.join(prefix,"sessions")):
        if "events.jsonl" in names:
            records.extend(json.loads(line) for line in open(os.path.join(directory,"events.jsonl")) if line.strip())
    log[mode + "_restored_verify_event"] = any(e.get("work_id") == task and "restored-" + mode in json.dumps(e) for e in records)
    a.close()
    b = Conn(opts)
    current = b.call("memory_start", other_selection)
    current_digest = sc(current).get("capsule_sha256") or sc(current).get("task",{}).get("capsule_sha256")
    log[mode + "_default_unchanged_by_explicit_recovery"] = succeeded(current) and current_digest == default_digest
    # Default canonical id must be resolved by TaskContext, never used as an
    # explicit storage selector. A normal save after restoration must work.
    saved_default = b.call("memory_save", {"workspace":ws,"stage_note":"default restored " + mode})
    log[mode + "_default_recovery_saves"] = succeeded(saved_default) and sc(saved_default).get("task_context",{}).get("work_id") == default_id
    b.close()
    # A different default generation may appear while the old process waits.
    rollback()
    old = Conn(opts); old.call("memory_start", other_selection)
    upgrade()
    refusal = old.call("verify", {"workspace":ws,"command":"touch " + marker})
    stale_selection = sc(refusal)["recovery"]["next_call"]["arguments"]
    fresh = Conn(opts)
    fresh.call("memory_start", {"workspace":ws,"fresh":True})
    fresh_saved = fresh.call("memory_save", {"workspace":ws,"fields":{"objective":"replacement default " + mode},"stage_note":"replacement"})
    fresh.close()
    old.call("memory_start", stale_selection); old.exited(); old.close()
    recovered = Conn(opts)
    n = capsules()
    stale = recovered.call("memory_start", stale_selection)
    log[mode + "_changed_default_recovery_refused"] = succeeded(fresh_saved) and stale.get("isError") is True and capsules() == n and not os.path.exists(marker)
    recovered.close()
    # A vanished location is not a license to select the current default.
    rollback()
    missing = Conn(opts); missing.call("memory_start", selection)
    upgrade()
    missing.call("memory_start", selection); missing.exited(); missing.close()
    # Launch while the path exists, then hide it before selection.
    recovered = Conn(opts)
    os.rename(ws, ws + ".away")
    try:
        n = capsules()
        absent = recovered.call("memory_start", selection)
        log[mode + "_missing_resource_recovery_refused"] = absent.get("isError") is True and capsules() == n
    finally:
        os.rename(ws + ".away", ws); recovered.close()
    # Remove only the explicit selection pointer in this isolated fixture.
    # The immutable task remains, but must not silently become the default.
    from pathlib import Path
    pointers = []
    candidates = list(Path(checkpoints).glob("selections/v1/*/active.json"))
    candidates += list(Path(checkpoints).glob("repo-selections/v1/*/*/active.json"))
    for pointer in candidates:
        value = json.load(open(pointer))
        sha = value.get("capsule_sha256", "")
        if sha:
            capsule = json.load(open(os.path.join(checkpoints,sha.split(":")[-1],"capsule.json")))
            if capsule.get("work_id") == task:
                pointers.append(pointer)
    assert len(pointers) == 1, pointers
    pointer = pointers[0]
    hidden = pointer.with_name("held.json")
    pointer.rename(hidden)
    missing_task = Conn(opts)
    try:
        n = capsules()
        absent_task = missing_task.call("memory_start", selection)
        log[mode + "_missing_task_recovery_refused"] = absent_task.get("isError") is True and capsules() == n
    finally:
        hidden.rename(pointer); missing_task.close()
    rollback()
    broken = Conn(opts); broken.p.stderr.close(); upgrade()
    reply = broken.call("memory_start", {"workspace":ws})
    log[mode + "_stderr_pipe_closes_cleanly"] = sc(reply).get("connection") == "closing" and broken.exited() == 0
    broken.p.stdin.close()
    rollback()
# B2: unknown identities retain diagnostics even after exact selection ack.
# These are protocol fixtures, not evidence that the named host was exercised.
for mode in ("full", "compact"):
    opts = {"CORD_PLG_MCP_DETAIL":mode}
    for label, client in (
        ("codex", {"name":"codex","version":"fixture"}),
        ("name_only", {"name":"claude-code"}),
        ("new_version", {"name":"claude-code","version":"2.1.310"}),
        ("other_name", {"name":"other","version":"2.1.309"}),
        ("malformed", {"name":"claude-code","version":123}),
        ("missing", {}),
    ):
        rollback()
        unbound = Conn(opts, client=client)
        bound = Conn(opts, client=client)
        selected = bound.call("memory_start", {"workspace":ws})
        selection = {"workspace":ws,"work_id":sc(selected)["task_context"]["work_id"]}
        # A second initialize cannot promote unknown to the verified pair.
        bound.rpc("initialize", {"clientInfo":{"name":"claude-code","version":"2.1.309"}})
        n = capsules()
        upgrade()
        first = unbound.call("memory_start", {"workspace":ws})
        denied = bound.call("memory_save", {"workspace":ws,"stage_note":"must not land"})
        ack = bound.call("memory_start", selection)
        # A live JSON-RPC ping proves the connection was retained; no sleep.
        pings = [c.rpc("ping", {}) for c in (unbound,bound)]
        log[mode+"_"+label+"_manual_guarded"] = all(
            sc(r).get("connection")=="open" and sc(r).get("human_action_required") is True
            and sc(r).get("next")=="reconnect_mcp" and sc(r).get("host_recovery")=="manual_reconnect"
            and sc(r).get("reason_class")=="installation_upgraded"
            and "Do not repeatedly retry here" in r["content"][0]["text"]
            for r in (first,denied,ack)) and all(r.get("result")=={} for r in pings)
        log[mode+"_"+label+"_selection_and_writes_preserved"] = (
            sc(ack).get("recovery",{}).get("next_call",{}).get("arguments")==selection and capsules()==n)
        unbound.close();bound.close()
        restored=Conn(opts,client=client)
        ready=restored.call("memory_start",selection)
        saved=restored.call("memory_save",{"workspace":ws,"stage_note":"manual recovery " + label})
        log[mode+"_"+label+"_manual_restored_same_task"] = (
            succeeded(ready) and succeeded(saved) and sc(saved)["task_context"]["work_id"]==selection["work_id"])
        restored.close()
    rollback()
    conn=Conn(opts,client={"name":"codex","version":"fixture"})
    selected=conn.call("memory_start",{"workspace":ws})
    selection={"workspace":ws,"work_id":sc(selected)["task_context"]["work_id"]}
    stem=os.path.join(prefix,"worker-"+mode)
    script,gate,ready,runs=[stem+x for x in (".py",".release",".ready",".runs")]
    with open(script,"w") as f:
        f.write("import pathlib,time\n"+
            "with open(%r,'a') as f: f.write('run\\n')\n" % runs+
            "pathlib.Path(%r).touch()\n" % ready+
            "while not pathlib.Path(%r).exists(): time.sleep(.02)\n" % gate)
    submitted=conn.call("verify",{"workspace":ws,"operation":"submit","request_id":"upgrade-"+mode,
        "command":shlex.join([sys.executable,script]),"timeout_s":120})
    handle=sc(submitted)["continuation"]["next_call"]
    deadline=time.monotonic()+60
    while not os.path.exists(ready) and time.monotonic()<deadline: time.sleep(.05)
    assert os.path.exists(ready),submitted
    upgrade()
    refused=conn.call("verify",handle)
    log[mode+"_pending_query_preserves_request"]=(
        sc(refused).get("connection")=="open" and sc(refused)["recovery"]["next_call"]["arguments"]==selection)
    conn.close()
    conn=Conn(opts,client={"name":"codex","version":"fixture"})
    assert succeeded(conn.call("memory_start",selection))
    pending=conn.call("verify",handle)
    if mode=="compact": conn.call("verify",{**handle,"operation":"cancel"})
    else: open(gate,"w").close()
    deadline=time.monotonic()+60
    while time.monotonic()<deadline:
        done=conn.call("verify",handle)
        if sc(done).get("continuation",{}).get("execution_complete"): break
        time.sleep(.05)
    log[mode+"_worker_survives_reconnect_once"]=(
        sc(pending).get("continuation",{}).get("execution_complete") is False
        and (sc(done).get("exit_code")==0 if mode=="full" else sc(done).get("cancelled") is True)
        and open(runs).read()=="run\n"
        and sc(done)["continuation"]["execution_id"]==sc(submitted)["continuation"]["execution_id"])
    conn.close()
    rollback()
json.dump(log, open(out, "w"), indent=1)
PY

J="$BOX/log.json"
jq_() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1]))
try:
    v=d
    for k in sys.argv[2].split("."): v=v[int(k)] if k.lstrip("-").isdigit() else v[k]
except Exception as e: print("MISSING"); sys.exit(0)
print(json.dumps(v))' "$J" "$1"; }
contains() { case "$1" in *"$2"*) return 0 ;; *) return 1 ;; esac; }
check guard_refuses_save_after_upgrade test "$(jq_ a_save_after_upgrade.structuredContent.reason_class)" = '"installation_upgraded"'
check guard_refuses_start_after_upgrade test "$(jq_ a_start_after_upgrade.structuredContent.reason_class)" = '"installation_upgraded"'
check guard_refuses_verify_after_upgrade test "$(jq_ a_verify_after_upgrade.structuredContent.reason_class)" = '"installation_upgraded"'
check refusal_is_error test "$(jq_ a_save_after_upgrade.isError)" = 'true'
check refusal_names_both_generations test "$(jq_ a_save_after_upgrade.structuredContent.installation.started.native_sha256)" = "\"$(jq_ original_sha | tr -d '"')\"" -a "$(jq_ a_save_after_upgrade.structuredContent.installation.now.native_sha256)" = "\"$(jq_ new_sha | tr -d '"')\""
check refusal_asks_reconnect test "$(jq_ a_save_after_upgrade.structuredContent.next)" = '"reconnect_mcp"'
# W1 follow-up: the old server answers the refusal, then exits by itself, so a
# host that restarts its server reaches the new version on the next call.
check refused_upgrade_closes_connection test "$(jq_ a_save_after_upgrade.structuredContent.connection)" = '"closing"' -a "$(jq_ a_exit)" = '0' -a "$(jq_ a_after_close.dead)" = 'true'
check refused_upgrade_asks_no_human test "$(jq_ a_save_after_upgrade.structuredContent.human_action_required)" = 'false'
check closing_server_says_why contains "$(jq_ a_closed_stderr)" "installation upgraded; exiting"
check every_refused_tool_closes test "$(jq_ a23_exit)" = '[0, 0]' -a "$(jq_ e_exit)" = '0'
check compact_refusal_says_closing test "$(jq_ e_save_idle_compact.structuredContent.connection)" = '"closing"'
check race_then_refusal_closes test "$(jq_ b2_exit_after_refusal)" = '0'
check unverifiable_keeps_connection_and_asks_human test "$(jq_ a_save_manifest_missing.structuredContent.human_action_required)" = 'true' -a "$(jq_ a_save_manifest_missing.structuredContent.connection)" = '"open"'
check nothing_written_by_refused_calls test "$(jq_ capsules_unchanged)" = 'true'
check new_connection_on_upgraded_install_starts test "$(jq_ c_start.structuredContent.result)" = '"ready"'
check new_connection_on_upgraded_install_saves test "$(jq_ c_save.structuredContent.result)" = '"pass"'
check rollback_to_same_bytes_is_compatible test "$(jq_ a_save_after_rollback.structuredContent.result)" = '"pass"'
check reinstall_same_pack_is_compatible test "$(jq_ a_save_after_reinstall.structuredContent.result)" = '"pass"'
check unreadable_manifest_is_unverifiable test "$(jq_ a_save_unverifiable.structuredContent.reason_class)" = '"installation_unverifiable"'
check raced_save_keeps_the_native_result test "$(jq_ b2_save.structuredContent.result)" = '"pass"' -a "$(jq_ b2_save.structuredContent.capsule_sha256)" != 'MISSING'
check raced_save_names_the_change test "$(jq_ b2_save.structuredContent.installation_changed_during_call.next)" = '"reconnect_mcp"'
check raced_save_withdraws_in_process_report test "$(jq_ b2_save.structuredContent.user_report.reason)" = '"installation_upgraded_during_call"' -a "$(jq_ b2_save.structuredContent.user_report.capsule_sha256)" = "$(jq_ b2_save.structuredContent.capsule_sha256)"
check call_after_race_is_refused test "$(jq_ b2_next.structuredContent.reason_class)" = '"installation_upgraded"'
check no_server_crash test -z "$(jq_ a_stderr | grep -i panic || true)"
# G1: the started generation is what the process is, not what the disk says at serve()
check loaded_old_generation_is_refused_after_swap test "$(jq_ g_save_loaded_old.structuredContent.reason_class)" = '"installation_upgraded"' -a "$(jq_ g_start_loaded_old.structuredContent.reason_class)" = '"installation_upgraded"'
check loaded_old_generation_names_itself_from_the_bootstrap test "$(jq_ g_save_loaded_old.structuredContent.installation.started.native_sha256)" = "$(jq_ original_sha)" -a "$(jq_ g_save_loaded_old.structuredContent.installation.started.source)" = '"bootstrap"' -a "$(jq_ g_save_loaded_old.structuredContent.installation.now.native_sha256)" = "$(jq_ new_sha)"
check loaded_old_generation_says_so_at_start contains "$(jq_ g_stderr)" "every tool call will ask for a reconnect"
check direct_start_binds_to_its_own_bytes test "$(jq_ h_save_self_digest.structuredContent.reason_class)" = '"installation_upgraded"' -a "$(jq_ h_save_self_digest.structuredContent.installation.started.source)" = '"self_digest"' -a "$(jq_ h_save_self_digest.structuredContent.installation.started.native_sha256)" = "$(jq_ original_sha)"
check invalid_handoff_is_unverifiable test "$(jq_ i_save_bad_handoff.structuredContent.reason_class)" = '"installation_unverifiable"'
check bootstrap_handoff_overrides_the_environment test "$(jq_ c_save.structuredContent.result)" = '"pass"'
check raced_save_next_is_the_reconnect test "$(jq_ b2_save.structuredContent.next)" = '"reconnect_mcp"'
NEW=$(jq_ new_sha | tr -d '"'); ORIG=$(jq_ original_sha | tr -d '"'); RACED=ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff
# F1: idle connections are bound to the generation they started under
check idle_connection_save_refused test "$(jq_ d_save_idle.structuredContent.reason_class)" = '"installation_upgraded"'
check idle_connection_start_refused test "$(jq_ d_start_idle.structuredContent.reason_class)" = '"installation_upgraded"'
check idle_connection_verify_refused test "$(jq_ d_verify_idle.structuredContent.reason_class)" = '"installation_upgraded"'
check compact_refusal_names_both_generations test "$(jq_ e_save_idle_compact.structuredContent.installation.started.native_sha256)" = "\"$ORIG\"" -a "$(jq_ e_save_idle_compact.structuredContent.installation.now.native_sha256)" = "\"$NEW\"" -a "$(jq_ e_save_idle_compact.structuredContent.next)" = '"reconnect_mcp"' -a "$(jq_ e_save_idle_compact.isError)" = 'true'
check compact_refusal_text_carries_both_generations contains "$(jq_ e_save_idle_compact.content.0.text)" "$NEW"
# F3: a manifest without a valid digest is unverifiable
check manifest_empty_object_is_unverifiable test "$(jq_ a_save_manifest_empty.structuredContent.reason_class)" = '"installation_unverifiable"'
check manifest_digest_wrong_type_is_unverifiable test "$(jq_ a_save_manifest_wrong_type.structuredContent.reason_class)" = '"installation_unverifiable"'
check manifest_digest_bad_format_is_unverifiable test "$(jq_ a_save_manifest_bad_hex.structuredContent.reason_class)" = '"installation_unverifiable"'
check owned_prefix_without_manifest_is_unverifiable test "$(jq_ a_save_manifest_missing.structuredContent.reason_class)" = '"installation_unverifiable"'
check nothing_written_by_unverifiable_calls test "$(jq_ capsules_unchanged_after_unverifiable)" = 'true'
# verify race (full): the check stands, the change is named, the next call is refused
check raced_verify_keeps_the_check test "$(jq_ v_verify_raced.structuredContent.result)" = '"pass"' -a "$(jq_ v_verify_raced.structuredContent.exit_code)" = '0'
check raced_verify_names_the_change test "$(jq_ v_verify_raced.structuredContent.installation_changed_during_call.now.native_sha256)" = "\"$RACED\"" -a "$(jq_ v_verify_raced.structuredContent.installation_changed_during_call.next)" = '"reconnect_mcp"'
check call_after_verify_race_is_refused test "$(jq_ v_next.structuredContent.reason_class)" = '"installation_upgraded"'
# F2: the compact projection keeps the installation state and makes the reconnect the next step
check compact_raced_start_names_the_change test "$(jq_ k_start.structuredContent.installation_changed_during_call.now.native_sha256)" = "\"$RACED\"" -a "$(jq_ k_start.structuredContent.next)" = '"reconnect_mcp"'
check compact_raced_save_keeps_the_native_result test "$(jq_ k2_save.structuredContent.result)" = '"pass"' -a "$(jq_ k2_save.structuredContent.capsule_sha256)" != 'MISSING'
check compact_raced_save_withdraws_report_and_reconnects test "$(jq_ k2_save.structuredContent.user_report.reason)" = '"installation_upgraded_during_call"' -a "$(jq_ k2_save.structuredContent.installation_changed_during_call.now.native_sha256)" = "\"$RACED\"" -a "$(jq_ k2_save.structuredContent.next)" = '"reconnect_mcp"'
check compact_raced_save_text_carries_the_change contains "$(jq_ k2_save.content.0.text)" "installation_changed_during_call"
check compact_raced_verify_names_the_change test "$(jq_ k3_verify.structuredContent.result)" = '"pass"' -a "$(jq_ k3_verify.structuredContent.installation_changed_during_call.next)" = '"reconnect_mcp"' -a "$(jq_ k3_verify.structuredContent.next)" = '"reconnect_mcp"'
check compact_call_after_race_is_refused_with_both_generations test "$(jq_ k2_next.structuredContent.reason_class)" = '"installation_upgraded"' -a "$(jq_ k2_next.structuredContent.installation.now.native_sha256)" = "\"$RACED\"" -a "$(jq_ k3_next.structuredContent.reason_class)" = '"installation_upgraded"'
check no_server_crash_in_races test -z "$(jq_ k_stderr | grep -i panic || true)" -a -z "$(jq_ v_stderr | grep -i panic || true)" -a -z "$(jq_ d_stderr | grep -i panic || true)"

check full_bound_blind_replay_refused test "$(jq_ full_bound_blind_replay_refused)" = true
check full_recovery_complete test "$(jq_ full_recovery_complete)" = true
check full_wrong_selection_does_not_close test "$(jq_ full_wrong_selection_does_not_close)" = true
check full_connections_keep_distinct_tasks test "$(jq_ full_connections_keep_distinct_tasks)" = true
check full_selection_ack_closes_without_write test "$(jq_ full_selection_ack_closes_without_write)" = true
check full_restored_explicit_save test "$(jq_ full_restored_explicit_save)" = true
check full_restored_verify_attribution test "$(jq_ full_restored_verify_attribution)" = true
check full_restored_verify_event test "$(jq_ full_restored_verify_event)" = true
check full_default_unchanged_by_explicit_recovery test "$(jq_ full_default_unchanged_by_explicit_recovery)" = true
check full_default_recovery_saves test "$(jq_ full_default_recovery_saves)" = true
check full_changed_default_recovery_refused test "$(jq_ full_changed_default_recovery_refused)" = true
check full_missing_resource_recovery_refused test "$(jq_ full_missing_resource_recovery_refused)" = true
check full_stderr_pipe_closes_cleanly test "$(jq_ full_stderr_pipe_closes_cleanly)" = true
check compact_bound_blind_replay_refused test "$(jq_ compact_bound_blind_replay_refused)" = true
check compact_recovery_complete test "$(jq_ compact_recovery_complete)" = true
check compact_wrong_selection_does_not_close test "$(jq_ compact_wrong_selection_does_not_close)" = true
check compact_connections_keep_distinct_tasks test "$(jq_ compact_connections_keep_distinct_tasks)" = true
check compact_selection_ack_closes_without_write test "$(jq_ compact_selection_ack_closes_without_write)" = true
check compact_restored_explicit_save test "$(jq_ compact_restored_explicit_save)" = true
check compact_restored_verify_attribution test "$(jq_ compact_restored_verify_attribution)" = true
check compact_restored_verify_event test "$(jq_ compact_restored_verify_event)" = true
check compact_default_unchanged_by_explicit_recovery test "$(jq_ compact_default_unchanged_by_explicit_recovery)" = true
check compact_default_recovery_saves test "$(jq_ compact_default_recovery_saves)" = true
check compact_changed_default_recovery_refused test "$(jq_ compact_changed_default_recovery_refused)" = true
check compact_missing_resource_recovery_refused test "$(jq_ compact_missing_resource_recovery_refused)" = true
check compact_stderr_pipe_closes_cleanly test "$(jq_ compact_stderr_pipe_closes_cleanly)" = true
check full_missing_task_recovery_refused test "$(jq_ full_missing_task_recovery_refused)" = true
check compact_missing_task_recovery_refused test "$(jq_ compact_missing_task_recovery_refused)" = true
check initialize_client_identity_is_bounded_and_first test "$(jq_ first_client_preserved.structuredContent.installation.client_info)" = '{"name": "wire-host", "version": "1.2.3"}'
check malformed_client_identity_is_unknown test "$(jq_ malformed_client.structuredContent.installation.client_info)" = 'null'
check missing_client_identity_is_unknown test "$(jq_ missing_client.structuredContent.installation.client_info)" = 'null'
check compact_keeps_client_identity test "$(jq_ e_save_idle_compact.structuredContent.installation.client_info)" = '{"name": "claude-code", "version": "2.1.309"}'
check race_keeps_client_identity test "$(jq_ k2_save.structuredContent.installation_changed_during_call.client_info)" = '{"name": "claude-code", "version": "2.1.309"}'
check refusal_text_keeps_client_identity contains "$(jq_ first_client_preserved.content.0.text)" 'wire-host'
check identity_diagnostic_preserves_start_text contains "$(jq_ b_start.content.0.text)" '# Cord task state (navigation)'
check identity_diagnostic_preserves_repair_text contains "$(jq_ a_save_unverifiable.content.0.text)" 'after the installation is repaired'
check full_codex_manual_guarded test "$(jq_ full_codex_manual_guarded)" = true
check full_codex_selection_and_writes_preserved test "$(jq_ full_codex_selection_and_writes_preserved)" = true
check full_codex_manual_restored_same_task test "$(jq_ full_codex_manual_restored_same_task)" = true
check full_name_only_manual_guarded test "$(jq_ full_name_only_manual_guarded)" = true
check full_name_only_selection_and_writes_preserved test "$(jq_ full_name_only_selection_and_writes_preserved)" = true
check full_name_only_manual_restored_same_task test "$(jq_ full_name_only_manual_restored_same_task)" = true
check full_new_version_manual_guarded test "$(jq_ full_new_version_manual_guarded)" = true
check full_new_version_selection_and_writes_preserved test "$(jq_ full_new_version_selection_and_writes_preserved)" = true
check full_new_version_manual_restored_same_task test "$(jq_ full_new_version_manual_restored_same_task)" = true
check full_other_name_manual_guarded test "$(jq_ full_other_name_manual_guarded)" = true
check full_other_name_selection_and_writes_preserved test "$(jq_ full_other_name_selection_and_writes_preserved)" = true
check full_other_name_manual_restored_same_task test "$(jq_ full_other_name_manual_restored_same_task)" = true
check full_malformed_manual_guarded test "$(jq_ full_malformed_manual_guarded)" = true
check full_malformed_selection_and_writes_preserved test "$(jq_ full_malformed_selection_and_writes_preserved)" = true
check full_malformed_manual_restored_same_task test "$(jq_ full_malformed_manual_restored_same_task)" = true
check full_missing_manual_guarded test "$(jq_ full_missing_manual_guarded)" = true
check full_missing_selection_and_writes_preserved test "$(jq_ full_missing_selection_and_writes_preserved)" = true
check full_missing_manual_restored_same_task test "$(jq_ full_missing_manual_restored_same_task)" = true
check full_pending_query_preserves_request test "$(jq_ full_pending_query_preserves_request)" = true
check full_worker_survives_reconnect_once test "$(jq_ full_worker_survives_reconnect_once)" = true
check compact_codex_manual_guarded test "$(jq_ compact_codex_manual_guarded)" = true
check compact_codex_selection_and_writes_preserved test "$(jq_ compact_codex_selection_and_writes_preserved)" = true
check compact_codex_manual_restored_same_task test "$(jq_ compact_codex_manual_restored_same_task)" = true
check compact_name_only_manual_guarded test "$(jq_ compact_name_only_manual_guarded)" = true
check compact_name_only_selection_and_writes_preserved test "$(jq_ compact_name_only_selection_and_writes_preserved)" = true
check compact_name_only_manual_restored_same_task test "$(jq_ compact_name_only_manual_restored_same_task)" = true
check compact_new_version_manual_guarded test "$(jq_ compact_new_version_manual_guarded)" = true
check compact_new_version_selection_and_writes_preserved test "$(jq_ compact_new_version_selection_and_writes_preserved)" = true
check compact_new_version_manual_restored_same_task test "$(jq_ compact_new_version_manual_restored_same_task)" = true
check compact_other_name_manual_guarded test "$(jq_ compact_other_name_manual_guarded)" = true
check compact_other_name_selection_and_writes_preserved test "$(jq_ compact_other_name_selection_and_writes_preserved)" = true
check compact_other_name_manual_restored_same_task test "$(jq_ compact_other_name_manual_restored_same_task)" = true
check compact_malformed_manual_guarded test "$(jq_ compact_malformed_manual_guarded)" = true
check compact_malformed_selection_and_writes_preserved test "$(jq_ compact_malformed_selection_and_writes_preserved)" = true
check compact_malformed_manual_restored_same_task test "$(jq_ compact_malformed_manual_restored_same_task)" = true
check compact_missing_manual_guarded test "$(jq_ compact_missing_manual_guarded)" = true
check compact_missing_selection_and_writes_preserved test "$(jq_ compact_missing_selection_and_writes_preserved)" = true
check compact_missing_manual_restored_same_task test "$(jq_ compact_missing_manual_restored_same_task)" = true
check compact_pending_query_preserves_request test "$(jq_ compact_pending_query_preserves_request)" = true
check compact_worker_survives_reconnect_once test "$(jq_ compact_worker_survives_reconnect_once)" = true
printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
