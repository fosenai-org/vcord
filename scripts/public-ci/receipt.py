"""Issue observations for the two-case public source smoke plan."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile


CASES = {
    "cli-version": (["--version"], 0, "cord-plg-native 0.1.0\n", ""),
    "cli-unknown-option": (["--r3-invalid-argument"], 2, "",
                           "unsupported native argument: --r3-invalid-argument\n"),
}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def plan():
    return [{"case": name, "argv": args, "exit": code, "stdout": out, "stderr": err}
            for name, (args, code, out, err) in CASES.items()]


def source(revision, dest):
    """Repack listed Git files with fixed tar metadata across producer and receiver."""
    paths = subprocess.check_output(
        ["git", "show", revision + ":docs/public-source-files.txt"], text=True
    ).splitlines()
    if not paths or len(set(paths)) != len(paths):
        raise ValueError("invalid public file list")
    with tempfile.TemporaryFile() as raw:
        subprocess.run(["git", "archive", "--format=tar", revision, "--", *paths],
                       stdout=raw, check=True)
        raw.seek(0)
        with tarfile.open(fileobj=raw) as src, tarfile.open(dest, "x:", format=tarfile.GNU_FORMAT) as dst:
            for path in sorted(paths):
                item = src.getmember(path)
                if not item.isfile() or path.startswith("/") or ".." in Path(path).parts:
                    raise ValueError("invalid source member")
                entry = tarfile.TarInfo(path)
                entry.size = item.size
                entry.mode = 0o755 if item.mode & 0o111 else 0o644
                dst.addfile(entry, src.extractfile(item))


def observations(native):
    # Only the binary and the runner's runtime libraries enter the read-only jail.
    # root owns the namespace, the executed program has an unprivileged uid.
    with tempfile.TemporaryDirectory() as tmp:
        jail = Path(tmp)
        jail.chmod(0o755)
        for path in ("/lib64/ld-linux-x86-64.so.2", "/lib/x86_64-linux-gnu/libc.so.6",
                     "/lib/x86_64-linux-gnu/libgcc_s.so.1", "/lib/x86_64-linux-gnu/libm.so.6"):
            dest = jail / path[1:]
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, dest)
            dest.chmod(0o555)
        shutil.copyfile(native, jail / "native")
        (jail / "native").chmod(0o555)
        result = []
        for case, (args, _, _, _) in CASES.items():
            proc = subprocess.run(["sudo", "-n", "/usr/bin/env", "-i", "/usr/bin/unshare",
                                   "--net", "--pid", "--fork", "--kill-child",
                                   "/usr/sbin/chroot", "--userspec=65534:65534", tmp,
                                   "/native", *args], capture_output=True, timeout=10)
            result.append(dict(case=case, argv=args, exit=proc.returncode,
                               stdout=proc.stdout.decode(), stderr=proc.stderr.decode()))
        if result != plan():
            raise ValueError(f"smoke observations differ: {result!r}")
        return result


def observe(native, dest):
    actual = observations(native)
    receipt = dict(scope="public-native-smoke/v1", repository=os.environ["GITHUB_REPOSITORY"],
                   commit=os.environ["GITHUB_SHA"], run_id=os.environ["GITHUB_RUN_ID"],
                   attempt=os.environ["GITHUB_RUN_ATTEMPT"], ref=os.environ["GITHUB_REF"],
                   ref_protected=os.environ["GITHUB_REF_PROTECTED"] == "true", source_sha256=os.environ["SOURCE_SHA256"],
                   native_artifact_id=os.environ["NATIVE_ARTIFACT_ID"],
                   native_sha256=sha(native.read_bytes()), observations=actual)
    dest.write_text(json.dumps(receipt, sort_keys=True, indent=2) + "\n")


if __name__ == "__main__":
    operation, value, output = sys.argv[1:]
    if operation == "source":
        source(value, Path(output))
    elif operation == "observe":
        observe(Path(value), Path(output))
    else:
        raise SystemExit("expected source or observe")
