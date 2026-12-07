#!/bin/sh
# Legacy Skill ownership and retirement only. No new Skill is published.
# Installation owns these files, never Cord task or terminal state.
# shellcheck disable=SC2148

plg_skill_projection_mode() {
  # One manifest interpretation for install, doctor, status and uninstall.
  python3 -S - "$1" <<'PY'
import json,sys
try:
    with open(sys.argv[1],encoding="utf-8") as f: m=json.load(f)
except (OSError,ValueError): raise SystemExit(1)
if not isinstance(m,dict): raise SystemExit(1)
mode=m.get("skill_projection","shared")
if mode not in ("none","shared"): raise SystemExit(1)
if mode=="none" and any(k in m for k in ("skill_locator","skill_owner_locator","skill_sha256")):
    raise SystemExit(1)
print(mode)
PY
}

plg_skill_preflight() {
  # home original-prefix previous-manifest [read]: owned legacy projection only.
  python3 -S - "$@" <<'PY'
import hashlib,json,os,re,stat,sys
home,prefix,manifest=sys.argv[1:4]
retire=len(sys.argv)==4
home=os.path.abspath(home); home_real=os.path.realpath(home)
target=os.path.join(home,".agents","skills","cord-plg")

def safe_dir(path, expected):
    st=os.lstat(path)
    return (stat.S_ISDIR(st.st_mode) and not stat.S_ISLNK(st.st_mode)
            and st.st_uid==os.getuid() and not st.st_mode & 0o022
            and os.path.realpath(path)==expected)

def safe_file(path):
    st=os.lstat(path)
    return (stat.S_ISREG(st.st_mode) and not stat.S_ISLNK(st.st_mode)
            and st.st_uid==os.getuid() and not st.st_mode & 0o022)

try:
    owner_file=os.path.join(os.path.dirname(manifest),"owner")
    if not safe_file(manifest) or not safe_file(owner_file): raise ValueError("unsafe install ownership")
    old=json.load(open(manifest,encoding="utf-8"))
    if not isinstance(old,dict): raise ValueError("invalid legacy manifest")
    fields=dict(line.rstrip("\n").split("=",1) for line in
                open(owner_file) if "=" in line)
    skill=os.path.join(target,"SKILL.md"); owner=os.path.join(target,".cord-plg-owner.json")
    valid=(old.get("kind")=="cord-plg-install-manifest"
           and old.get("installer")=="cord-plg-plg-0"
           and isinstance(old.get("install_id"),str) and bool(old["install_id"])
           and fields.get("kind")=="cord-plg-prefix"
           and fields.get("installer")=="cord-plg-plg-0"
           and old["install_id"]==fields.get("install_id")
           and old.get("skill_locator")==skill and old.get("skill_owner_locator")==owner
           and re.fullmatch(r"[0-9a-f]{64}",str(old.get("skill_sha256",""))))
    if not valid or not os.path.isdir(home_real): raise ValueError("invalid legacy ownership")
    for rel in (".agents",".agents/skills"):
        path=os.path.join(home,rel)
        if os.path.lexists(path) and not safe_dir(path,os.path.join(home_real,rel)):
            raise ValueError("unsafe Skill parent")
    if retire and os.path.lexists(os.path.join(os.path.dirname(manifest),"retired-skill")):
        raise ValueError("Skill retirement backup already exists")
    if os.path.lexists(target):
        if (not safe_dir(target,os.path.join(home_real,".agents","skills","cord-plg"))
                or set(os.listdir(target))!={"SKILL.md",".cord-plg-owner.json"}
                or not safe_file(skill) or not safe_file(owner)):
            raise ValueError("unsafe or modified Skill directory")
        own=json.load(open(owner,encoding="utf-8")); raw=open(skill,"rb").read()
        if not (isinstance(own,dict) and own.get("installer")=="cord-plg-plg-0"
                and own.get("install_id")==old["install_id"]
                and own.get("skill_sha256")==old["skill_sha256"]
                and own.get("prefix")==os.path.abspath(prefix)
                and hashlib.sha256(raw).hexdigest()==old["skill_sha256"]):
            raise ValueError("foreign or modified Skill")
        if retire and any(os.stat(os.path.dirname(manifest)).st_dev != os.stat(path).st_dev
               for path in (target,os.path.dirname(target))):
            raise ValueError("Skill retirement requires the same filesystem as the install prefix")
except (OSError,ValueError,KeyError,TypeError) as error:
    print(str(error),file=sys.stderr); raise SystemExit(1)
print(target)
print(old["install_id"])
print(old["skill_sha256"])
PY
}

