#!/bin/sh
# Upgrade an existing installer-owned prefix in place without losing state.
# The old install is shaped like a v0.7.4-era machine: shell-entry hooks, a
# loading-point state without recorded hook commands, and retired Core
# material (bin/cord, pin.json, pins/, handoffs/, home/). After installing the
# new pack over it: every state byte is carried (checkpoints, sessions, ledger,
# hook counters), the selected continuation still resumes, retired material
# sits only in the kept backup, host hooks are the new native form exactly
# once, and the user's own lines and hooks are untouched. A foreign prefix or
# a symlinked state item is refused before anything changes.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/upgrade-migration.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang zh >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
ADAPTERS=$ROOT/bin/adapters/loading-points
JSON_AD=$(grep -l '"json-hooks"' "$ADAPTERS"/*.json | head -1)
field() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }
J_HOME=$(field "$JSON_AD" 'd["home_dir"]'); J_INS=$(field "$JSON_AD" 'd["instruction_file"]'); J_HOOK=$(field "$JSON_AD" 'd["hook"]["file"]'); J_ROOT=$(field "$JSON_AD" 'd["hook"].get("root_key","hooks")')

H=$BOX/home; P=$BOX/prefix; W=$BOX/work
mkdir -p "$H/.local/bin" "$H/$J_HOME"; chmod 700 "$H" "$H/.local" "$H/.local/bin"
printf '# my rules\n\nkeep me\n' >"$H/$J_INS"
printf '{\n  "%s": {"SessionStart": [{"matcher": "", "hooks": [{"type": "command", "command": "/usr/bin/true"}]}]},\n  "theme": "dark"\n}\n' "$J_ROOT" >"$H/$J_HOOK"
run() { HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" "$@"; }

# ── 1. a working install with real state
run "$PACK/install" --verbose --prefix "$P" >"$BOX/i1.out" 2>&1
check first_install grep -q '^ready: pass$' "$BOX/i1.out"
mkdir -p "$W"; git -C "$W" init -q; git -C "$W" -c user.email=x@y -c user.name=x commit -q --allow-empty -m base
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$W")
(cd "$W" && printf '{"objective":"carry me","constraints":["k1"],"stage":"s","unresolved":["u1"],"evidenceRefs":[],"next":"n"}' \
  | run env CORD_PLG_PREFIX="$P" "$P/bin/cord-plg" --json memory save >"$BOX/save.json")
SAVED=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_sha256"])' "$BOX/save.json")
hook_cmd() { python3 -c 'import json,sys;h=json.load(open(sys.argv[1]))[sys.argv[2]][sys.argv[3]];print([x["command"] for e in h for x in e["hooks"] if "cord-plg" in x["command"]][-1])' "$H/$J_HOOK" "$J_ROOT" "$1"; }
POST=$(hook_cmd PostToolUse)
printf '{"session_id":"up1","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"file_path":"%s/x"},"tool_response":{}}' "$W" "$W" \
  | (cd "$W" && run sh -c "$POST") >/dev/null 2>&1 || true

# ── 2. shape it like a v0.7.4-era machine
mkdir -p "$P/pins" "$P/handoffs" "$P/home"
printf 'retired core\n' >"$P/bin/cord"; chmod 700 "$P/bin/cord"
printf '{"kind":"cord-core-pin"}\n' >"$P/pin.json"; printf '{}\n' >"$P/pins/cord-core.json"; printf 'h\n' >"$P/handoffs/one"; printf 'x\n' >"$P/home/core-state"
python3 - "$H/$J_HOOK" "$J_ROOT" "$P" "$P/loading-points.json" <<'PY'
import json,sys
path,root,prefix,state=sys.argv[1:]
o=json.load(open(path)); h=o[root]
old={"SessionStart":prefix+"/bin/cord-plg start --hook","PostToolUse":prefix+"/bin/cord-plg hook post-tool",
     "PostToolUseFailure":prefix+"/bin/cord-plg hook post-tool","Stop":prefix+"/bin/cord-plg hook stop","PreCompact":prefix+"/bin/cord-plg hook pre-compact"}
for ev,cmd in old.items():
    for e in h.get(ev,[]):
        for x in e["hooks"]:
            if "cord-plg-native" in x["command"]: x["command"]=cmd
json.dump(o,open(path,"w"),indent=2)
s=json.load(open(state)); s.pop("hook_commands",None); json.dump(s,open(state,"w"))
PY
tree_sum() { (cd "$1" && find . -type f | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256 | cut -c1-64); }
CK=$(tree_sum "$P/workspace-checkpoints"); SE=$(tree_sum "$P/sessions"); LE=$(tree_sum "$P/ledger"); HS=$(tree_sum "$P/hook-state")
check old_shape_has_state sh -c 'test -d "$1/sessions/up1" && test -s "$1/ledger/projections.jsonl"' _ "$P"

# ── 3. refusals change nothing: a symlinked state item; a prefix this installer does not own
mv "$P/ledger" "$BOX/ledger.real"; ln -s "$BOX/ledger.real" "$P/ledger"
if run "$PACK/install" --verbose --prefix "$P" >"$BOX/r1.out" 2>&1; then r1=0; else r1=1; fi
check symlink_state_refused sh -c '[ "$1" = 1 ] && grep -q "symlink" "$2"' _ "$r1" "$BOX/r1.out"
rm "$P/ledger"; mv "$BOX/ledger.real" "$P/ledger"
check symlink_refusal_left_prefix test "$(tree_sum "$P/ledger")" = "$LE"
F=$BOX/foreign; mkdir -p "$F"; printf 'mine\n' >"$F/notes"
if run "$PACK/install" --verbose --prefix "$F" >"$BOX/r2.out" 2>&1; then r2=0; else r2=1; fi
check foreign_prefix_refused sh -c '[ "$1" = 1 ] && grep -q "does not own" "$2" && test "$(cat "$3/notes")" = mine' _ "$r2" "$BOX/r2.out" "$F"

# ── 4. the upgrade
run "$PACK/install" --verbose --prefix "$P" >"$BOX/up.out" 2>&1 || true
check upgrade_ready grep -q '^ready: pass$' "$BOX/up.out"
check upgrade_announced grep -q '^upgrade: ' "$BOX/up.out"
BACKUP=$(sed -n 's/^upgrade_backup: //p' "$BOX/up.out")
check backup_kept test -d "$BACKUP"
check checkpoints_carried test "$(tree_sum "$P/workspace-checkpoints")" = "$CK"
check sessions_carried test "$(tree_sum "$P/sessions")" = "$SE"
check ledger_carried test "$(tree_sum "$P/ledger")" = "$LE"
check hook_state_carried test "$(tree_sum "$P/hook-state")" = "$HS"
check retired_core_only_in_backup sh -c '! test -e "$1/bin/cord" && ! test -e "$1/pin.json" && ! test -e "$1/pins" && ! test -e "$1/handoffs" && ! test -e "$1/home" && test -f "$2/bin/cord" && test -f "$2/pin.json" && test -f "$2/handoffs/one"' _ "$P" "$BACKUP"
check state_not_left_in_backup sh -c '! test -e "$1/workspace-checkpoints" && ! test -e "$1/sessions" && ! test -e "$1/ledger"' _ "$BACKUP"
check language_kept python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["lang"]=="zh"' "$P/ui.json"

# the continuation still resumes, from the same capsule
(cd "$W" && run env CORD_PLG_PREFIX="$P" "$P/bin/cord-plg" --json start >"$BOX/start.json") || true
check resumes_same_capsule python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));c=o["continuation"];assert o["mode"]=="resume" and c["capsule_sha256"]==sys.argv[2]' "$BOX/start.json" "$SAVED"

# host projections: new native hooks exactly once, no shell-entry leftovers, user content kept
python3 - "$H/$J_HOOK" "$J_ROOT" "$P" "$JSON_AD" >"$BOX/hooks.txt" <<'PY'
import json,re,shlex,sys
o=json.load(open(sys.argv[1])); h=o[sys.argv[2]]; p=sys.argv[3]
host=json.load(open(sys.argv[4]))["name"]
point=next(x for x in json.load(open(p+"/loading-points.json"))["points"] if x["name"]==host)
binding=point["host_binding"]; assert re.fullmatch(r"[0-9a-f]{64}",binding)
base=["env","CORD_PLG_HOST="+host,"CORD_PLG_HOST_BINDING="+binding,
      p+"/bin/cord-plg-native","--prefix",p,"--mode","hook"]
ops={"SessionStart":["start"],"PostToolUse":["hook","post-tool"],
     "PostToolUseFailure":["hook","post-tool"],"Stop":["hook","stop"],"PreCompact":["hook","pre-compact"]}
for ev in ("SessionStart","PostToolUse","PostToolUseFailure","Stop","PreCompact"):
    cmds=[x["command"] for e in h.get(ev,[]) for x in e["hooks"]]
    ours=[c for c in cmds if "cord-plg" in c]
    print(ev, len(ours), int(all(shlex.split(c)==base+ops[ev] for c in ours)))
print("user_hook", int(any(c=="/usr/bin/true" for e in h["SessionStart"] for c in [x["command"] for x in e["hooks"]])))
print("theme", o.get("theme"))
PY
check hooks_native_exactly_once sh -c '[ "$(grep -c " 1 1$" "$1")" = 5 ]' _ "$BOX/hooks.txt"
check user_hook_and_settings_kept sh -c 'grep -q "^user_hook 1$" "$1" && grep -q "^theme dark$" "$1"' _ "$BOX/hooks.txt"
check one_instruction_block sh -c 'test "$(grep -c "cord-plg:begin" "$1")" = 1 && grep -q "^keep me$" "$1"' _ "$H/$J_INS"
run "$P/bin/cord-plg" --verbose doctor --prefix "$P" >"$BOX/doctor.out" 2>&1 || true
check doctor_ready sh -c '! grep -q "failed" "$1"' _ "$BOX/doctor.out"

# the hot path runs on the upgraded prefix (no retired-Core refusal) and appends to the carried session
POST=$(hook_cmd PostToolUse)
before=$(wc -l <"$P/sessions/up1/events.jsonl")
printf '{"session_id":"up1","cwd":"%s","hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"file_path":"%s/y"},"tool_response":{}}' "$W" "$W" \
  | (cd "$W" && run sh -c "$POST") >"$BOX/post.out" 2>"$BOX/post.err" || true
check hot_path_after_upgrade sh -c '! test -s "$1" && [ "$(wc -l <"$2")" -gt "$3" ]' _ "$BOX/post.err" "$P/sessions/up1/events.jsonl" "$before"

# Run against a retained pre-marker pack when supplied. Clean source checkouts
# can reproduce its on-disk format by dropping just the completion hard link.
reinstall_after_legacy_upgrade() (
  home=$BOX/reinstall-home
  prefix=$BOX/reinstall-prefix
  mkdir -p "$home/.local/bin" || exit 1
  chmod 700 "$home" "$home/.local" "$home/.local/bin" || exit 1
  export HOME="$home" PATH="$home/.local/bin:$SYSTEM_PATH"
  legacy=${PLG_TEST_LEGACY_PACK:-$PACK}
  "$legacy/install" --prefix "$prefix" || exit 1
  "$legacy/install" --prefix "$prefix" || exit 1
  set -- "$prefix".previous.*
  [ "$#" = 1 ] && [ -d "$1" ] || exit 1
  backup=$1
  marker=$backup/.upgrade-completed.${backup##*.}
  if [ -z "${PLG_TEST_LEGACY_PACK:-}" ]; then
    [ "$marker" -ef "$backup/owner" ] && rm "$marker" || exit 1
  fi
  [ ! -e "$marker" ] && [ ! -L "$marker" ] || exit 1
  printf 'keep this backup byte-for-byte\n' >"$backup/user-note" || exit 1
  backup_inventory() {
    python3 - "$backup" <<'PYINVENTORY'
import hashlib, os, sys
from pathlib import Path
root = Path(sys.argv[1])
for entry in [root, *sorted(root.rglob("*"))]:
    info = entry.lstat()
    content = (os.readlink(entry) if entry.is_symlink() else
               hashlib.sha256(entry.read_bytes()).hexdigest() if entry.is_file() else None)
    print(repr((str(entry.relative_to(root)), info.st_mode, info.st_ino, content)))
PYINVENTORY
  }
  backup_inventory >"$BOX/before-reinstall" || exit 1
  "$home/.local/bin/cord-plg" uninstall --prefix "$prefix" || exit 1
  [ ! -e "$prefix" ] && [ -d "$backup" ] || exit 1
  "$PACK/install" --prefix "$prefix" || exit 1
  [ -x "$prefix/bin/cord-plg" ] && [ -d "$backup" ] || exit 1
  backup_inventory >"$BOX/after-reinstall" && cmp -s "$BOX/before-reinstall" "$BOX/after-reinstall"
)
check legacy_upgrade_uninstall_reinstalls_preserving_backup reinstall_after_legacy_upgrade

# Deliver the signal only after the real rename. Each case gets its own old
# install and task so a failed rollback cannot contaminate the next control.
interrupted_upgrade() (
  sig=$1
  base=$BOX/interrupt-$sig
  home=$base/home
  prefix=$base/prefix
  commands=$home/.local/bin
  mkdir -p "$commands" "$base/intercept" || exit 1
  chmod 700 "$home" "$home/.local" "$commands" || exit 1
  export HOME="$home" PATH="$commands:$SYSTEM_PATH"
  "$PACK/install" --prefix "$prefix" || exit 1
  cd "$W" || exit 1
  wid=$("$commands/vcord" --json start --new-task | python3 -c 'import json,sys;print(json.load(sys.stdin)["work_id"])') || exit 1
  saved=$(printf '%s\n' '{"objective":"upgrade fixture","constraints":[],"stage":"ready","unresolved":["keep"],"evidenceRefs":[],"next":"resume"}' | "$commands/vcord" --work-id "$wid" --json memory save | python3 -c 'import json,sys;print(json.load(sys.stdin)["capsule_sha256"])') || exit 1
  ck=$(tree_sum "$prefix/workspace-checkpoints")
  le=$(tree_sum "$prefix/ledger")
  cat >"$base/intercept/mv" <<'SH'
#!/bin/sh
case "$1:$2" in
  "$TEST_PREFIX".previous.*/workspace-checkpoints:"$TEST_PREFIX".staging.*/workspace-checkpoints)
    /bin/mv "$@" || exit 1
    : >"$TEST_MARK"
    kill -s "$TEST_SIGNAL" "$PPID"
    exit $? ;;
