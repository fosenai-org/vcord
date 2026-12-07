#!/usr/bin/env python3
"""One release reception through the production bootstrap and installed MCP.

Uses disposable HOME/state and the existing workflow/consumer helpers. No
models, existing host replay, global installation, or simulated ARM success.
"""
import argparse
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import sys
import tarfile
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("workflow_acceptance", Path(__file__).with_name("workflow-required-verifications.py"))
base = importlib.util.module_from_spec(spec)
spec.loader.exec_module(base)


def inventory(root):
    return {str(p.relative_to(root)): ("link:" + os.readlink(p) if p.is_symlink() else base.sha(p))
            for p in sorted(root.rglob("*")) if p.is_file() or p.is_symlink()}


def main(args):
    release = args.release.resolve(strict=True)
    a = base.Acceptance(SimpleNamespace(pack=release, out=args.out))
    entry = a.box / "received-install.sh"
    shutil.copy2(release / "install.sh", entry)  # No adjacent pack: exercise download.
    a.env["CORD_PLG_RELEASE_BASE"] = release.as_uri()
    archive, = release.glob("*.tar.gz")
    name = archive.name[:-7]
    with tarfile.open(archive) as stream:
        try:
            manifest = json.load(stream.extractfile(name + "/release.json"))
        except KeyError:
            manifest = None  # Existing Linux release naming remains supported.
    fields = dict(objective="Deliver the declared local result",
                  constraints=["Preserve the recorded input"],
                  unresolved=["Check the delivered answer"],
                  next="Verify and export this same task")

    def boot():
        return a.run(["sh", entry, args.tag, "--prefix", a.prefix, "--verbose"], timeout=180)

    def state():
        return {"home": inventory(a.home), "prefix": inventory(a.prefix)}

    # Detection controls exercise the real shell entry, but do NOT count as
    # running either binary on Apple Silicon. Empty mirror stops before install.
    mock = a.box / "detection-bin"; mock.mkdir()
    empty = a.box / "empty-mirror"; empty.mkdir()
    saved_path, saved_base = a.env["PATH"], a.env["CORD_PLG_RELEASE_BASE"]
    for label, machine, translated, hardware, want in (
        ("intel", "x86_64", "0", "0", "x86_64"),
        ("arm", "arm64", "0", "1", "arm64"),
        ("rosetta", "x86_64", "1", "1", "arm64"),
        ("hardware-arm", "x86_64", "0", "1", "arm64"),
    ):
        (mock / "uname").write_text('#!/bin/sh\ncase "$1" in -s) echo Darwin;; -m) echo '+machine+';; esac\n')
        (mock / "sysctl").write_text('#!/bin/sh\ncase "$2" in sysctl.proc_translated) echo '+translated+';; hw.optional.arm64) echo '+hardware+';; esac\n')
        for p in mock.iterdir(): p.chmod(0o755)
        a.env.update(PATH=str(mock)+":"+saved_path, CORD_PLG_RELEASE_BASE=empty.as_uri())
        result = boot()
        a.check("mechanical_detection_"+label, result.returncode != 0 and
                "selected macos-"+want in result.stdout and not a.prefix.exists())
    a.env.update(PATH=saved_path, CORD_PLG_RELEASE_BASE=saved_base)

    installed = boot()
    a.check("unified_entry_installs", installed.returncode == 0 and "ready: pass" in installed.stdout)
    if manifest:
        actual = "macos-"+platform.machine()
        a.check("actual_platform_and_pair", manifest["platform"] == actual and all(
            base.sha(a.prefix/"bin"/n) == manifest["files"]["bin/"+n]
            for n in ("cord-plg-native", "cord-plg-bootstrap")))
    rc, doctor = a.call(["doctor", "--prefix", str(a.prefix)])
    a.check("installed_doctor", rc == 0 and doctor.get("result") == "pass", doctor)

    a.git("init", "-q")
    a.git("config", "user.name", "Release acceptance")
    a.git("config", "user.email", "release@example.invalid")
    a.git("config", "commit.gpgsign", "false")
    (a.work/"answer.txt").write_text("ready\n")
    (a.work/".cord/verify.json").write_text(json.dumps({"commands":{"overall":"test \"$(cat answer.txt)\" = ready"}})+"\n")
    a.git("add", "."); a.git("commit", "-qm", "declared release check")
    started, error, _ = a.mcp("memory_start", new_task=True)
    a.check("actual_mcp_new_connection", not error and bool(started.get("work_id")))
    task = started["work_id"]
    a.save(task, workflow_spec="verified-task/v0", phase="work")
    saved, error, _ = a.mcp("memory_save", work_id=task, fields=fields)
    a.check("mcp_save_four_nonempty_fields", not error and saved.get("result") == "pass")
    resumed, error, reply = a.mcp("memory_start", work_id=task)
    text = json.dumps(reply, ensure_ascii=False)
    values = [v if isinstance(v, str) else v[0] for v in fields.values()]
    recovered = sum(v in text for v in values)
    a.check("new_connection_recovers_4_of_4", not error and recovered == 4 and
            resumed["continuation"]["capsule_sha256"] == saved["capsule_sha256"])
    live_before = state()

    # Three independent acquisition failures must preserve an ALREADY working
    # installation and real task state, not just leave an empty prefix empty.
    negatives = a.box/"negative-mirrors"; negatives.mkdir()
    for failure in ("download", "digest", *(["architecture"] if manifest else [])):
        mirror = negatives/failure; mirror.mkdir()
        if failure != "download":
            shutil.copy2(archive, mirror/archive.name)
            shutil.copy2(release/(archive.name+".sha256"), mirror/(archive.name+".sha256"))
        if failure == "digest":
            (mirror/(archive.name+".sha256")).write_text("0"*64+"  "+archive.name+"\n")
        if failure == "architecture":
            with tarfile.open(archive) as src:
                members = src.getmembers()
                data = {m.name:src.extractfile(m).read() for m in members if m.isfile()}
            key = name+"/bin/cord-plg-bootstrap"
            raw = bytearray(data[key])
            current = struct.unpack_from("<I",raw,4)[0]
            struct.pack_into("<I", raw, 4, 0x0100000c if current == 0x01000007 else 0x01000007)
            data[key] = bytes(raw)
            data[key+".sha256"] = (hashlib.sha256(raw).hexdigest()+"\n").encode()
            changed = json.loads(data[name+"/release.json"])
            for k in (key, key+".sha256"):
                changed["files"][k[len(name)+1:]] = "sha256:"+hashlib.sha256(data[k]).hexdigest()
            data[name+"/release.json"] = (json.dumps(changed)+"\n").encode()
            with tarfile.open(mirror/archive.name, "w:gz") as dst:
                for m in members:
                    if m.isfile(): m.size=len(data[m.name])
                    dst.addfile(m, io.BytesIO(data[m.name]) if m.isfile() else None)
            (mirror/(archive.name+".sha256")).write_text(
                hashlib.sha256((mirror/archive.name).read_bytes()).hexdigest()+"  "+archive.name+"\n")
        a.env["CORD_PLG_RELEASE_BASE"] = mirror.as_uri()
        result = boot()
        message = {"download":"", "digest":"digest mismatch", "architecture":"architecture mismatch"}[failure]
        a.check("negative_"+failure, result.returncode != 0 and message in result.stderr and state() == live_before)
    a.env["CORD_PLG_RELEASE_BASE"] = saved_base

    receipt = a.receipt(task, id="overall")
    a.check("declared_verification", receipt["exit_code"] == 0)
    finished, error, _ = a.mcp("memory_save", work_id=task, phase="finish",
        unresolved_done=[{"index":0,"evidence":{"locator":"answer.txt","sha256":base.sha(a.work/"answer.txt")}}],
        stage_note="Delivered the verified local result")
    a.check("native_declared_completion", not error and finished.get("workflow",{}).get("terminal") is True, finished)
    closed, error, _ = a.mcp("memory_start", work_id=task)
    a.check("current_completion_eligible", not error and closed.get("mode") == "closed" and
            closed["workflow"]["current_completion"]["eligible"] is True)
    export = a.box/"export.jsonl"
    rc, result = a.call(["memory","export","--experience","--with-text",str(export)], wid=task)
    a.check("native_export", rc == 0 and export.is_file(), result)
    moved = a.box/"independent"; moved.mkdir()
    shutil.copy2(export, moved/"task.jsonl")
    originals = a.box/"originals"; originals.mkdir()
    before = {str(p):inventory(p) if p.is_dir() else base.sha(p) for p in (a.prefix,a.work,export)}
    for p in (a.prefix,a.work,export): p.rename(originals/p.name)
    try:
        consumed = a.run([sys.executable,"-B",ROOT/"tests/bench/consume.py",moved/"task.jsonl"], cwd=moved)
        result = json.loads(consumed.stdout)
        a.check("independent_consumption", consumed.returncode == 0 and
                len(result["tasks"]) == 1 and result["tasks"][0]["work_id"] == task)
    finally:
        for p in (a.prefix,a.work,export): (originals/p.name).rename(p)
    a.check("export_originals_unchanged", before == {
        str(p):inventory(p) if p.is_dir() else base.sha(p) for p in (a.prefix,a.work,export)})

    # Existing owned upgrade and uninstall implementations are unchanged.
    states = ["workspace-checkpoints","sessions","ledger","hook-state","workspaces"]
    before = {n:inventory(a.prefix/n) for n in states}
    upgraded = boot()
    a.check("owned_upgrade_preserves_state", upgraded.returncode == 0 and
            before == {n:inventory(a.prefix/n) for n in states})
    backup = a.box/"backup-outside-prefix"; backup.mkdir()
    for p in (a.home,a.prefix): shutil.copytree(p,backup/p.name,symlinks=True)
    before = state()
    removed = a.run([a.cli,"uninstall","--prefix",a.prefix,"--verbose"])
    a.check("uninstall_owned_only", removed.returncode == 0 and not a.prefix.exists()
            and not (a.home/".local/bin/cord-plg").is_symlink())
    a.home.rename(a.box/"after-uninstall-home")
    for p in (a.home,a.prefix): shutil.copytree(backup/p.name,p,symlinks=True)
    a.check("backup_restore_exact", state() == before)
    restored, error, _ = a.mcp("memory_start", work_id=task)
    a.check("restored_task_same", not error and restored.get("mode") == "closed"
            and restored.get("work_id") == task)
    report = {"result":"pass","platform":platform.platform(),"machine":platform.machine(),
              "manifest":manifest,"recovered_fields":recovered,"work_id":task,
              "native_sha256":base.sha(a.prefix/"bin/cord-plg-native"),
              "bootstrap_sha256":base.sha(a.prefix/"bin/cord-plg-bootstrap"),
              "checks":a.checks,"model_calls":0,"existing_host_replays":0,
              "host_scope":"Real installed MCP protocol connections; not a Codex/Claude UI session or model experiment."}
    (a.box/"report.json").write_text(json.dumps(report,indent=2)+"\n")
    print("release reception pass; recovered_fields=4; model_calls=0")


if __name__ == "__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--release",type=Path,required=True)
    parser.add_argument("--tag",required=True)
    parser.add_argument("--out",type=Path,required=True)
    main(parser.parse_args())