plg_skill_retire() {
  # home original-prefix previous-manifest backup: preserve exact bytes outside discovery.
  plg_skill_preflight "$1" "$2" "$3" >/dev/null || return 1
  python3 -S - retire "$1/.agents/skills/cord-plg" "$4" <<'PY'
import os,sys
_,target,backup=sys.argv[1:]
if os.path.lexists(backup): raise SystemExit("Skill retirement backup already exists")
if os.path.lexists(target):
    os.rename(target,backup)
    print("retired",flush=True)
else:
    print("already_absent",flush=True)
PY
}

plg_skill_restore() {
  # backup original-target: never overwrite a newly created user directory.
  python3 -S - restore "$1" "$2" <<'PY'
import os,sys
_,backup,target=sys.argv[1:]
if os.path.lexists(backup):
    if os.path.lexists(target): raise SystemExit("Skill target changed during rollback")
    os.rename(backup,target)
PY
}

plg_skill_matches() {
  # target-dir install-id expected-digest prefix
  python3 -S - "$@" <<'PY'
import hashlib,json,os,stat,sys
target,install_id,digest,prefix=sys.argv[1:]
try:
    st=os.lstat(target); skill=os.path.join(target,"SKILL.md"); owner=os.path.join(target,".cord-plg-owner.json")
    ss=os.lstat(skill); oo=os.lstat(owner)
    own=json.load(open(owner,encoding="utf-8")); raw=open(skill,"rb").read()
except (OSError,ValueError,TypeError): raise SystemExit(1)
ok=(stat.S_ISDIR(st.st_mode) and not stat.S_ISLNK(st.st_mode)
    and set(os.listdir(target))=={"SKILL.md",".cord-plg-owner.json"}
    and all(x.st_uid==os.getuid() and not x.st_mode & 0o022 for x in (st,ss,oo))
    and stat.S_ISREG(ss.st_mode) and not stat.S_ISLNK(ss.st_mode)
    and stat.S_ISREG(oo.st_mode) and not stat.S_ISLNK(oo.st_mode)
    and own.get("installer")=="cord-plg-plg-0" and own.get("install_id")==install_id
    and own.get("prefix")==os.path.abspath(prefix) and own.get("skill_sha256")==digest
    and hashlib.sha256(raw).hexdigest()==digest)
raise SystemExit(0 if ok else 1)
PY
}

plg_skill_manifest_owned() {
  # prefix manifest
  [ "$(plg_skill_projection_mode "$2")" = shared ] || return 1
  plg_skill_preflight "$HOME" "$1" "$2" read >/dev/null || return 1
  python3 -S - "$@" <<'PY'
import json,os,sys
prefix,manifest=sys.argv[1:]
try: m=json.load(open(manifest,encoding="utf-8"))
except (OSError,ValueError,TypeError): raise SystemExit(1)
for k in ("install_id","skill_locator","skill_owner_locator","skill_sha256"):
    if not isinstance(m.get(k),str) or not m[k]: raise SystemExit(1)
target=os.path.join(os.path.abspath(os.environ["HOME"]),".agents","skills","cord-plg")
if (m["skill_locator"] != os.path.join(target,"SKILL.md")
        or m["skill_owner_locator"] != os.path.join(target,".cord-plg-owner.json")):
    raise SystemExit(1)
print(target); print(m["install_id"]); print(m["skill_sha256"]); print(os.path.abspath(prefix))
PY
}

plg_skill_remove_exact() {
  # target-dir install-id digest prefix
  plg_skill_matches "$1" "$2" "$3" "$4" || return 1
  python3 -S - "$1" <<'PY'
import os,sys
target=sys.argv[1]
names=set(os.listdir(target))
if names != {"SKILL.md",".cord-plg-owner.json"}: raise SystemExit(1)
os.unlink(os.path.join(target,"SKILL.md")); os.unlink(os.path.join(target,".cord-plg-owner.json")); os.rmdir(target)
PY
}