esac
exec /bin/mv "$@"
SH
  chmod 700 "$base/intercept/mv" || exit 1
  if TEST_PREFIX="$prefix" TEST_MARK="$base/moved" TEST_SIGNAL="$sig" PATH="$base/intercept:$PATH" \
      "$PACK/install" --prefix "$prefix"; then exit 1; fi
  [ -f "$base/moved" ] || exit 1
  case "$sig" in
    KILL) [ ! -e "$prefix" ] || exit 1 ;;
    TERM) [ -x "$commands/vcord" ] && [ "$(tree_sum "$prefix/workspace-checkpoints")" = "$ck" ] || exit 1 ;;
  esac
  "$PACK/install" --prefix "$prefix" || exit 1
  [ "$(tree_sum "$prefix/workspace-checkpoints")" = "$ck" ] && [ "$(tree_sum "$prefix/ledger")" = "$le" ] || exit 1
  for entry in cord-plg vcord; do
    [ "$(readlink "$commands/$entry")" = "$prefix/bin/cord-plg" ] || exit 1
  done
  "$commands/vcord" --json --work-id "$wid" start | python3 -c 'import json,sys;r=json.load(sys.stdin);assert r["mode"] == "resume" and r["continuation"]["capsule_sha256"] == sys.argv[1]' "$saved"
)
check killed_upgrade_retries_same_checkpoint interrupted_upgrade KILL
check terminated_upgrade_restores_then_retries_same_checkpoint interrupted_upgrade TERM

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
