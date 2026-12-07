#!/usr/bin/env python3
"""Deliberate capsule-byte mutations for the WI-A negative contract."""
import hashlib, json, sys

def digest(raw): return "sha256:" + hashlib.sha256(raw).hexdigest()
def read(path): return open(path, "rb").read()
def write(path, raw): open(path, "wb").write(raw)
def canonical(obj): return (json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n").encode()
def save_current(capsule, active, obj):
    raw=canonical(obj); write(capsule, raw); pointer=json.loads(read(active)); pointer["capsule_sha256"]=digest(raw); write(active, canonical(pointer))

def main(action, capsule, parent, active):
    current=json.loads(read(capsule))
    if action == "identity_missing": del current["workspace_identity"]["workspace"]
    elif action == "identity_extra": current["workspace_identity"]["extra"]="no"
    elif action == "identity_wrong_type": current["workspace_identity"]["workspace"]=None
    elif action == "identity_duplicate_key":
        raw=read(capsule).replace(b'"workspace_identity":{',b'"workspace_identity":{"workspace":"/dup",',1); write(capsule,raw); pointer=json.loads(read(active)); pointer["capsule_sha256"]=digest(raw); write(active,canonical(pointer)); return
    elif action == "fingerprint_mismatch": current["workspace_identity"]["repository_fingerprint"]="sha256:"+"0"*64
    elif action == "common_dir_mismatch": current["workspace_identity"]["repository_common_dir"]="/no/such/common"
    elif action == "worktree_git_dir_mismatch": current["workspace_identity"]["worktree_git_dir"]="/no/such/git-dir"
    elif action == "lineage_missing": del current["lineage"]["parent_head"]
    elif action == "lineage_extra": current["lineage"]["extra"]="no"
    elif action == "lineage_wrong_kind": current["lineage"]["kind"]="stacked"
    elif action == "lineage_duplicate_key":
        raw=read(capsule).replace(b'"lineage":{',b'"lineage":{"kind":"resume",',1); write(capsule,raw); pointer=json.loads(read(active)); pointer["capsule_sha256"]=digest(raw); write(active,canonical(pointer)); return
    elif action == "parent_missing": current["lineage"]["parent_capsule_sha256"]="sha256:"+"1"*64
    elif action == "parent_raw_digest_mismatch": write(parent,read(parent)+b" ")
    elif action == "parent_head_mismatch": current["lineage"]["parent_head"]="0"*40
    elif action == "parent_schema_invalid":
        obj=json.loads(read(parent)); obj["kind"]="wrong"; raw=canonical(obj)
        parent_digest=digest(raw); parent_path=parent.rsplit("/",2)[0] + "/" + parent_digest[7:] + "/capsule.json"
        import os
        os.makedirs(os.path.dirname(parent_path), mode=0o700, exist_ok=True)
        write(parent_path,raw); os.chmod(parent_path,0o600)
        current["lineage"]["parent_capsule_sha256"]=parent_digest
    else: raise SystemExit("unknown mutation: "+action)
    save_current(capsule,active,current)

if __name__ == "__main__":
    if len(sys.argv)!=5: raise SystemExit("usage: ACTION CAPSULE PARENT ACTIVE")
    main(*sys.argv[1:])
