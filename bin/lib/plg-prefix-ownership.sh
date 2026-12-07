#!/bin/sh
# Private installer-prefix ownership seam. This file owns no new state.
# shellcheck disable=SC2148

plg_owner_check_failed() (
  # Only named installer checks emit diagnostics. Capture the actual failing
  # predicate's status before any further reads; never retry or change it.
  [ -n "$1" ] || exit 0
  printf 'cord-plg: owner_check phase=%s predicate=%s status=%s read_status=%s\n' \
    "$1" "$2" "$3" "${5:-not_run}" >&2 || :
  # Best-effort metadata is a later observation, not the failed read. Do not
  # expose paths, owner contents, IDs, link targets or the process environment.
  python3 -S - "$4" "$OWNER_REL" >&2 2>/dev/null <<'PY' || :
import json, os, stat, sys
paths = {}
for role, path in (("prefix", sys.argv[1]), ("owner", os.path.join(*sys.argv[1:]))):
    try:
        s = os.lstat(path)
        kind = ("link" if stat.S_ISLNK(s.st_mode) else "dir" if stat.S_ISDIR(s.st_mode)
                else "file" if stat.S_ISREG(s.st_mode) else "other")
        paths[role] = {"kind": kind, "mode": stat.S_IMODE(s.st_mode), "size": s.st_size}
    except OSError as exc:
        paths[role] = {"errno": exc.errno}
print(json.dumps({"kind": "cord-plg-install-diagnostic", "operation": "prefix_ownership",
                  "observation": "after_failed_predicate", "paths": paths}))
PY
)

plg_owned_dir() {
  dir=$1
  [ -d "$dir" ] || { plg_owner_check_failed "${2:-}" prefix_directory "$?" "$dir"; return 1; }
  [ -f "$dir/$OWNER_REL" ] || { plg_owner_check_failed "${2:-}" owner_file "$?" "$dir"; return 1; }
  grep -q "kind=cord-plg-prefix" "$dir/$OWNER_REL" \
    || { plg_owner_check_failed "${2:-}" owner_kind "$?" "$dir"; return 1; }
  grep -q "installer=$OWNER_NAME" "$dir/$OWNER_REL" \
    || { plg_owner_check_failed "${2:-}" owner_installer "$?" "$dir"; return 1; }
}

plg_owner_install_id() {
  awk -F= '$1=="install_id" {print $2; exit}' "$1/$OWNER_REL"
}

# Workspace storage ownership is PLG's concern, not a Core handoff capability.
plg_workspace_owned_prefix() {
  [ "$#" -eq 1 ] || return 2
  plg_owned_dir "$1" || return 1
  python3 -S - "$1" "$OWNER_REL" <<'PY'
import os, stat, sys
p, owner = sys.argv[1:]
if not os.path.isabs(p) or os.path.realpath(p) != os.path.abspath(p): raise SystemExit(1)
cur = os.path.abspath(p)
while True:
    st = os.lstat(cur)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode): raise SystemExit(1)
    parent = os.path.dirname(cur)
    if parent == cur: break
    cur = parent
st = os.lstat(os.path.join(p, owner))
if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode): raise SystemExit(1)
PY
}

# Detection only: never reads, executes, migrates or removes Core state.
# A whole legacy directory is refused, including corrupt/dangling markers.
plg_no_core_state() {
  python3 -S - "$1" <<'PY'
import os,sys
for name in ('bin/cord', 'pin.json', 'pins/cord-core.json', 'handoffs'):
    try: os.lstat(os.path.join(sys.argv[1],name))
    except FileNotFoundError: continue
    except OSError: raise SystemExit(1)
    raise SystemExit(1)
PY
}
