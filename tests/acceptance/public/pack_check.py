"""Run a pack acceptance entry against this public run's assembled package."""
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]


def run(suite):
    if not re.fullmatch(r"[\w-]+", suite):
        raise ValueError("expected a pack suite basename")
    scratch = Path(os.environ["CORD_ACCEPTANCE_SCRATCH"]).resolve()
    evidence = Path(os.environ["CORD_ACCEPTANCE_EVIDENCE"]) / suite
    evidence.mkdir()
    native = Path(os.environ["PLG_TEST_NATIVE_DIR"]).resolve() / "cord-plg-native"
    pack = scratch / "public-pack"
    if not pack.exists():
        staging = scratch / "public-pack-building"
        subprocess.run(["sh", ROOT / "scripts/make-private-pack.sh", "--native", native,
                        "--out", staging], check=True)
        staging.rename(pack)
    script = ROOT / "tests/acceptance" / (suite + ".py")
    output = scratch / suite
    command = [sys.executable, "-B", script, "--pack", pack]
    if suite == "file-session-incremental":
        target = scratch / "parity-target"
        subprocess.run(["cargo", "build", "--locked", "--offline", "--manifest-path",
                        ROOT / "rust/Cargo.toml", "--target-dir", target, "--example",
                        "session-parity", "--example", "prepare-parity"], cwd=ROOT, check=True)
        examples = target / "debug/examples"
        output.mkdir()
        command.extend(["--native", native, "--probe", examples / "session-parity",
                        "--prepare", examples / "prepare-parity", "--tmpdir", output])
    else:
        command.extend(["--out", output])
    result = subprocess.run(command)
    if suite == "file-session-incremental":
        reports = list(output.glob("cord-file-session-accept-*/summary.json"))
        report, = reports
        rows = json.loads(report.read_text())["checks"]
    else:
        report = output / ("result.json" if suite == "state-transfer" else "report.json")
        checks = output / "checks.json"
        if checks.is_file():
            shutil.copyfile(checks, evidence / checks.name)
        rows = json.loads(checks.read_text())
    shutil.copyfile(report, evidence / report.name)
    if result.returncode or json.loads(report.read_text())["result"] != "pass":
        return 1
    if not rows or any(row["result"] != "pass" for row in rows):
        return 1
    shutil.rmtree(output)  # The small reports above outlive the successful fixture.
    return 0


if __name__ == "__main__":
    sys.exit(run(sys.argv[1]))
