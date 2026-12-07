"""Download one GitHub smoke receipt and verify it against a separately trusted revision."""
import argparse
import io
import json
from pathlib import Path
import re
import subprocess
import tempfile
import zipfile

from receipt import plan, sha, source


WORKFLOW = ".github/workflows/public-receipt-smoke.yml"
SIGNER = "Sign observed receipt"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def api(path):
    return subprocess.check_output(["gh", "api", path])


def artifact(repo, ident, run, name, wanted, limit):
    require(re.fullmatch(r"[1-9][0-9]*", ident), "invalid artifact id")
    endpoint = f"repos/{repo}/actions/artifacts/{ident}"
    meta = json.loads(api(endpoint))
    require(meta["id"] == int(ident) and meta["name"] == name and not meta["expired"]
            and meta["workflow_run"]["id"] == run["id"]
            and meta["workflow_run"]["head_sha"] == run["head_sha"]
            and meta["size_in_bytes"] <= limit, "artifact metadata differs")
    archive = api(endpoint + "/zip")
    require("sha256:" + sha(archive) == meta["digest"], "GitHub artifact digest differs")
    with zipfile.ZipFile(io.BytesIO(archive)) as z:
        require(sorted(z.namelist()) == sorted(wanted)
                and sum(m.file_size for m in z.infolist()) <= limit, "unexpected artifact members")
        return {key: z.read(key) for key in wanted}, archive, meta


def verify(args):
    repo, run_id, attempt, commit = args.repo, args.run, args.attempt, args.trusted_commit
    require(re.fullmatch("[0-9a-f]{40}", commit), "supply the full reviewed commit")
    # The administrative inputs come from the caller and GitHub, never from the ZIP.
    base = f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}"
    run = json.loads(api(base))
    require(run["id"] == run_id and run["run_attempt"] == attempt
            and run["repository"]["full_name"] == repo and run["head_repository"]["full_name"] == repo
            and run["path"] == WORKFLOW and run["head_sha"] == commit
            and run["head_branch"] == args.branch and run["event"] in ("push", "workflow_dispatch")
            and run["conclusion"] == "success", "untrusted run identity or conclusion")
    listed = json.loads(api(base + "/jobs?per_page=100"))
    jobs = listed["jobs"]
    require(listed["total_count"] == 3 and sorted(j["name"] for j in jobs) ==
            sorted(["build", "observe", SIGNER]) and all(j["conclusion"] == "success" for j in jobs),
            "unexpected jobs or conclusions")
    signer = next(j for j in jobs if j["name"] == SIGNER)
    log = api(f"repos/{repo}/actions/jobs/{signer['id']}/logs")
    anchors = re.findall(rb"(?m)^\S+ VCORD_RECEIPT_ANCHOR (\d+) (\d+) (\d+) ([0-9a-f]{64}) ([0-9a-f]{64})\r?$", log)
    require(len(anchors) == 1, "missing or ambiguous signer log anchor")
    anchor_run, anchor_attempt, ident, digest, key = [part.decode() for part in anchors[0]]
    require((anchor_run, anchor_attempt) == (str(run_id), str(attempt)), "anchor run differs")
    suffix = f"{run_id}-{attempt}"
    signed, archive, meta = artifact(repo, ident, run, f"signed-{suffix}",
                                     {"receipt.json", "signature", "issuer.pem"}, 65536)
    require(sha(archive) == digest and sha(signed["issuer.pem"]) == key, "signer anchor differs")
    with tempfile.TemporaryDirectory() as temp:
        tmp = Path(temp)
        for name, data in signed.items():
            (tmp / name).write_bytes(data)
        subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(tmp / "issuer.pem"),
                        "-signature", str(tmp / "signature"), str(tmp / "receipt.json")], check=True)
        statement = json.loads(signed["receipt.json"])
        source(commit, tmp / "source.tar")
        source_digest = sha((tmp / "source.tar").read_bytes())
    require(statement.get("ref") == "refs/heads/" + args.branch, "signed ref differs")
    protected = statement.get("ref_protected")
    if protected is not True:
        require(protected is False and args.private_rehearsal and run["repository"]["private"]
                and run["event"] == "push" and args.branch == "codex/r3-ci-receipt-smoke",
                "receipt requires a protected ref")
    binary, native_archive, native_meta = artifact(repo, statement["native_artifact_id"], run, f"native-{suffix}",
                                      {"native"}, 128 * 1024 * 1024)
    expected = dict(scope="public-native-smoke/v1", repository=repo, commit=commit,
                    run_id=str(run_id), attempt=str(attempt), ref="refs/heads/" + args.branch,
                    ref_protected=protected, source_sha256=source_digest,
                    native_artifact_id=str(native_meta["id"]), native_sha256=sha(binary["native"]),
                    observations=plan())
    require(statement == expected, "receipt scope, inputs, or actual observations differ")
    args.out.mkdir(parents=True, exist_ok=False)
    for name, data in signed.items():
        (args.out / name).write_bytes(data)
    (args.out / "signed.zip").write_bytes(archive)
    (args.out / "native.zip").write_bytes(native_archive)
    (args.out / "signer.log").write_bytes(log)
    for name, data in [("run", run), ("jobs", listed), ("artifact", meta), ("native-artifact", native_meta)]:
        (args.out / (name + ".json")).write_text(json.dumps(data, indent=2) + "\n")
    print(f"Verified {len(plan())} native observations; run {suffix}, artifact {ident}, sha256 {digest}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--private-rehearsal", action="store_true",
                        help="accept the pinned private rehearsal branch without branch protection")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--branch", required=True)
    parser.add_argument("--trusted-commit", required=True)
    parser.add_argument("--run", type=int, required=True)
    parser.add_argument("--attempt", type=int, required=True)
    parser.add_argument("--out", type=Path, required=True)
    verify(parser.parse_args())
