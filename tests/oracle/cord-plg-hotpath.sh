#!/bin/sh
# Standalone Cord PLG installer/doctor/uninstall. It never installs or executes
# Cord Core and never reads or writes CallLedger SQLite.

set -eu

usage() {
  cat <<'EOF'
Usage: cord-plg <command> [options]

Work memory for coding agents. After install, compatible agents read it at
session start on their own; you rarely need these commands.

Setup:
  install    Install from this pack and wire your agent hosts (run ./install)
  doctor     Recheck an existing install
  uninstall  Remove only what this installer wrote
  status     Show whether it is installed

Memory (agents run these; you can too):
  start --agent      What any compatible Agent reads at session start (read-only)
  start --hook       Same, for SessionStart hooks: silent outside a Git workspace
                     --policy <file> renders with another policy pack (default bin/policies/v0.json)
  memory save        Save the current continuation (text or JSON fields on stdin)
                     --auto [--session <id>]: tool-made save — stage and evidence derived from the session
                     record (what ran, what verification said), the rest inherited; what the hooks call
                     --merge: incremental save — a partial JSON (any of the five fields, or stage_note /
                     unresolved_add / unresolved_done{index|text, evidence} / constraints_add / next); the rest inherited
                     --phase <name> asks to enter that workflow phase; --carry-over finishes with open obligations
  workflow show      Current phase, what blocks leaving it, where it can go
  hook post-tool|stop|pre-compact|session-start
                     Host hook entry points (installed for you): every host event feeds the session
                     object; auto-save facts every N tool calls without an agent save; ask once before a stop
  start --fresh      Register independent new work here; keep the old continuation
  memory ls          Every workspace that has a saved continuation
  memory show [<sha>]  One continuation's fields, with [N] indices
  memory audit --session <id>  Full file-session source audit (not an incremental check)
  memory revoke --constraint N | --unresolved N | --objective <text> | --next <text>
                     Write a new continuation with that change (old bytes untouched)
  memory rollback <sha>  Make an older continuation current (as a new capsule)
  memory export [<file>]  Anonymised ledger + memory list in one file, to send to the developers
  memory stats [<days>]   What the ledger says about real use here: sessions, first-screen size, validity, closures
  memory gc --dry-run     Read-only reference inventory; no deletion or archive application
  memory close [--carry-over]  Mark this work finished; the next session here starts fresh (open obligations need --carry-over)
  memory prune [--keep N] [--dry-run]  Move superseded capsules (beyond the newest N per workspace) to archive/; nothing is deleted
  mcp                Serve the same memory as MCP tools over stdio (memory_start / memory_save / …)
  start      Project verified work memory (machine form: --json)
  help       Show this help

Options:
  --prefix <dir>    Install prefix (default: $CORD_PLG_PREFIX or ~/.cord-plg)
  --verbose         Print installation engineering fields
  --json            Print one machine-readable result object
  --lang zh|en      UI language
  --user            Accepted for compatibility; human output is already default
EOF
}

usage_checkpoint_create() {
  if [ "$LANG_CODE" = zh ]; then
    cat <<'EOF'
用法：cord-plg checkpoint create

把当前 Git 工作区保存为另一兼容 Agent 可读取的有界编码续做点。
只写入 PLG 续做记忆，不执行外部操作。命令不需要参数；Agent
可以通过标准输入附带一段不超过 8192 字节的 UTF-8 摘要（纯文本，或含
objective/constraints/stage/unresolved/evidenceRefs/next 的 JSON 对象），否则 PLG 使用
通用续做说明。

接收方运行：`cord-plg --json start`

EOF
    return
  fi
  cat <<'EOF'
Usage: cord-plg checkpoint create

Save the current Git workspace as a bounded coding continuation for another
compatible Agent. It only writes PLG continuation memory and executes no
external action. An Agent may pipe one UTF-8 summary (at most 8192 bytes; plain text,
or a JSON object with objective/constraints/stage/unresolved/evidenceRefs/next) to
standard input; otherwise PLG uses a generic continuation instruction.

Receiver: run `cord-plg --json start` from any compatible Agent.

EOF
}

VERBOSE=0
JSON_MODE=0
LANG_ARG=
LANG_CODE=en

json_string() {
  # All values emitted by this CLI are single-line facts.  Escape the JSON
  # metacharacters here so --json also works when Python itself is unavailable.
  # Defensive normalization prevents a hostile tool's multi-line --version
  # output from turning one result object into invalid JSON.
  escaped=$(printf '%s' "$1" | tr '\n\r' '  ' | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/	/\\t/g')
  printf '"%s"' "$escaped"
}

failure_details() {
  FAILURE_REASON=$1
  FAILURE_NEXT="human_action_required: ask the sender for a new complete pack"
  FAILURE_HUMAN_ACTION_REQUIRED=true
  case "$FAILURE_REASON" in
    "sqlite session store requires the supported native path; sqlite-v1 refuses legacy Python compatibility and file-layout management")
      FAILURE_NEXT="use the supported native path; this compatibility or file-layout management path is unavailable"
      FAILURE_HUMAN_ACTION_REQUIRED=false
      ;;
    *"unexpected argument"*|*"requires a path"*|*"--lang must be"*|*"retired"*|*"unknown command"*)
      FAILURE_NEXT="cord-plg help"
      FAILURE_HUMAN_ACTION_REQUIRED=false
      ;;
    *"prefix does not exist"*|*"ready marker is absent"*|*"install did not finish"*)
      FAILURE_NEXT="./install"
      FAILURE_HUMAN_ACTION_REQUIRED=false
      ;;
    *"python3"*)
      FAILURE_NEXT="human_action_required: install python3, then run ./install again"
      ;;
    *"checkpoint module"*)
      FAILURE_NEXT="human_action_required: reinstall from the pack"
      ;;
  esac
}

json_emit() {
  command=$1
  result=$2
  reason=$3
  next=$4
  human_action_required=$5
  printf '{"command":'
  json_string "$command"
  printf ',"result":'
  json_string "$result"
  printf ',"reason":'
  json_string "$reason"
  printf ',"next":'
  json_string "$next"
  printf ',"human_action_required":%s' "$human_action_required"
  if [ -n "${PREFIX:-}" ]; then
    printf ',"prefix":'
    json_string "$PREFIX"
  fi
  if [ -n "${READY_CLASS:-}" ]; then
    printf ',"ready_class":'
    json_string "$READY_CLASS"
  fi
  case "$command" in
    install|doctor)
      printf ',"loading_points":'
      if [ -n "${PREFIX:-}" ] && [ -f "$PREFIX/${PLG_LOADING_POINT_STATE_REL:-loading-points.json}" ] \
        && command -v plg_loading_points_json >/dev/null 2>&1; then
        plg_loading_points_json "$PREFIX/${PLG_LOADING_POINT_STATE_REL:-loading-points.json}"
      else
        printf '[]'
      fi
      ;;
  esac
  case "$command" in
    doctor)
      for field in \
        checkpoint_store_read_ready \
        checkpoint_store_write_ready \
        checkpoint_store_write_probe \
        checkpoint_store_probe_result \
        checkpoint_store_probe_reason \
        checkpoint_store_scope \
        checkpoint_store_cleanup \
        host_sandbox_permission_required
      do
        eval value=\${$field:-not_available}
        printf ',"%s":' "$field"
        json_string "$value"
      done
      ;;
  esac
  printf '}\n'
}

json_success() {
  command=$1
  case "$command" in
    install|doctor|status) next="$(human_start_command)" || die failed "required shell command helper is missing from this pack" ;;
    uninstall) next="" ;;
    *) next="" ;;
  esac
  json_emit "$command" pass "command completed" "$next" false
}

json_finish_ok() {
  # Do not rely on EXIT after replacing the install trap inside a function.
  # dash may not fire the replacement trap when the script then returns 0.
  [ "$JSON_MODE" -eq 1 ] || return 0
  trap - EXIT
  json_success "$1"
}

json_exit() {
  exit_code=$?
  if [ "$#" -gt 0 ]; then
    exit_code=$1
  fi
  trap - EXIT
  if [ "$exit_code" -eq 0 ]; then
    command=${CMD:-unknown}
    json_success "$command"
  else
    failure_details "${FAIL_REASON:-command failed}"
    command=${CMD:-unknown}
    json_emit "$command" "${JSON_RESULT:-failed}" "$FAILURE_REASON" "$FAILURE_NEXT" "$FAILURE_HUMAN_ACTION_REQUIRED"
  fi
  exit "$exit_code"
}

humanize_and_print_fail() {
  eng=$1
  failure_details "$eng"
  if [ "$JSON_MODE" -eq 1 ]; then
    return 0
  fi
  if [ "$LANG_CODE" = zh ]; then
    title="✗ Cord 尚未就绪"
    next_prefix="下一步："
    reason_prefix="原因："
  else
    title="✗ Cord is not ready"
    next_prefix="Next: "
    reason_prefix="Reason: "
  fi
  case "$eng" in
    "sqlite session store requires the supported native path; sqlite-v1 refuses legacy Python compatibility and file-layout management")
      if [ "$LANG_CODE" = zh ]; then
        reason="该 SQLite 安装不支持请求的旧 Python 兼容或文件布局管理路径"
        next="请使用受支持的原生路径执行该操作"
      else
        reason="This SQLite installation does not support the requested legacy Python compatibility or file-layout management path"
        next="Use the supported native path for this operation"
      fi
      ;;
    *"retired from standalone Cord PLG"*)
      if [ "$LANG_CODE" = zh ]; then
        reason="该旧 Core/受保护操作入口已从独立版 Cord PLG 移除"
        next="cord-plg help"
      else
        reason="That legacy Core/protected-operation entry point was removed from standalone Cord PLG"
        next="cord-plg help"
      fi
      ;;
    *"legacy Core or protected handoff state is present"*)
      if [ "$LANG_CODE" = zh ]; then
        reason="检测到旧 Core 或受保护 handoff 状态；本版本不迁移也不接管"
        next="human_action_required：请保留原目录并改用空 prefix"
      else
        reason="Legacy Core or protected handoff state is present; this release does not migrate or take it over"
        next="human_action_required: preserve that directory and use an empty prefix"
      fi
      ;;
    *"pack"*|*"digest"*|*"manifest"*|*"product profile"*|*"native"*)
      if [ "$LANG_CODE" = zh ]; then
        reason="安装包不完整或校验失败"
        next="human_action_required：请向发送者获取新的完整安装包"
      else
        reason="The pack is incomplete or failed verification"
        next="human_action_required: ask the sender for a new complete pack"
      fi
      ;;
    *"not installer-owned"*|*"owner marker"*|*"glob delete"*|*"non-directory"*)
      if [ "$LANG_CODE" = zh ]; then
        reason="目标目录不可用或不属于本安装器"
        next="human_action_required：请换一个空目录，或向发送者确认安装包"
      else
        reason="That folder is not an installer-owned prefix"
        next="human_action_required: use an empty folder, or ask the sender for a new pack"
      fi
      ;;
    *"python3"*)
      if [ "$LANG_CODE" = zh ]; then
        reason="本机缺少 python3"
        next="human_action_required：请安装 python3 后重试 ./install"
      else
        reason="python3 is required"
        next="human_action_required: install python3, then run ./install again"
      fi
      ;;
    *"checkpoint module"*)
      if [ "$LANG_CODE" = zh ]; then
        reason="续做模块缺失或不完整"
        next="human_action_required：请用安装包重新安装"
      else
        reason="Continuation modules are missing or incomplete"
        next="human_action_required: reinstall from the pack"
      fi
      ;;
    *)
      if [ "$LANG_CODE" = zh ]; then
        reason="安装未能完成安全检查"
        next="human_action_required：请向发送者获取新的完整安装包"
      else
        reason="Safety checks did not pass"
        next="human_action_required: ask the sender for a new complete pack"
      fi
      ;;
  esac
  printf '%s\n%s%s\n%s%s\n' "$title" "$reason_prefix" "$reason" "$next_prefix" "$next"
}

plg_record_save_refusal() {
  # Failure-only path; the handler owning the outcome calls once. Nested
  # checkpoint refusals are not recorded again by their merge/auto caller.
  python3 -S "$SCRIPT_DIR/lib/plg_save_outcome.py" "${PREFIX:-}" \
    "${CORD_PLG_LEDGER_ORIGIN:-checkpoint_create}" "$@" >/dev/null 2>&1 || true
}

die() {
  failure_details "$2"
  if [ "$JSON_MODE" -eq 1 ]; then
    JSON_RESULT=${1:-failed}
    FAIL_REASON=$2
  else
    humanize_and_print_fail "$2"
  fi
  if [ "$VERBOSE" -eq 1 ] && [ "$JSON_MODE" -eq 0 ]; then
    printf 'result: %s\n' "${1:-failed}"
    printf 'reason: %s\n' "$2"
  fi
  exit "${3:-1}"
}

need_python() {
  if ! command -v python3 >/dev/null 2>&1; then
    die blocked "python3 is required to read installation JSON" 2
  fi
}

sha256_file() {
  python3 -S -c 'import hashlib,sys
h=hashlib.sha256()
with open(sys.argv[1],"rb") as f:
    for chunk in iter(lambda: f.read(1024*1024), b""):
        h.update(chunk)
print(h.hexdigest())' "$1"
}

json_get() {
  python3 -S -c 'import json,sys
obj=json.load(open(sys.argv[1]))
key=sys.argv[2]
if key not in obj:
    raise SystemExit("missing key: "+key)
val=obj[key]
if isinstance(val, list):
    print("\n".join(str(x) for x in val))
else:
    print(val)' "$1" "$2"
}

utc_now() {
  python3 -S -c 'from datetime import datetime, timezone; print(datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))'
}

new_install_id() {
  python3 -S -c 'import uuid; print(uuid.uuid4())'
}

has_glob_chars() {
  case "$1" in
    *'*'*|*'?'*|*'['*) return 0 ;;
    *) return 1 ;;
  esac
}

SCRIPT_PATH=$0
# The installer-owned bare command is an exact symlink to this file.  Resolve
# that link before deriving the install root; a shim must not make a custom
# prefix silently fall back to ~/.cord-plg.
while [ -L "$SCRIPT_PATH" ]; do
  LINK_TARGET=$(readlink "$SCRIPT_PATH") || break
  case "$LINK_TARGET" in
    /*) SCRIPT_PATH=$LINK_TARGET ;;
    *) SCRIPT_PATH=$(dirname -- "$SCRIPT_PATH")/$LINK_TARGET ;;
  esac
done
# SCRIPT_PATH names the executable (never a trailing directory separator).
# Preserve the same physical-directory resolution without an external dirname.
case "$SCRIPT_PATH" in
  */*) SCRIPT_PARENT=${SCRIPT_PATH%/*}; [ -n "$SCRIPT_PARENT" ] || SCRIPT_PARENT=/ ;;
  *) SCRIPT_PARENT=. ;;
esac
# Preserve the legacy command-substitution trimming for unusual newline paths.
# Ordinary executable paths do not need this external compatibility call.
case "$SCRIPT_PARENT" in
  *'
') SCRIPT_PARENT=$(dirname -- "$SCRIPT_PATH") ;;
esac
SCRIPT_DIR=$(CDPATH= cd -- "$SCRIPT_PARENT" && pwd)
# The merge gate runs in CI, where nothing is installed: no prefix, no store.
if [ "${1:-}" = gate ]; then
  shift
  [ -r "$SCRIPT_DIR/lib/plg-gate.py" ] || { echo "cord-plg: gate module is missing; reinstall from the pack" >&2; exit 2; }
  exec python3 -S "$SCRIPT_DIR/lib/plg-gate.py" "$@"
fi
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
OWNER_NAME=cord-plg-plg-0
READY_REL=ready
OWNER_REL=owner
MANIFEST_REL=manifest.json
PRODUCT_PROFILE_REL=product-profile.json
UI_REL=ui.json

load_prefix_ownership() {
  command -v plg_owned_dir >/dev/null 2>&1 && return 0
  [ -r "$SCRIPT_DIR/lib/plg-prefix-ownership.sh" ] || return 1
  # shellcheck disable=SC1091
  . "$SCRIPT_DIR/lib/plg-prefix-ownership.sh" || return 1
  command -v plg_owned_dir >/dev/null 2>&1
}

load_command_shim() {
  command -v plg_shim_preflight >/dev/null 2>&1 && return 0
  [ -r "$SCRIPT_DIR/lib/plg-command-shim.sh" ] || return 1
  . "$SCRIPT_DIR/lib/plg-command-shim.sh" || return 1
}

load_loading_point_projection() {
  command -v plg_loading_points_apply >/dev/null 2>&1 && return 0
  [ -r "$SCRIPT_DIR/lib/plg-loading-point-projection.sh" ] || return 1
  . "$SCRIPT_DIR/lib/plg-loading-point-projection.sh" || return 1
  command -v plg_loading_points_apply >/dev/null 2>&1
}

load_skill_projection() {
  command -v plg_skill_preflight >/dev/null 2>&1 && return 0
  [ -r "$SCRIPT_DIR/lib/plg-skill-projection.sh" ] || return 1
  . "$SCRIPT_DIR/lib/plg-skill-projection.sh" || return 1
  command -v plg_skill_preflight >/dev/null 2>&1
}

command_shim_matches_install() {
  load_command_shim || return 1
  plg_shim_manifest_owned "$PREFIX" "$PREFIX/$MANIFEST_REL" >/dev/null 2>&1
}

skill_projection_matches_install() {
  load_skill_projection || return 1
  _values=$(plg_skill_manifest_owned "$PREFIX" "$PREFIX/$MANIFEST_REL") || return 1
  _target=$(printf '%s\n' "$_values" | sed -n '1p')
  _id=$(printf '%s\n' "$_values" | sed -n '2p')
  _digest=$(printf '%s\n' "$_values" | sed -n '3p')
  _prefix=$(printf '%s\n' "$_values" | sed -n '4p')
  plg_skill_matches "$_target" "$_id" "$_digest" "$_prefix"
}

# Language is deliberately resolved without Python.  This must happen before
# argument validation and need_python so a persisted Chinese pack never falls
# back to English on an early failure.
EARLY_LANG_ARG=
EARLY_PREFIX_ARG=
early_expect=
for early_arg in "$@"; do
  if [ "$early_expect" = lang ]; then
    EARLY_LANG_ARG=$early_arg
    early_expect=
    continue
  fi
  if [ "$early_expect" = prefix ]; then
    EARLY_PREFIX_ARG=$early_arg
    early_expect=
    continue
  fi
  case "$early_arg" in
    --json) JSON_MODE=1 ;;
    --lang)
      early_expect=lang
      ;;
    --prefix)
      early_expect=prefix
      ;;
    *) ;;
  esac
done

if [ -n "$EARLY_PREFIX_ARG" ]; then
  PREFIX=$EARLY_PREFIX_ARG
elif [ -n "${CORD_PLG_PREFIX:-}" ]; then
  PREFIX=$CORD_PLG_PREFIX
elif [ -f "$REPO_ROOT/owner" ] && grep -q "installer=$OWNER_NAME" "$REPO_ROOT/owner"; then
  PREFIX=$REPO_ROOT
else
  PREFIX=$HOME/.cord-plg
fi

ui_lang_from_file() {
  [ -f "$1" ] || return 1
  # First matching line, zh rule before en on that line, as in the original
  # sed | head parser. Quit in sed itself: no second process on every hook.
  sed -n \
    -e 's/.*"lang"[[:space:]]*:[[:space:]]*"zh".*/zh/' \
    -e 't found' \
    -e 's/.*"lang"[[:space:]]*:[[:space:]]*"en".*/en/' \
    -e 't found' -e 'b' -e ':found' -e 'p' -e 'q' \
    "$1"
}

resolve_lang_early() {
  case "$EARLY_LANG_ARG" in
    zh|en) LANG_CODE=$EARLY_LANG_ARG; return ;;
  esac
  got=$(ui_lang_from_file "$PREFIX/$UI_REL" 2>/dev/null || true)
  case "$got" in zh|en) LANG_CODE=$got; return ;; esac
  pack=${CORD_PLG_PACK_ROOT:-$REPO_ROOT}
  got=$(ui_lang_from_file "$pack/$UI_REL" 2>/dev/null || true)
  case "$got" in zh|en) LANG_CODE=$got; return ;; esac
  loc="${LC_ALL:-}${LC_MESSAGES:-}${LANG:-}"
  case "$loc" in *zh*|*ZH*) LANG_CODE=zh ;; *) LANG_CODE=en ;; esac
}

resolve_lang_early
LANG_RESOLVED_PREFIX=$PREFIX
LANG_RESOLVED_ARG=$EARLY_LANG_ARG

if [ "$JSON_MODE" -eq 1 ]; then
  # EXIT owns the one JSON object.  Do not run command handlers in a shell
  # conditional: that would weaken errexit for unguarded filesystem failures.
  trap json_exit EXIT
fi

PREFIX_ARG=
CMD=
VERBOSE=0
LANG_ARG=
CHECKPOINT_SUB=
MEMORY_SUB=
MEMORY_AUTO=0
MEMORY_MERGE=0
MEMORY_SESSION=
HOOK_EVENT=
MEMORY_TARGET=
MEMORY_EDITS=
CHECKPOINT_HELP=0
FRESH_SEEN=0
PHASE_ARG=
CARRY_OVER_SEEN=0
POLICY_ARG=
AGENT_SEEN=0
HOOK_SEEN=0
USER_SEEN=0

while [ $# -gt 0 ]; do
  case "$1" in
    install|doctor|uninstall|status|help|-h|--help)
      if [ -z "${CMD:-}" ]; then
        CMD=$1
      else
        die failed "unexpected argument: $1"
      fi
      shift
      ;;
    try|action|effect|owner|workspace|ui|loop)
      die failed "$1 is retired from standalone Cord PLG"
      ;;
    workflow)
      if [ -z "${CMD:-}" ]; then
        CMD=workflow
      else
        die failed "unexpected argument: $1"
      fi
      shift
      [ $# -ge 1 ] && [ "$1" = show ] || die failed "workflow requires show"
      shift
      ;;
    hook)
      if [ -z "${CMD:-}" ]; then
        CMD=hook
      else
        die failed "unexpected argument: $1"
      fi
      shift
      [ $# -ge 1 ] || die failed "hook requires post-tool or stop"
      HOOK_EVENT=$1; shift
      case "$HOOK_EVENT" in post-tool|stop|pre-compact|session-start) ;; *) die failed "unknown hook event: $HOOK_EVENT" ;; esac
      ;;
    mcp)
      if [ -z "${CMD:-}" ]; then
        CMD=mcp
      else
        die failed "unexpected argument: $1"
      fi
      shift
      [ $# -eq 0 ] || [ "$1" = serve ] || die failed "mcp takes no arguments (stdio server)"
      [ $# -eq 0 ] || shift
      ;;
    memory)
      if [ -z "${CMD:-}" ]; then
        CMD=memory
      else
        die failed "unexpected argument: $1"
      fi
      shift
      [ $# -ge 1 ] || die failed "memory requires save, ls, show, revoke, rollback, export, stats, close, prune, or gc"
      MEMORY_SUB=$1
      shift
      case "$MEMORY_SUB" in
        ls) ;;
        gc)
          [ $# -eq 1 ] && [ "$1" = --dry-run ] || die failed "memory gc currently requires --dry-run; --apply is not supported"
          shift
          ;;
        save)
          while [ $# -ge 1 ]; do
            case "$1" in
              --auto) MEMORY_AUTO=1; shift ;;
              --merge) MEMORY_MERGE=1; shift ;;
              --session) [ $# -ge 2 ] || die failed "--session requires an id"; MEMORY_SESSION=$2; shift 2 ;;
              *) break ;;
            esac
          done
          ;;
        audit)
          [ $# -ge 2 ] && [ "$1" = --session ] && [ -n "$2" ] || die failed "memory audit requires --session <id>"
          MEMORY_SESSION=$2; shift 2
          ;;
        stats)
          if [ $# -ge 1 ] && [ "${1#-}" = "$1" ]; then MEMORY_TARGET=$1; shift; fi
          ;;
        close)
          while [ $# -ge 1 ]; do
            case "$1" in
              --carry-over) CARRY_OVER_SEEN=1; shift ;;
              *) break ;;
            esac
          done
          ;;
        prune)
          MEMORY_KEEP=10; MEMORY_DRY=0
          while [ $# -ge 1 ]; do
            case "$1" in
              --keep) [ $# -ge 2 ] || die failed "--keep requires a number"; MEMORY_KEEP=$2; shift 2 ;;
              --dry-run) MEMORY_DRY=1; shift ;;
              *) break ;;
            esac
          done
          case "$MEMORY_KEEP" in ''|*[!0-9]*) die failed "--keep requires a number" ;; esac
          ;;
        show|rollback|export)
          if [ $# -ge 1 ] && [ "${1#-}" = "$1" ]; then MEMORY_TARGET=$1; shift; fi
          [ "$MEMORY_SUB" != rollback ] || [ -n "$MEMORY_TARGET" ] || die failed "memory rollback requires a capsule sha"
          ;;
        revoke)
          while [ $# -ge 1 ]; do
            case "$1" in
              --constraint|--unresolved|--objective|--next)
                [ $# -ge 2 ] || die failed "$1 requires a value"
                MEMORY_EDITS="$MEMORY_EDITS${MEMORY_EDITS:+
}${1#--}
$2"
                shift 2
                ;;
              *) break ;;
            esac
          done
          [ -n "$MEMORY_EDITS" ] || die failed "memory revoke requires --constraint N, --unresolved N, --objective <text>, or --next <text>"
          ;;
        *) die failed "unknown memory subcommand: $MEMORY_SUB" ;;
      esac
      ;;
    checkpoint)
      if [ -z "${CMD:-}" ]; then
        CMD=checkpoint
      else
        die failed "unexpected argument: $1"
      fi
      shift
      [ $# -ge 1 ] || die failed "checkpoint requires create"
      case "$1" in
        create)
          CHECKPOINT_SUB=create
          shift
          if [ "${1:-}" = --help ] || [ "${1:-}" = -h ]; then
            CHECKPOINT_HELP=1
            shift
          fi
          ;;
        *)
          die failed "unknown checkpoint subcommand: $1"
          ;;
      esac
      ;;
    start)
      if [ -z "${CMD:-}" ]; then
        CMD=start
      else
        die failed "unexpected argument: $1"
      fi
      shift
      ;;
    --request|--out|--capsule|--sha256)
      die failed "$1 protected handoff parameter is retired from standalone Cord PLG"
      ;;
    --fresh)
      [ "$FRESH_SEEN" -eq 0 ] || die failed "repeated argument: --fresh"
      FRESH_SEEN=1
      shift
      ;;
    --policy)
      [ $# -ge 2 ] || die failed "--policy requires a policy file"
      [ -z "$POLICY_ARG" ] || die failed "repeated argument: --policy"
      POLICY_ARG=$2
      shift 2
      ;;
    --phase)
      [ $# -ge 2 ] || die failed "--phase requires a phase name"
      [ -z "$PHASE_ARG" ] || die failed "repeated argument: --phase"
      PHASE_ARG=$2
      shift 2
      ;;
    --carry-over)
      [ "$CARRY_OVER_SEEN" -eq 0 ] || die failed "repeated argument: --carry-over"
      CARRY_OVER_SEEN=1
      shift
      ;;
    --agent)
      [ "$AGENT_SEEN" -eq 0 ] || die failed "repeated argument: --agent"
      AGENT_SEEN=1
      shift
      ;;
    --hook)
      [ "$HOOK_SEEN" -eq 0 ] || die failed "repeated argument: --hook"
      HOOK_SEEN=1
      AGENT_SEEN=1
      shift
      ;;
    --decision|--consent|--workspace-patch|--proposal-path|--proposal-content|--proposal-old-sha256|--proposal-content-sha256)
      die failed "$1 protected action parameter is retired from standalone Cord PLG"
      ;;
    --from|--pin|--dev-fixture)
      die failed "$1 Core installation option is retired from standalone Cord PLG"
      ;;
    --prefix)
      [ $# -ge 2 ] || die failed "--prefix requires a path"
      PREFIX_ARG=$2
      shift 2
      ;;
    --session-store)
      # The SQLite session store is retired; file sessions are the only store.
      die failed "sqlite_session_store_not_built: the SQLite session store is retired; install without --session-store"
      ;;
    --verbose)
      VERBOSE=1
      shift
      ;;
    --json)
      JSON_MODE=1
      shift
      ;;
    --lang)
      [ $# -ge 2 ] || die failed "--lang requires zh or en"
      LANG_ARG=$2
      shift 2
      ;;
    --user)
      [ "$USER_SEEN" -eq 0 ] || die failed "repeated argument: --user"
      USER_SEEN=1
      shift
      ;;
    *)
      die failed "unexpected argument: $1"
      ;;
  esac
done

if [ "$FRESH_SEEN" -eq 1 ] && [ "${CMD:-}" != start ]; then
  die failed "--fresh is only valid with start"
fi

if [ "$CHECKPOINT_HELP" -eq 1 ]; then
  if [ "$JSON_MODE" -eq 1 ]; then
    trap - EXIT
    json_emit checkpoint_create_help pass \
      "no arguments; optional UTF-8 summary on stdin up to 8192 bytes (plain text or JSON fields); receiver runs cord-plg --json start" "" false
  else
    usage_checkpoint_create
  fi
  exit 0
fi

case "${CMD:-}" in
  ""|help|-h|--help)
    if [ "$JSON_MODE" -eq 1 ]; then
      trap - EXIT
      json_emit help pass "help shown" "" false
    else
      usage
    fi
    exit 0
    ;;
esac

if [ -n "$LANG_ARG" ]; then
  case "$LANG_ARG" in
    zh|en) EARLY_LANG_ARG=$LANG_ARG ;;
    *) die failed "--lang must be zh or en" ;;
  esac
fi
if [ "$JSON_MODE" -eq 1 ]; then
  # JSON is an exclusive presentation mode; it takes precedence over verbose.
  VERBOSE=0
fi

if [ -n "$PREFIX_ARG" ]; then
  PREFIX=$PREFIX_ARG
elif [ -n "${CORD_PLG_PREFIX:-}" ]; then
  PREFIX=$CORD_PLG_PREFIX
elif [ -f "$REPO_ROOT/owner" ] && grep -q "installer=$OWNER_NAME" "$REPO_ROOT/owner"; then
  PREFIX=$REPO_ROOT
else
  PREFIX=$HOME/.cord-plg
fi

# The early scan already consumed all --lang/--prefix arguments. Reuse its
# request-local result if the full parse selected the same inputs.
if [ "$PREFIX" != "$LANG_RESOLVED_PREFIX" ] || [ "$LANG_ARG" != "$LANG_RESOLVED_ARG" ]; then
  resolve_lang_early
fi

if [ -n "${CORD_PLG_PIN:-}" ]; then
  die failed "CORD_PLG_PIN Core installation override is retired from standalone Cord PLG"
fi
if [ "${CMD:-}" = mcp ] && [ "${CORD_PLG_MCP_TOOLS:-core}" = full ]; then
  die failed "full MCP is retired from standalone Cord PLG; use the default memory tools"
fi

abs_path() {
  # os.path.abspath without an interpreter: absolute stays, relative joins $PWD;
  # no symlink resolution, no existence check (same as abspath).
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$PWD" "${1#./}" ;;
  esac
}

PREFIX=$(abs_path "$PREFIX")
if has_glob_chars "$PREFIX"; then
  die failed "prefix path must not contain glob characters"
fi

if [ -r "$SCRIPT_DIR/lib/plg-native-dispatch.sh" ]; then
  . "$SCRIPT_DIR/lib/plg-native-dispatch.sh"
  plg_native_dispatch
elif [ -e "$SCRIPT_DIR/cord-plg-native.sha256" ] || [ -L "$SCRIPT_DIR/cord-plg-native.sha256" ] \
  || [ -e "$SCRIPT_DIR/cord-plg-native" ] || [ -L "$SCRIPT_DIR/cord-plg-native" ] \
  || [ -e "$SCRIPT_DIR/cord-plg-bootstrap" ] || [ -L "$SCRIPT_DIR/cord-plg-bootstrap" ] \
  || [ -e "$SCRIPT_DIR/cord-plg-bootstrap.sha256" ] || [ -L "$SCRIPT_DIR/cord-plg-bootstrap.sha256" ] \
  || { [ -f "$REPO_ROOT/manifest.json" ] && grep -Eq '"native_(hotpath|bootstrap)_sha256"' "$REPO_ROOT/manifest.json"; }; then
  die failed "native dispatcher is missing; reinstall from the pack"
fi

# A SQLite session prefix cannot fall through to a Python session writer or
# file-layout management command. MCP tools call the admitted CLI themselves;
# capsule resources still read the unchanged checkpoint store in this slice.
SQLITE_STORE_EVIDENCE=0
if { [ -e "$PREFIX/sessions" ] && [ ! -d "$PREFIX/sessions" ]; } \
  || [ -L "$PREFIX/sessions" ] \
  || [ -e "$PREFIX/session-state.sqlite3" ] || [ -L "$PREFIX/session-state.sqlite3" ] \
  || [ -e "$PREFIX/session-state.sqlite3-wal" ] || [ -L "$PREFIX/session-state.sqlite3-wal" ] \
  || [ -e "$PREFIX/session-state.sqlite3-shm" ] || [ -L "$PREFIX/session-state.sqlite3-shm" ] \
  || [ -e "$PREFIX/session-state.sqlite3-journal" ] || [ -L "$PREFIX/session-state.sqlite3-journal" ] \
  || [ -L "$PREFIX/manifest.json" ] \
  || { [ -f "$PREFIX/manifest.json" ] && grep -q '"session_store"' "$PREFIX/manifest.json"; }; then
  SQLITE_STORE_EVIDENCE=1
  case "$CMD" in
    install|doctor|status|mcp|help|-h|--help) ;;
    *) die failed "sqlite session store requires the supported native path; sqlite-v1 refuses legacy Python compatibility and file-layout management" ;;
  esac
fi

# Native hot calls never return above and enforce the same no-Core guard in
# Rust. Only the cold/Python compatibility path pays for this process.
need_python
load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
# `install` over an installer-owned prefix is the one exception: it never reads
# or adopts retired Core material, it moves it (with the rest of the old
# install) whole into a kept backup and carries only the runtime's own state.
if [ "$CMD" != install ] && ! plg_no_core_state "$PREFIX"; then
  die failed "legacy Core or protected handoff state is present; migration is not supported"
fi

print_kv() {
  if [ "$VERBOSE" -eq 0 ] || [ "$JSON_MODE" -eq 1 ]; then
    return 0
  fi
  printf '%s: %s\n' "$1" "$2"
}

resolve_lang() {
  if [ -n "$LANG_ARG" ]; then
    case "$LANG_ARG" in
      zh|en) LANG_CODE=$LANG_ARG; return ;;
      *) die failed "--lang must be zh or en" ;;
    esac
  fi
  if [ -f "$PREFIX/$UI_REL" ]; then
    got=$(ui_lang_from_file "$PREFIX/$UI_REL" 2>/dev/null || true)
    case "$got" in zh|en) LANG_CODE=$got; return ;; esac
  fi
  pack=${CORD_PLG_PACK_ROOT:-$REPO_ROOT}
  if [ -f "$pack/$UI_REL" ]; then
    got=$(ui_lang_from_file "$pack/$UI_REL" 2>/dev/null || true)
    case "$got" in zh|en) LANG_CODE=$got; return ;; esac
  fi
  loc="${LC_ALL:-}${LC_MESSAGES:-}${LANG:-}"
  case "$loc" in
    *zh*|*ZH*) LANG_CODE=zh; return ;;
  esac
  LANG_CODE=en
}

write_ui() {
  python3 -S -c 'import json,sys
json.dump({"lang": sys.argv[1]}, open(sys.argv[2], "w"))
' "$LANG_CODE" "$1/$UI_REL"
}

human_cli_path() {
  prefix_real=$(python3 -S -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$PREFIX")
  default_real=$(python3 -S -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$HOME/.cord-plg")
  if [ "$prefix_real" = "$default_real" ]; then
    printf '%s\n' '~/.cord-plg/bin/cord-plg'
  else
    printf '%s\n' "$PREFIX/bin/cord-plg"
  fi
}

human_start_command() {
  printf '%s\n' 'cord-plg start'
}

print_install_ok() {
  [ "$JSON_MODE" -eq 0 ] || return 0
  next=$(human_start_command) || die failed "required shell command helper is missing from this pack"
  if [ "$LANG_CODE" = zh ]; then
    printf '%s\n%s\n\n%s\n%s%s\n' \
      "✓ Cord 安装完成" \
      "✓ 安全检查通过" \
      "没有启动网络、后台服务或真实任务。" \
      "下一步：" "$next"
  else
    printf '%s\n%s\n\n%s\n%s%s\n' \
      "✓ Cord is installed" \
      "✓ Safety checks passed" \
      "No network, background service, or real task was started." \
      "Next: " "$next"
  fi
}

print_doctor_ok() {
  [ "$JSON_MODE" -eq 0 ] || return 0
  next=$(human_start_command) || die failed "required shell command helper is missing from this pack"
  if [ "$LANG_CODE" = zh ]; then
    printf '%s\n%s%s\n' "✓ Cord 仍处于就绪状态" "下一步：" "$next"
  else
    printf '%s\n%s%s\n' "✓ Cord is still ready" "Next: " "$next"
  fi
}

print_status_ok() {
  [ "$JSON_MODE" -eq 0 ] || return 0
  next=$(human_start_command) || die failed "required shell command helper is missing from this pack"
  if [ "$LANG_CODE" = zh ]; then
    printf '%s\n%s%s\n' "✓ Cord 已安装" "下一步：" "$next"
  else
    printf '%s\n%s%s\n' "✓ Cord is installed" "Next: " "$next"
  fi
}

print_uninstall_ok() {
  [ "$JSON_MODE" -eq 0 ] || return 0
  if [ "$LANG_CODE" = zh ]; then
    printf '%s\n' "✓ 已移除此安装"
  else
    printf '%s\n' "✓ This install was removed"
  fi
}

owned_dir() {
  plg_owned_dir "$1"
}

owner_install_id() {
  plg_owner_install_id "$1"
}

write_owner() {
  dir=$1
  id=$2
  cat > "$dir/$OWNER_REL" <<EOF
kind=cord-plg-prefix
installer=$OWNER_NAME
stage=plg-0
install_id=$id
EOF
}

write_ready() {
  dir=$1
  class=$2
  cat > "$dir/$READY_REL" <<EOF
kind=cord-plg-ready
class=$class
EOF
}

ready_class() {
  if [ -f "$1/$READY_REL" ]; then
    awk -F= '$1=="class" {print $2; exit}' "$1/$READY_REL"
  fi
}

safe_rm_owned_exact() {
  dir=$1
  expected_id=${2:-}
  if has_glob_chars "$dir"; then
    die failed "refusing glob delete: $dir"
  fi
  [ -e "$dir" ] || return 0
  [ -d "$dir" ] || die failed "refusing to delete non-directory $dir"
  owned_dir "$dir" || die failed "refusing to delete $dir because it is not installer-owned"
  if [ -n "$expected_id" ]; then
    got=$(owner_install_id "$dir")
    if [ "$got" != "$expected_id" ]; then
      die failed "refusing to delete $dir; install_id $got does not match $expected_id"
    fi
  fi
  rm -rf -- "$dir"
}

drop_ready() {
  rm -f "$PREFIX/$READY_REL"
}

doctor_fail() {
  FAIL_REASON=$1
  # A doctor may revoke readiness only after this invocation has proved that
  # the prefix is this standalone product and is owned by this install. An old
  # or unknown manifest must remain byte-for-byte untouched.
  if [ "${DOCTOR_CAN_INVALIDATE_READY:-0}" -eq 1 ]; then
    drop_ready
  fi
  humanize_and_print_fail "$1"
  print_kv ready failed
  print_kv reason "$1"
  return 1
}

product_profile_valid() {
  python3 -S -c 'import json,sys
obj=json.load(open(sys.argv[1], encoding="utf-8"))
want={"kind":"cord-plg-product-profile","version":1,"profile":"standalone-v1"}
if type(obj) is not dict or obj != want:
    raise SystemExit("product profile must exactly match standalone-v1 schema")
' "$1"
}

native_product_profile_matches() {
  [ "$("$1" --product-profile 2>/dev/null)" = standalone-v1 ]
}

standalone_identity_owned() {
  python3 -S -c 'import json,sys
profile=json.load(open(sys.argv[1], encoding="utf-8"))
manifest=json.load(open(sys.argv[2], encoding="utf-8"))
want_profile={"kind":"cord-plg-product-profile","version":1,"profile":"standalone-v1"}
if type(profile) is not dict or profile != want_profile:
    raise SystemExit("installed product profile mismatch")
want={
  "kind":"cord-plg-install-manifest",
  "installer":"cord-plg-plg-0",
  "install_id":sys.argv[3],
  "product_profile":"standalone-v1",
}
if type(manifest) is not dict:
    raise SystemExit("manifest must be an object")
for key,value in want.items():
    if manifest.get(key) != value:
        raise SystemExit("manifest %s mismatch" % key)
' "$PREFIX/$PRODUCT_PROFILE_REL" "$PREFIX/$MANIFEST_REL" "$(owner_install_id "$PREFIX")"
}

standalone_metadata_matches() {
  python3 -S -c 'import json,sys
import re
profile=json.load(open(sys.argv[1], encoding="utf-8"))
manifest=json.load(open(sys.argv[2], encoding="utf-8"))
want_profile={"kind":"cord-plg-product-profile","version":1,"profile":"standalone-v1"}
if type(profile) is not dict or profile != want_profile:
    raise SystemExit("installed product profile mismatch")
want={
  "kind":"cord-plg-install-manifest",
  "installer":"cord-plg-plg-0",
  "install_id":sys.argv[3],
  "ready_class":"standalone",
  "product_profile":"standalone-v1",
}
if type(manifest) is not dict:
    raise SystemExit("manifest must be an object")
for key,value in want.items():
    if manifest.get(key) != value:
        raise SystemExit("manifest %s mismatch" % key)
for key in ("native_hotpath_sha256","native_bootstrap_sha256"):
    if not re.fullmatch(r"[0-9a-f]{64}", str(manifest.get(key,""))):
        raise SystemExit("manifest %s missing or invalid" % key)
' "$PREFIX/$PRODUCT_PROFILE_REL" "$PREFIX/$MANIFEST_REL" "$(owner_install_id "$PREFIX")"
}

doctor_checks() {
  FAIL_REASON="doctor checks did not pass"
  DOCTOR_CAN_INVALIDATE_READY=0
  READY_CLASS=standalone
  print_kv doctor_mode standalone
  if [ ! -d "$PREFIX" ]; then
    FAIL_REASON="prefix does not exist"
    humanize_and_print_fail "prefix does not exist"
    print_kv ready failed
    print_kv reason "prefix does not exist"
    return 1
  fi
  load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
  if ! owned_dir "$PREFIX"; then
    FAIL_REASON="prefix is not installer-owned; refusing to treat it as ready"
    humanize_and_print_fail "prefix is not installer-owned; refusing to treat it as ready"
    print_kv ready failed
    print_kv reason "prefix is not installer-owned; refusing to treat it as ready"
    return 1
  fi
  if [ ! -f "$PREFIX/$READY_REL" ]; then
    FAIL_REASON="install did not finish; ready marker is absent"
    humanize_and_print_fail "install did not finish; ready marker is absent"
    print_kv ready failed
    print_kv reason "install did not finish; ready marker is absent"
    return 1
  fi
  if [ ! -f "$PREFIX/$MANIFEST_REL" ] || [ ! -f "$PREFIX/$PRODUCT_PROFILE_REL" ] \
    || [ ! -x "$PREFIX/bin/cord-plg" ]; then
    doctor_fail "installed standalone product profile, CLI, or manifest is missing"
    return 1
  fi
  if ! identity_err=$(standalone_identity_owned 2>&1); then
    doctor_fail "standalone identity is not owned by this install: $identity_err"
    return 1
  fi
  DOCTOR_CAN_INVALIDATE_READY=1
  persisted=$(ready_class "$PREFIX")
  manifest_class=$(json_get "$PREFIX/$MANIFEST_REL" ready_class 2>/dev/null || true)
  print_kv persisted_ready_class "${persisted:-missing}"
  print_kv manifest_ready_class "${manifest_class:-missing}"
  if [ -z "$persisted" ] || [ -z "$manifest_class" ]; then
    doctor_fail "ready class is missing from ready file or manifest"
    return 1
  fi
  if [ "$persisted" != "$manifest_class" ]; then
    doctor_fail "ready file class and manifest.ready_class disagree"
    return 1
  fi
  if [ "$persisted" != standalone ]; then
    doctor_fail "ready class is not standalone"
    return 1
  fi
  if ! ident_err=$(standalone_metadata_matches 2>&1); then
    doctor_fail "standalone manifest/profile mismatch: $ident_err"
    return 1
  fi
  native_manifest_sha=$(json_get "$PREFIX/$MANIFEST_REL" native_hotpath_sha256 2>/dev/null || true)
  bootstrap_manifest_sha=$(json_get "$PREFIX/$MANIFEST_REL" native_bootstrap_sha256 2>/dev/null || true)
  if ! plg_native_verify "$PREFIX/bin" || [ "$_native_expected" != "$native_manifest_sha" ]; then
    print_kv rust_hot_path absent
    doctor_fail "installed native hot-path artifact or manifest digest is invalid"
    return 1
  fi
  print_kv rust_hot_path present
  print_kv native_hotpath_sha256 "$native_manifest_sha"
  if ! plg_native_verify "$PREFIX/bin" cord-plg-bootstrap || [ "$_native_expected" != "$bootstrap_manifest_sha" ]; then
    doctor_fail "installed native bootstrap artifact or manifest digest is invalid"
    return 1
  fi
  if ! "$PREFIX/bin/cord-plg-bootstrap" --check >/dev/null 2>&1; then
    doctor_fail "installed native bootstrap metadata is invalid"
    return 1
  fi
  if ! native_product_profile_matches "$PREFIX/bin/cord-plg-native"; then
    doctor_fail "installed native artifact does not implement standalone-v1"
    return 1
  fi
  print_kv native_bootstrap_sha256 "$bootstrap_manifest_sha"
  session_store=$(json_get "$PREFIX/$MANIFEST_REL" session_store 2>/dev/null || true)
  if [ "$SQLITE_STORE_EVIDENCE" -eq 1 ] || [ -n "$session_store" ]; then
    # Older opt-in installs: the SQLite session store is retired. Its data is
    # kept untouched and refused, never read as file sessions.
    doctor_fail "this installation uses the retired SQLite session store; its data is kept but not served"
    return 1
  fi
  if ! command_shim_matches_install; then
    doctor_fail "installer-owned cord-plg command is missing or does not match this install"
    return 1
  fi
  if ! skill_projection_matches_install; then
    doctor_fail "installer-owned Cord PLG skill is missing or does not match this install"
    return 1
  fi
  if [ ! -f "$PREFIX/bin/lib/plg-checkpoint-ready.sh" ]; then
    doctor_fail "checkpoint module is missing; reinstall from the pack"
    return 1
  fi
  # shellcheck disable=SC1091
  . "$PREFIX/bin/lib/plg-checkpoint-ready.sh"
  if ! plg_checkpoint_load "$PREFIX/bin"; then
    doctor_fail "checkpoint module is missing; reinstall from the pack"
    return 1
  fi
  probe_json=$(plg_checkpoint_store_probe "$PREFIX" 2>/dev/null) || probe_json=
  if [ -z "$probe_json" ]; then
    CHECKPOINT_STORE_READ_READY=not_available
    CHECKPOINT_STORE_WRITE_READY=failed
    CHECKPOINT_STORE_WRITE_PROBE=failed
    CHECKPOINT_STORE_PROBE_RESULT=failed
    CHECKPOINT_STORE_PROBE_REASON=checkpoint_storage_unavailable_or_invalid
    CHECKPOINT_STORE_SCOPE="$PREFIX/workspace-checkpoints"
    CHECKPOINT_STORE_CLEANUP=unknown
    HOST_SANDBOX_PERMISSION_REQUIRED=not_available
  else
    eval "$(python3 -S - "$probe_json" <<'PY'
import json, shlex, sys
obj=json.loads(sys.argv[1])
for source, target in (
    ("checkpoint_store_read_ready", "CHECKPOINT_STORE_READ_READY"),
    ("checkpoint_store_write_ready", "CHECKPOINT_STORE_WRITE_READY"),
    ("checkpoint_store_write_probe", "CHECKPOINT_STORE_WRITE_PROBE"),
    ("checkpoint_store_probe_result", "CHECKPOINT_STORE_PROBE_RESULT"),
    ("checkpoint_store_probe_reason", "CHECKPOINT_STORE_PROBE_REASON"),
    ("checkpoint_store_scope", "CHECKPOINT_STORE_SCOPE"),
    ("checkpoint_store_cleanup", "CHECKPOINT_STORE_CLEANUP"),
    ("host_sandbox_permission_required", "HOST_SANDBOX_PERMISSION_REQUIRED"),
):
    print("%s=%s" % (target, shlex.quote(str(obj.get(source, "not_available")))))
PY
)"
  fi
  checkpoint_store_read_ready=$CHECKPOINT_STORE_READ_READY
  checkpoint_store_write_ready=$CHECKPOINT_STORE_WRITE_READY
  checkpoint_store_write_probe=$CHECKPOINT_STORE_WRITE_PROBE
  checkpoint_store_probe_result=$CHECKPOINT_STORE_PROBE_RESULT
  checkpoint_store_probe_reason=$CHECKPOINT_STORE_PROBE_REASON
  checkpoint_store_scope=$CHECKPOINT_STORE_SCOPE
  checkpoint_store_cleanup=$CHECKPOINT_STORE_CLEANUP
  host_sandbox_permission_required=$HOST_SANDBOX_PERMISSION_REQUIRED
  print_kv checkpoint_store_read_ready "$checkpoint_store_read_ready"
  print_kv checkpoint_store_write_ready "$checkpoint_store_write_ready"
  print_kv checkpoint_store_write_probe "$checkpoint_store_write_probe"
  print_kv checkpoint_store_probe_result "$checkpoint_store_probe_result"
  print_kv checkpoint_store_probe_reason "$checkpoint_store_probe_reason"
  print_kv checkpoint_store_scope "$checkpoint_store_scope"
  print_kv checkpoint_store_cleanup "$checkpoint_store_cleanup"
  print_kv host_sandbox_permission_required "$host_sandbox_permission_required"
  # Loading points are a projection, not readiness: report each, never fail doctor on them.
  if load_loading_point_projection && [ -f "$PREFIX/$PLG_LOADING_POINT_STATE_REL" ]; then
    plg_loading_points_check "$PREFIX/$PLG_LOADING_POINT_STATE_REL" 2>/dev/null | while read -r lp_name lp_status lp_detail; do
      print_kv "loading_point_$lp_name" "$lp_status ($lp_detail)"
    done
  fi
  print_kv ready pass
  print_kv ready_class "$persisted"
  return 0
}

cmd_status() {
  print_kv command status
  print_kv prefix "$PREFIX"
  if [ -d "$PREFIX" ]; then
    print_kv prefix_exists pass
  else
    FAIL_REASON="prefix does not exist"
    humanize_and_print_fail "prefix does not exist"
    print_kv prefix_exists failed
    print_kv result failed
    return 1
  fi
  load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
  if owned_dir "$PREFIX"; then
    print_kv owned pass
    print_kv install_id "$(owner_install_id "$PREFIX")"
  else
    FAIL_REASON="prefix is not installer-owned"
    humanize_and_print_fail "prefix is not installer-owned"
    print_kv owned failed
    print_kv result failed
    return 1
  fi
  if [ -f "$PREFIX/$READY_REL" ]; then
    print_kv ready_marker pass
    status_ready_class=$(ready_class "$PREFIX")
    print_kv ready_class "$status_ready_class"
    if [ "$status_ready_class" != standalone ]; then
      FAIL_REASON="ready class is not standalone"
      humanize_and_print_fail "$FAIL_REASON"
      print_kv result failed
      return 1
    fi
  else
    print_kv ready_marker failed
    FAIL_REASON="install did not finish; ready marker is absent"
    humanize_and_print_fail "$FAIL_REASON"
    print_kv result failed
    return 1
  fi
  if ! ident_err=$(standalone_metadata_matches 2>&1); then
    FAIL_REASON="standalone manifest/profile mismatch: $ident_err"
    humanize_and_print_fail "$FAIL_REASON"
    print_kv product_profile failed
    print_kv result failed
    return 1
  fi
  print_kv product_profile standalone-v1
  READY_CLASS=standalone
  if ! command_shim_matches_install; then
    FAIL_REASON="installer-owned cord-plg command is missing or does not match this install"
    humanize_and_print_fail "$FAIL_REASON"
    print_kv shim failed
    print_kv result failed
    return 1
  fi
  print_kv shim pass
  if ! skill_projection_matches_install; then
    FAIL_REASON="installer-owned Cord PLG skill is missing or does not match this install"
    humanize_and_print_fail "$FAIL_REASON"
    print_kv skill failed
    print_kv result failed
    return 1
  fi
  print_kv skill pass
  if [ "$JSON_MODE" -eq 1 ]; then
    json_finish_ok status
    return 0
  fi
  if [ "$VERBOSE" -eq 1 ]; then
    print_kv result pass
  else
    print_status_ok
  fi
}

cmd_doctor() {
  print_kv command doctor
  print_kv prefix "$PREFIX"
  if doctor_checks; then
    next=$(human_start_command) || die failed "required shell command helper is missing from this pack"
    print_kv next "$next"
    if [ "$JSON_MODE" -eq 1 ]; then
      json_finish_ok doctor
      return 0
    fi
    if [ "$VERBOSE" -eq 1 ]; then
      print_kv result pass
    else
      print_doctor_ok
    fi
    return 0
  fi
  print_kv next "./install"
  print_kv result failed
  return 1
}

STAGE=
STAGE_CLEANUP_FAILED=0
stage_cleanup() {
  STAGE_CLEANUP_FAILED=0
  if [ -n "${STAGE:-}" ] && [ -d "$STAGE" ]; then
    if owned_dir "$STAGE"; then
      if ! rm -rf -- "$STAGE"; then
        STAGE_CLEANUP_FAILED=1
      fi
    fi
  fi
}

stage_cleanup_and_json_exit() {
  exit_code=$?
  stage_cleanup
  if [ "$STAGE_CLEANUP_FAILED" -eq 1 ]; then
    JSON_RESULT=failed
    FAIL_REASON="failed to remove installer staging prefix"
    if [ "$exit_code" -eq 0 ]; then
      exit_code=1
    fi
  fi
  json_exit "$exit_code"
}

install_exit_trap() {
  if [ "$JSON_MODE" -eq 1 ]; then
    trap stage_cleanup_and_json_exit EXIT
  else
    trap stage_cleanup EXIT
  fi
}

install_exit_trap_clear_stage() {
  if [ "$JSON_MODE" -eq 1 ]; then
    trap json_exit EXIT
  else
    trap - EXIT
  fi
}

must() {
  if "$@"; then
    return 0
  fi
  die failed "required filesystem operation failed: $1"
}

# Per-install user state carried across an upgrade (everything the runtime
# writes under the prefix). Nothing else of the old install is carried.
UPGRADE_STATE_ITEMS="workspace-checkpoints sessions ledger hook-state archive cache session-state.sqlite3 session-state.sqlite3-wal session-state.sqlite3-shm session-state.sqlite3-journal"

# Swap an assembled STAGE in for an existing owned PREFIX without losing state:
# old prefix -> backup (one rename); state items backup -> stage; stage ->
# prefix. Any failure puts every moved item back and restores the old prefix,
# before the generic stage cleanup could see user state in STAGE.
upgrade_swap() {
  UPGRADE_BACKUP=$PREFIX.previous.$INSTALL_ID
  has_glob_chars "$UPGRADE_BACKUP" && die failed "backup path must not contain glob characters"
  [ ! -e "$UPGRADE_BACKUP" ] && [ ! -L "$UPGRADE_BACKUP" ] || die failed "upgrade backup path already exists"
  mv "$PREFIX" "$UPGRADE_BACKUP" || die failed "could not move the existing install aside; nothing was changed"
  _moved=
  _fail=
  for item in $UPGRADE_STATE_ITEMS; do
    if [ -e "$UPGRADE_BACKUP/$item" ] || [ -L "$UPGRADE_BACKUP/$item" ]; then
      if [ -d "$STAGE/$item" ] && ! rmdir "$STAGE/$item" 2>/dev/null; then _fail=$item; break; fi
      if [ -e "$STAGE/$item" ]; then _fail=$item; break; fi
      if ! mv "$UPGRADE_BACKUP/$item" "$STAGE/$item"; then _fail=$item; break; fi
      _moved="$_moved $item"
    fi
  done
  if [ -z "$_fail" ] && mv "$STAGE" "$PREFIX"; then
    print_kv upgrade_backup "$UPGRADE_BACKUP"
    return 0
  fi
  # Roll back: state first, then the old prefix under its own name.
  for item in $_moved; do
    mv "$STAGE/$item" "$UPGRADE_BACKUP/$item" 2>/dev/null \
      || { _kept=$STAGE; STAGE=; die failed "upgrade failed and state could not be restored: $item is in $_kept; backup is $UPGRADE_BACKUP"; }
  done
  [ -e "$PREFIX" ] || mv "$UPGRADE_BACKUP" "$PREFIX" \
    || die failed "upgrade failed; the previous install is intact at $UPGRADE_BACKUP"
  die failed "upgrade failed while moving ${_fail:-the new install} into place; the previous install was restored unchanged"
}

# After a successful swap, a later publication failure must not delete the
# new prefix (it now holds the user's state): move the state back into the
# backup, restore the backup as the prefix, and drop only the new product.
upgrade_revert() {
  _new=$PREFIX.failed.$INSTALL_ID
  mv "$PREFIX" "$_new" || die failed "$1; could not revert the upgrade, state is in $PREFIX, previous install in $UPGRADE_BACKUP"
  for item in $UPGRADE_STATE_ITEMS; do
    if [ -e "$_new/$item" ] || [ -L "$_new/$item" ]; then
      mv "$_new/$item" "$UPGRADE_BACKUP/$item" \
        || die failed "$1; could not revert the upgrade, $item is in $_new, previous install in $UPGRADE_BACKUP"
    fi
  done
  mv "$UPGRADE_BACKUP" "$PREFIX" || die failed "$1; previous install is intact at $UPGRADE_BACKUP"
  safe_rm_owned_exact "$_new" "$INSTALL_ID"
  die failed "$1; the previous install was restored unchanged"
}

cmd_install() {
  print_kv command install
  print_kv prefix "$PREFIX"
  command -v plg_native_verify >/dev/null 2>&1 && plg_native_verify "$SCRIPT_DIR" \
    || die failed "native hot-path pack artifact is missing or corrupt"
  NATIVE_HOTPATH_SHA256=$_native_expected
  plg_native_verify "$SCRIPT_DIR" cord-plg-bootstrap \
    || die failed "native bootstrap pack artifact is missing or corrupt"
  NATIVE_BOOTSTRAP_SHA256=$_native_expected
  bootstrap_version=$("$SCRIPT_DIR/cord-plg-bootstrap" --version) \
    || die failed "native bootstrap artifact cannot run on this platform"
  case "$bootstrap_version" in
    "cord-plg-bootstrap "*) ;;
    *) die failed "native bootstrap artifact cannot run on this platform" ;;
  esac
  "$SCRIPT_DIR/cord-plg-native" --version >/dev/null \
    || die failed "native hot-path artifact cannot run on this platform"
  native_product_profile_matches "$SCRIPT_DIR/cord-plg-native" \
    || die failed "native hot-path artifact does not implement standalone-v1"

  [ -f "$REPO_ROOT/$PRODUCT_PROFILE_REL" ] \
    || die failed "standalone product profile is missing from this pack"
  product_profile_valid "$REPO_ROOT/$PRODUCT_PROFILE_REL" \
    || die failed "standalone product profile is invalid"
  load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
  load_command_shim || die failed "required user command shim helper is missing from this pack"
  load_skill_projection || die failed "required shared skill projection helper is missing from this pack"

  if [ -e "$PREFIX" ] && [ ! -d "$PREFIX" ]; then
    die failed "prefix exists and is not a directory: $PREFIX"
  fi
  UPGRADE=0
  if [ -d "$PREFIX" ]; then
    occupied=
    for p in "$PREFIX"/* "$PREFIX"/.[!.]*; do
      if [ -e "$p" ] || [ -L "$p" ]; then occupied=$p; break; fi
    done
    if [ -n "$occupied" ]; then
      # Upgrade (2026-09-24): only a prefix this installer owns. The user's
      # state moves into the new install; everything else of the old install
      # (old product files, retired Core material) is kept whole as a backup.
      [ ! -L "$PREFIX" ] && owned_dir "$PREFIX" \
        || die failed "refusing existing nonempty prefix that this installer does not own"
      for item in $UPGRADE_STATE_ITEMS; do
        [ ! -L "$PREFIX/$item" ] || die failed "refusing upgrade: $item is a symlink"
      done
      UPGRADE=1
      if [ -f "$PREFIX/$MANIFEST_REL" ] \
        && [ "$(json_get "$PREFIX/$MANIFEST_REL" session_store 2>/dev/null || true)" = sqlite-v1 ]; then
        UPGRADE_KEEP_SQLITE=1
      fi
      if [ -z "$EARLY_LANG_ARG" ] && [ -f "$PREFIX/$UI_REL" ]; then
        old_lang=$(json_get "$PREFIX/$UI_REL" lang 2>/dev/null || true)
        case "$old_lang" in zh|en) LANG_CODE=$old_lang ;; esac
      fi
      print_kv upgrade "from existing installer-owned prefix"
    fi
  fi

  shim_values=$(plg_shim_preflight "$HOME" "$PATH" "$PREFIX" "$PREFIX/$MANIFEST_REL") \
    || die failed "no safe user command directory is available in PATH; add ~/.local/bin to PATH and retry"
  SHIM=$(printf '%s\n' "$shim_values" | sed -n '1p')
  SHIM_TARGET=$(printf '%s\n' "$shim_values" | sed -n '2p')
  SKILL_SOURCE=$REPO_ROOT/skills/cord-plg/SKILL.md
  [ -f "$SKILL_SOURCE" ] || die failed "This pack does not include the shared Cord PLG skill"
  skill_values=$(plg_skill_preflight "$HOME" "$PREFIX" "$PREFIX/$MANIFEST_REL") \
    || die failed "the shared Agent Skill path is unsafe, foreign, or user-modified; refusing to overwrite it"
  SKILL_DIR=$(printf '%s\n' "$skill_values" | sed -n '1p')
  SKILL_LOCATOR=$(printf '%s\n' "$skill_values" | sed -n '2p')
  SKILL_OWNER_LOCATOR=$(printf '%s\n' "$skill_values" | sed -n '3p')
  READY_CLASS=standalone
  print_kv product_profile standalone-v1
  print_kv ready_class standalone

  INSTALL_ID=$(new_install_id) || die failed "failed to create installer identity"
  STAGE=$PREFIX.staging.$INSTALL_ID
  if has_glob_chars "$STAGE"; then
    die failed "staging path must not contain glob characters"
  fi
  install_exit_trap
  must rm -rf -- "$STAGE"
  must mkdir -p "$STAGE/bin"
  must mkdir -p "$STAGE/workspace-checkpoints"
  must chmod 700 "$STAGE/workspace-checkpoints"
  write_owner "$STAGE" "$INSTALL_ID" || die failed "failed to write installer owner marker"
  must cp "$REPO_ROOT/$PRODUCT_PROFILE_REL" "$STAGE/$PRODUCT_PROFILE_REL"

  must mkdir -p "$STAGE/share/skills/cord-plg"
  must cp "$SKILL_SOURCE" "$STAGE/share/skills/cord-plg/SKILL.md"
  must chmod 600 "$STAGE/share/skills/cord-plg/SKILL.md"
  SKILL_SHA256=$(sha256_file "$STAGE/share/skills/cord-plg/SKILL.md") \
    || die failed "failed to calculate shared skill digest"

  python3 -S -c 'import json,sys
manifest={
  "kind": "cord-plg-install-manifest",
  "installer": sys.argv[1],
  "install_id": sys.argv[2],
  "installed_utc": sys.argv[3],
  "ready_class": "standalone",
  "product_profile": "standalone-v1",
  "command_shim_locator": sys.argv[4],
  "command_shim_target": sys.argv[5],
  "skill_locator": sys.argv[6],
  "skill_owner_locator": sys.argv[7],
  "skill_sha256": sys.argv[8],
}
json.dump(manifest, open(sys.argv[9],"w"), indent=2, sort_keys=True)
' "$OWNER_NAME" "$INSTALL_ID" "$(utc_now)" "$SHIM" "$SHIM_TARGET" "$SKILL_LOCATOR" "$SKILL_OWNER_LOCATOR" "$SKILL_SHA256" "$STAGE/$MANIFEST_REL" || die failed "failed to write install manifest"

  must cp "$SCRIPT_DIR/cord-plg" "$STAGE/bin/cord-plg"
  must cp "$SCRIPT_DIR/cord-plg-native" "$STAGE/bin/cord-plg-native"
  must cp "$SCRIPT_DIR/cord-plg-native.sha256" "$STAGE/bin/cord-plg-native.sha256"
  must chmod 700 "$STAGE/bin/cord-plg-native"
  must chmod 600 "$STAGE/bin/cord-plg-native.sha256"
  plg_native_verify "$STAGE/bin" || die failed "installed native artifact digest mismatch"
  [ "$_native_expected" = "$NATIVE_HOTPATH_SHA256" ] || die failed "native pack changed during install"
  native_product_profile_matches "$STAGE/bin/cord-plg-native" \
    || die failed "installed native artifact does not implement standalone-v1"
  must cp "$SCRIPT_DIR/cord-plg-bootstrap" "$STAGE/bin/cord-plg-bootstrap"
  must cp "$SCRIPT_DIR/cord-plg-bootstrap.sha256" "$STAGE/bin/cord-plg-bootstrap.sha256"
  must chmod 700 "$STAGE/bin/cord-plg-bootstrap"
  must chmod 600 "$STAGE/bin/cord-plg-bootstrap.sha256"
  plg_native_verify "$STAGE/bin" cord-plg-bootstrap || die failed "installed bootstrap digest mismatch"
  [ "$_native_expected" = "$NATIVE_BOOTSTRAP_SHA256" ] || die failed "bootstrap pack changed during install"
  python3 -S - "$STAGE/$MANIFEST_REL" "$NATIVE_HOTPATH_SHA256" "$NATIVE_BOOTSTRAP_SHA256" <<'PY'
import json,sys
with open(sys.argv[1]) as f: manifest=json.load(f)
manifest['native_hotpath_sha256']=sys.argv[2]
manifest['native_bootstrap_sha256']=sys.argv[3]
with open(sys.argv[1], 'w') as f: json.dump(manifest,f,indent=2,sort_keys=True)
PY
  "$STAGE/bin/cord-plg-bootstrap" --check >/dev/null 2>&1 \
    || die failed "installed bootstrap metadata is invalid"
  must chmod +x "$STAGE/bin/cord-plg"
  if [ -d "$SCRIPT_DIR/lib" ]; then
    must mkdir -p "$STAGE/bin/lib"
    for libf in "$SCRIPT_DIR/lib"/*.sh "$SCRIPT_DIR/lib"/*.py; do
      [ -f "$libf" ] || continue
      must cp "$libf" "$STAGE/bin/lib/"
    done
    if [ -d "$SCRIPT_DIR/lib/providers" ]; then
      # basis providers: one file each; the registry (plg-basis.py) loads them by name
      must mkdir -p "$STAGE/bin/lib/providers"
      for pf in "$SCRIPT_DIR/lib/providers"/*.py; do
        [ -f "$pf" ] || continue
        must cp "$pf" "$STAGE/bin/lib/providers/"
      done
    fi
  fi
  # policy packs are read by the renderer from the prefix, so they ship with it
  if [ -d "$SCRIPT_DIR/policies" ]; then
    must mkdir -p "$STAGE/bin/policies"
    for pf in "$SCRIPT_DIR/policies"/*.json; do
      [ -f "$pf" ] || continue
      must cp "$pf" "$STAGE/bin/policies/"
    done
  fi
  # workflow specs are read by the runtime from the prefix, so they ship with it
  if [ -d "$SCRIPT_DIR/verifiers" ]; then
    must mkdir -p "$STAGE/bin/verifiers"
    for vf in "$SCRIPT_DIR/verifiers"/*.json; do [ -f "$vf" ] || continue; must cp "$vf" "$STAGE/bin/verifiers/"; done
  fi
  if [ -d "$SCRIPT_DIR/workflows" ]; then
    must mkdir -p "$STAGE/bin/workflows"
    for wff in "$SCRIPT_DIR/workflows"/*.json; do
      [ -f "$wff" ] || continue
      must cp "$wff" "$STAGE/bin/workflows/"
    done
  fi
  write_ui "$STAGE" || die failed "failed to persist selected language"
  # An older SQLite install stays marked (and refused) across an upgrade.
  if [ "${UPGRADE_KEEP_SQLITE:-0}" -eq 1 ]; then
    python3 -S - "$STAGE/$MANIFEST_REL" <<'PY'
import json,sys
with open(sys.argv[1]) as f: manifest=json.load(f)
manifest['session_store']='sqlite-v1'
with open(sys.argv[1], 'w') as f: json.dump(manifest, f, indent=2, sort_keys=True)
PY
  fi
  write_ready "$STAGE" "$READY_CLASS" || die failed "failed to write ready marker"

  if [ "$UPGRADE" -eq 1 ]; then
    upgrade_swap
  else
    if [ -d "$PREFIX" ]; then
      rmdir "$PREFIX" || die failed "refusing existing nonempty prefix; migration and reinstall are not supported"
    fi
    must mkdir -p "$(dirname "$PREFIX")"
    must mv "$STAGE" "$PREFIX"
  fi
  STAGE=
  install_exit_trap_clear_stage

  shim_publish_mode=
  if ! plg_shim_publish_verify "$SHIM" "$SHIM_TARGET" "$shim_publish_mode"; then
    [ "$UPGRADE" -eq 0 ] || upgrade_revert "could not publish and verify the installer-owned cord-plg command"
    plg_shim_remove_exact "$SHIM" "$SHIM_TARGET" || true
    safe_rm_owned_exact "$PREFIX" "$INSTALL_ID"
    die failed "could not publish and verify the installer-owned cord-plg command"
  fi
  skill_publish_mode=
  if ! plg_skill_publish_verify "$SKILL_DIR" "$PREFIX/share/skills/cord-plg/SKILL.md" "$INSTALL_ID" "$PREFIX" "$skill_publish_mode"; then
    [ "$UPGRADE" -eq 0 ] || upgrade_revert "could not publish and verify the installer-owned shared Agent Skill"
    plg_skill_remove_exact "$SKILL_DIR" "$INSTALL_ID" "$SKILL_SHA256" "$PREFIX" || true
    plg_shim_remove_exact "$SHIM" "$SHIM_TARGET" || true
    safe_rm_owned_exact "$PREFIX" "$INSTALL_ID"
    die failed "could not publish and verify the installer-owned shared Agent Skill"
  fi

  # Loading points: projection into hosts that already exist under $HOME.
  # Never fatal for the install itself; each point reports its own status.
  if load_loading_point_projection && [ -d "$SCRIPT_DIR/adapters/loading-points" ]; then
    plg_loading_points_apply "$HOME" "$PREFIX" "$INSTALL_ID" "$SCRIPT_DIR/adapters/loading-points" \
      "$PREFIX/$PLG_LOADING_POINT_STATE_REL" 2>/dev/null | while read -r lp_name lp_status lp_detail; do
      print_kv "loading_point_$lp_name" "$lp_status ($lp_detail)"
    done
  fi

  print_kv install_id "$INSTALL_ID"
  print_kv ready pass
  print_kv ready_class standalone
  next="cord-plg start"
  print_kv next "$next"
  print_kv path_hint "not applied automatically; does not grant execution authority"
  if [ "$JSON_MODE" -eq 1 ]; then
    json_finish_ok install
    return 0
  fi
  if [ "$VERBOSE" -eq 1 ]; then
    print_kv result pass
  else
    print_install_ok
  fi
}

cmd_uninstall() {
  print_kv command uninstall
  print_kv prefix "$PREFIX"
  if [ ! -e "$PREFIX" ]; then
    print_kv result pass
    print_kv reason "prefix already absent"
    if [ "$JSON_MODE" -eq 1 ]; then
      json_finish_ok uninstall
      return 0
    fi
    if [ "$VERBOSE" -eq 0 ]; then
      print_uninstall_ok
    fi
    return 0
  fi
  load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
  owned_dir "$PREFIX" || die failed "refusing to delete $PREFIX because it is not installer-owned"
  install_id=$(owner_install_id "$PREFIX")
  [ -n "$install_id" ] || die failed "refusing to delete $PREFIX; owner marker has no install_id"
  standalone_metadata_matches \
    || die failed "refusing to uninstall a non-standalone or invalid prefix; migration is not supported"
  load_command_shim || die failed "required user command shim helper is missing from this install"
  load_skill_projection || die failed "required shared skill projection helper is missing from this install"
  shim_values=$(plg_shim_manifest_owned "$PREFIX" "$PREFIX/$MANIFEST_REL") \
    || die failed "installer-owned cord-plg command is missing or was changed; repair it manually before uninstall"
  SHIM=$(printf '%s\n' "$shim_values" | sed -n '1p')
  SHIM_TARGET=$(printf '%s\n' "$shim_values" | sed -n '2p')
  skill_values=$(plg_skill_manifest_owned "$PREFIX" "$PREFIX/$MANIFEST_REL") \
    || die failed "installer-owned Cord PLG skill is missing or was changed; no files were removed"
  SKILL_DIR=$(printf '%s\n' "$skill_values" | sed -n '1p')
  SKILL_ID=$(printf '%s\n' "$skill_values" | sed -n '2p')
  SKILL_SHA256=$(printf '%s\n' "$skill_values" | sed -n '3p')
  SKILL_PREFIX=$(printf '%s\n' "$skill_values" | sed -n '4p')
  plg_skill_matches "$SKILL_DIR" "$SKILL_ID" "$SKILL_SHA256" "$SKILL_PREFIX" \
    || die failed "installer-owned Cord PLG skill is missing or was changed; no files were removed"
  print_kv install_id "$install_id"
  if load_loading_point_projection; then
    plg_loading_points_remove "$PREFIX/$PLG_LOADING_POINT_STATE_REL" 2>/dev/null | while read -r lp_name lp_status lp_detail; do
      print_kv "loading_point_$lp_name" "$lp_status ($lp_detail)"
    done
  fi
  plg_shim_remove_exact "$SHIM" "$SHIM_TARGET" \
    || die failed "installer-owned cord-plg command changed during uninstall; no files were removed"
  if ! plg_skill_remove_exact "$SKILL_DIR" "$SKILL_ID" "$SKILL_SHA256" "$SKILL_PREFIX"; then
    plg_shim_publish_verify "$SHIM" "$SHIM_TARGET" || true
    die failed "installer-owned Cord PLG skill changed during uninstall; the command shim was restored"
  fi
  safe_rm_owned_exact "$PREFIX" "$install_id"
  if [ -e "$PREFIX" ]; then
    die failed "prefix still exists after uninstall"
  fi
  print_kv removed pass
  print_kv note "did not delete prefix siblings such as .old.* or .staging.*"
  print_kv result pass
  if [ "$JSON_MODE" -eq 1 ]; then
    json_finish_ok uninstall
    return 0
  fi
  if [ "$VERBOSE" -eq 0 ]; then
    print_uninstall_ok
  fi
}

resolve_lang

if [ "$FRESH_SEEN" -eq 1 ] && [ "$CMD" != start ]; then
  die failed "--fresh is only valid with start"
fi

if [ -n "$POLICY_ARG" ]; then
  { [ "$CMD" = start ] && [ "${AGENT_SEEN:-0}" -eq 1 ]; } || die failed "--policy is only valid with start --agent / --hook"
  case "$POLICY_ARG" in /*) ;; *) POLICY_ARG=$PWD/$POLICY_ARG ;; esac
  [ -f "$POLICY_ARG" ] || die failed "policy file not found: $POLICY_ARG"
  CORD_PLG_POLICY=$POLICY_ARG; export CORD_PLG_POLICY
fi
if [ -n "$PHASE_ARG" ] || [ "$CARRY_OVER_SEEN" -eq 1 ]; then
  case "$CMD:${MEMORY_SUB:-}${CHECKPOINT_SUB:-}" in
    memory:save|checkpoint:create|memory:close) ;;
    *) die failed "--phase / --carry-over are only valid with memory save" ;;
  esac
fi
case "$CMD" in
  checkpoint)
    if [ -n "${PREFIX_ARG:-}" ] || [ "$USER_SEEN" -eq 1 ]; then
      die failed "unexpected argument"
    fi
    ;;
  workflow) ;;
  hook) ;;
  mcp)
    if [ "$USER_SEEN" -eq 1 ] || [ "$AGENT_SEEN" -eq 1 ] || [ "$JSON_MODE" -eq 1 ]; then
      die failed "unexpected argument"
    fi
    ;;
  memory)
    if [ "$USER_SEEN" -eq 1 ] || [ "$AGENT_SEEN" -eq 1 ]; then
      die failed "unexpected argument"
    fi
    ;;
  start)
    if [ -n "${PREFIX_ARG:-}" ] || [ "$USER_SEEN" -eq 1 ]; then
      die failed "unexpected argument"
    fi
    if [ "$AGENT_SEEN" -eq 1 ] && { [ "$JSON_MODE" -eq 1 ] || [ "$FRESH_SEEN" -eq 1 ]; }; then
      die failed "--agent is read-only: it cannot be combined with --json or --fresh"
    fi
    ;;
  *)
    if [ "$AGENT_SEEN" -eq 1 ]; then
      die failed "unexpected argument"
    fi
    ;;
esac

if [ "$CMD" = checkpoint ] || [ "$CMD" = start ]; then
  load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
  if [ ! -f "$SCRIPT_DIR/lib/plg-checkpoint-ready.sh" ]; then
    die failed "checkpoint module is missing; reinstall from the pack"
  fi
  # shellcheck disable=SC1091
  . "$SCRIPT_DIR/lib/plg-checkpoint-ready.sh"
  if ! plg_checkpoint_load "$SCRIPT_DIR"; then
    die failed "checkpoint module is missing; reinstall from the pack"
  fi
  if [ "$CMD" = start ] && [ "${AGENT_SEEN:-0}" -eq 1 ]; then
    [ -s "$SCRIPT_DIR/lib/plg-agent-projection.sh" ] || die failed "agent projection module is missing; reinstall from the pack"
    # shellcheck disable=SC1091
    . "$SCRIPT_DIR/lib/plg-agent-projection.sh"
  fi
fi

# A declared CLI save is published by the existing checkpoint function below.
# Bind only an unambiguous session's pre-publisher source prefix to its actual
# successful result; the adapter never decides checkpoint acceptance itself.
plg_manual_checkpoint_create() {
  [ "$#" -eq 4 ] || return 2
  plg_workspace_owned_prefix "$1" || return 1
  _manual_proof=
  case "${CORD_PLG_SKIP_MANUAL_COVERAGE:-0}:${CORD_PLG_LEDGER_ORIGIN:-checkpoint_create}" in
    0:checkpoint_create|0:memory_save|0:memory_save_merge)
      _manual_proof=$(mktemp "${TMPDIR:-/tmp}/plg-manual-coverage.XXXXXX") || _manual_proof=
      if [ -n "$_manual_proof" ]; then
        python3 -S - "$SCRIPT_DIR/lib/plg-session.py" "$1" "$2" "$_manual_proof" <<'PY' >/dev/null 2>&1 || :
import json,os,sys
mod,prefix,workspace,out=sys.argv[1:]
ns={"__name__":"cord_plg_session"}
exec(compile(open(mod,"rb").read(),mod,"exec"),ns)
token=ns["capture_declared"](prefix,workspace)
if token:
    with open(out,"w") as handle: json.dump(token,handle)
PY
      fi
      ;;
  esac
  if plg_workspace_checkpoint_op create "$@"; then _manual_rc=0; else _manual_rc=$?; fi
  if [ "$_manual_rc" -eq 0 ] && [ -n "$_manual_proof" ] && [ -s "$_manual_proof" ]; then
    python3 -S - "$SCRIPT_DIR/lib/plg-session.py" "$1" "$4" "$_manual_proof" <<'PY' >/dev/null 2>&1 || printf '%s\n' 'cord-plg: checkpoint saved; session coverage not confirmed' >&2
import json,re,sys
mod,prefix,result_path,proof_path=sys.argv[1:]
with open(result_path) as handle: result=json.load(handle)
digest=result.get("capsule_sha256")
if isinstance(digest,str) and re.fullmatch(r"sha256:[0-9a-f]{64}",digest):
    ns={"__name__":"cord_plg_session"}
    exec(compile(open(mod,"rb").read(),mod,"exec"),ns)
    with open(proof_path) as handle: token=json.load(handle)
    if not ns["ack_publication"](prefix,token,digest,manual=True): sys.exit(1)
else:
    sys.exit(1)
PY
  fi
  [ -z "$_manual_proof" ] || rm -f "$_manual_proof"
  return "$_manual_rc"
}

plg_manual_checkpoint_install() {
  plg_workspace_checkpoint_create() { plg_manual_checkpoint_create "$@"; }
}

if [ "$CMD" = checkpoint ]; then plg_manual_checkpoint_install; fi

cmd_memory() {
  [ -r "$SCRIPT_DIR/lib/plg-memory.sh" ] || die failed "memory module is missing; reinstall from the pack"
  # shellcheck disable=SC1091
  . "$SCRIPT_DIR/lib/plg-memory.sh"
  _mode=text; [ "$JSON_MODE" -eq 0 ] || _mode=json
  case "$MEMORY_SUB" in
    gc)
      [ -r "$SCRIPT_DIR/lib/plg-memory-gc.py" ] || die failed "GC inventory module is missing; reinstall from the pack"
      trap - EXIT
      python3 -B -S "$SCRIPT_DIR/lib/plg-memory-gc.py" "$PREFIX" "$_mode"; exit $? ;;
    close)
      # close = the current continuation, marked finished, through the ordinary
      # save path (new capsule; old bytes stay). Open obligations need --carry-over.
      trap - EXIT
      _tmp=$(mktemp -d "${TMPDIR:-/tmp}/plg-memory.XXXXXX") || die failed "failed to prepare memory close"
      if ! plg_memory_compose "$PREFIX" "$PWD" "$_mode" >"$_tmp/fields.json" 2>"$_tmp/err"; then
        if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/err"; else python3 -S -c 'import json,sys
try: o=json.load(open(sys.argv[1])); print("memory close: "+str(o.get("reason"))+"\n  next: "+str(o.get("next")))
except Exception: print("memory close: "+open(sys.argv[1]).read().strip())' "$_tmp/err"; fi
        rm -rf "$_tmp"; exit 1
      fi
      python3 -S - "$_tmp/fields.json" "$CARRY_OVER_SEEN" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); o["closed"]=True
if sys.argv[2]=="1": o["carry_over"]=True
json.dump(o,open(sys.argv[1],"w"),ensure_ascii=False)
PY
      set +e
      CORD_PLG_COMPOSED_SAVE=1 CORD_PLG_PREFIX="$PREFIX" CORD_PLG_LEDGER_ORIGIN="${CORD_PLG_LEDGER_ORIGIN:-memory_close}" "$SCRIPT_DIR/cord-plg" --json checkpoint create <"$_tmp/fields.json" >"$_tmp/create.json"
      _rc=$?
      set -e
      if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/create.json"
      else python3 -S -c 'import json,sys;o=json.load(open(sys.argv[1]));print(("memory close: finished; "+o["capsule_sha256"][:19]+" is retained, the next session here starts fresh") if o.get("result")=="pass" else ("memory close: "+str(o.get("reason"))+("\n  next: memory close --carry-over to take open obligations with you" if o.get("reason")=="close_needs_carry_over" else "\n  next: "+str(o.get("next")))))' "$_tmp/create.json"; fi
      rm -rf "$_tmp"; exit "$_rc" ;;
    prune)
      trap - EXIT
      plg_memory_prune "$PREFIX" "$_mode" "$MEMORY_KEEP" "$MEMORY_DRY"; exit $? ;;
    save)
      if [ "$MEMORY_MERGE" -eq 1 ]; then
        # --merge (S3): an incremental agent save. stdin is a partial JSON — any of
        # the five fields, and/or ops: stage_note, unresolved_add[], unresolved_done[]
        # ({index|text, evidence}), constraints_add[], next. Unnamed fields are
        # inherited from the current continuation; provenance says which.
        trap - EXIT
        _tmp=$(mktemp -d "${TMPDIR:-/tmp}/plg-memory.XXXXXX") || die failed "failed to prepare merge save"
        cat >"$_tmp/partial.json"
        if ! plg_memory_compose "$PREFIX" "$PWD" "$_mode" >"$_tmp/base.json" 2>/dev/null; then printf '{}' >"$_tmp/base.json"; fi
        if ! python3 -S - "$_tmp/base.json" "$_tmp/partial.json" "$_tmp/fields.json" >"$_tmp/err.json" <<'PY'
import json,sys
base_p,part_p,out_p=sys.argv[1:]
# The agent's request is limited (as in the native merge); the composed state is not.
if len(open(part_p,"rb").read(8193))>8192:
    print(json.dumps({"command":"memory_save","result":"failed","reason":"summary_too_large"})); sys.exit(1)
try: base=json.load(open(base_p))
except Exception: base={}
try: part=json.load(open(part_p))
except Exception:
    print(json.dumps({"command":"memory_save","result":"failed","reason":"fields_json_invalid","next":"send a JSON object"})); sys.exit(1)
if not isinstance(part,dict):
    print(json.dumps({"command":"memory_save","result":"failed","reason":"fields_json_invalid","next":"send a JSON object"})); sys.exit(1)
FIELDS=("objective","constraints","stage","unresolved","evidenceRefs","next")
OPS=("stage_note","unresolved_add","unresolved_done","constraints_add","phase","carry_over")
unknown=set(part)-set(FIELDS)-set(OPS)
if unknown:
    print(json.dumps({"command":"memory_save","result":"failed","reason":"fields_unknown_key:"+",".join(sorted(unknown)),"next":"use the five fields or stage_note / unresolved_add / unresolved_done / constraints_add / next"})); sys.exit(1)
out={}; prov={}
u=lambda: {"state":"unknown","reason":"not_provided"}
for k in FIELDS:
    if k in part: out[k]=part[k]; prov[k]="declared"
    elif k in base: out[k]=base[k]; prov[k]="inherited"
    else: out[k]=u(); prov[k]="declared"
def as_list(k):
    v=out.get(k)
    return list(v) if isinstance(v,list) else []
if "constraints_add" in part:
    add=part["constraints_add"]
    if not isinstance(add,list) or not all(isinstance(x,str) and x.strip() for x in add):
        print(json.dumps({"command":"memory_save","result":"failed","reason":"field_invalid:constraints_add"})); sys.exit(1)
    out["constraints"]=as_list("constraints")+[x for x in add if x not in as_list("constraints")]; prov["constraints"]="declared"
if "unresolved_add" in part:
    add=part["unresolved_add"]
    if not isinstance(add,list) or not all(isinstance(x,str) and x.strip() for x in add):
        print(json.dumps({"command":"memory_save","result":"failed","reason":"field_invalid:unresolved_add"})); sys.exit(1)
    out["unresolved"]=as_list("unresolved")+[x for x in add if x not in as_list("unresolved")]; prov["unresolved"]="declared"
if "unresolved_done" in part:
    done=part["unresolved_done"]
    if not isinstance(done,list): print(json.dumps({"command":"memory_save","result":"failed","reason":"field_invalid:unresolved_done"})); sys.exit(1)
    cur=as_list("unresolved"); ev=list(out.get("evidenceRefs")) if isinstance(out.get("evidenceRefs"),list) else []
    # selectors name items of the list as it was before this save (indices do not
    # shift); text compares as items are stored (whitespace collapsed, 500
    # characters) ignoring ASCII case, else the one item it is a prefix of (or
    # that is a prefix of it), at least 24 characters — as in the native merge
    key=lambda t: "".join(c.lower() if "A"<=c<="Z" else c for c in " ".join(str(t).split())[:500])
    def find(text):
        for j,x in enumerate(cur):
            if x==text or key(x)==key(text): return j
        w=key(text); hits=[j for j,x in enumerate(cur) if min(len(key(x)),len(w))>=24 and (key(x).startswith(w) or w.startswith(key(x)))]
        return hits[0] if len(hits)==1 else None
    closing=[]
    for d in done:
        # closing an obligation needs evidence: the same rail as the UI and memory close
        if not isinstance(d,dict) or not isinstance(d.get("evidence"),dict) or not str(d["evidence"].get("locator","")).strip():
            print(json.dumps({"command":"memory_save","result":"failed","reason":"evidence_required","next":"each unresolved_done item needs evidence {locator, sha256?, note?}"})); sys.exit(1)
        text=d.get("text") if isinstance(d.get("text"),str) else None
        if "index" in d:
            try: i=int(d["index"])
            except Exception: i=-1
            if not 0<=i<len(cur): print(json.dumps({"command":"memory_save","result":"failed","reason":"index_out_of_range"})); sys.exit(1)
            if text is not None and not (cur[i]==text or key(cur[i])==key(text)):
                print(json.dumps({"command":"memory_save","result":"failed","reason":"unresolved_item_not_found"})); sys.exit(1)
        else:
            i=find(text) if text is not None else None
            if i is None:
                print(json.dumps({"command":"memory_save","result":"failed","reason":"unresolved_item_not_found"})); sys.exit(1)
        if i not in closing: closing.append(i)
        e={"locator":str(d["evidence"]["locator"]).strip()}
        if d["evidence"].get("sha256"): e["sha256"]=d["evidence"]["sha256"]
        if d["evidence"].get("note"): e["note"]=str(d["evidence"]["note"])
        ev.append(e)
    cur=[x for j,x in enumerate(cur) if j not in closing]
    # inherited evidence past 32 keeps the newest (older refs stay in history)
    if "evidenceRefs" not in part and len(ev)>32: ev=ev[-32:]
    out["unresolved"]=cur; out["evidenceRefs"]=ev; prov["unresolved"]="declared"; prov["evidenceRefs"]="declared"
if "stage_note" in part:
    if not isinstance(part["stage_note"],str) or not part["stage_note"].strip():
        print(json.dumps({"command":"memory_save","result":"failed","reason":"field_invalid:stage_note"})); sys.exit(1)
    out["stage"]=part["stage_note"]; prov["stage"]="declared"
out["provenance"]=prov
for k in ("phase","carry_over"):
    if k in part: out[k]=part[k]
json.dump(out,open(out_p,"w"),ensure_ascii=False)
PY
        then
          CORD_PLG_LEDGER_ORIGIN="${CORD_PLG_LEDGER_ORIGIN:-memory_save_merge}" plg_record_save_refusal --response-json "$_tmp/err.json"
          if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/err.json"; else python3 -S -c 'import json,sys
try: o=json.load(open(sys.argv[1])); print("memory save --merge: "+str(o.get("reason"))+("\n  next: "+str(o["next"]) if o.get("next") else ""))
except Exception: print("memory save --merge: invalid input")' "$_tmp/err.json"; fi
          rm -rf "$_tmp"; exit 1
        fi
        set +e
        CORD_PLG_COMPOSED_SAVE=1 CORD_PLG_PREFIX="$PREFIX" CORD_PLG_LEDGER_ORIGIN="${CORD_PLG_LEDGER_ORIGIN:-memory_save_merge}" "$SCRIPT_DIR/cord-plg" --json checkpoint create <"$_tmp/fields.json" >"$_tmp/create.json"
        _rc=$?
        set -e
        if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/create.json"
        else python3 -S -c 'import json,sys;o=json.load(open(sys.argv[1]));print(("memory save --merge: "+o["capsule_sha256"][:19]+" (changed fields declared, the rest inherited)") if o.get("result")=="pass" else ("memory save --merge: "+str(o.get("reason"))+"\n  next: "+str(o.get("next"))))' "$_tmp/create.json"; fi
        rm -rf "$_tmp"; exit "$_rc"
      fi
      if [ "$MEMORY_AUTO" -eq 1 ]; then
        # --auto: the write side without the agent. Durable fields (objective,
        # constraints, unresolved, evidence, next) are inherited from the current
        # continuation; stage says this is a tool-made save; touched_files and the
        # basis are computed as always. With no continuation yet, every field is
        # unknown(auto_save) — still a capsule, still resumable, never a lie.
        trap - EXIT
        _tmp=$(mktemp -d "${TMPDIR:-/tmp}/plg-memory.XXXXXX") || die failed "failed to prepare auto save"
        # S2: the fact half is derived from the session record (what ran, what
        # verification said, what changed since); the knowledge half is inherited.
        # provenance marks each: stage/evidence derived, the rest inherited.
        _sid="${CORD_PLG_SESSION_ID:-$MEMORY_SESSION}"
        if ! plg_memory_compose "$PREFIX" "$PWD" "$_mode" >"$_tmp/base.json" 2>/dev/null; then printf '{}' >"$_tmp/base.json"; fi
        python3 -S - "$_tmp/base.json" "$_tmp/fields.json" "$PREFIX" "$PWD" "$_sid" "${CORD_PLG_AUTO_SAVE_NOTE:-}" "$SCRIPT_DIR/lib/plg-session.py" "$_tmp/coverage.json" <<'PY'
import json,os,sys
base_p,out_p,prefix,cwd,sid,note,mod,coverage_p=sys.argv[1:]
try: base=json.load(open(base_p))
except Exception: base={}
ns={"__name__":"cord_plg_session"}
try: exec(compile(open(mod,"rb").read(),mod,"exec"),ns)
except Exception: ns={}
ws=os.path.realpath(cwd)
if not sid and ns.get("latest_open_session"):
    try: sid=ns["latest_open_session"](prefix,ws) or ""
    except Exception: sid=""
d=None
if sid and ns.get("derive_for_publication"):
    try:
        d,coverage=ns["derive_for_publication"](prefix,sid)
        if d and coverage:
            with open(coverage_p,"w") as handle: json.dump(coverage,handle)
    except Exception: d=None
stage=ns["derived_stage"](d,note or None) if ns.get("derived_stage") else ("auto-save by the tool; "+(note or "no agent save yet"))
ev_derived=ns["derived_evidence"](d) if (d and ns.get("derived_evidence")) else []
u=lambda: {"state":"unknown","reason":"auto_save_no_agent_summary"}
out={}
prov={}
for k in ("objective","constraints","unresolved","next"):
    if k in base: out[k]=base[k]; prov[k]="inherited"
    else: out[k]=u(); prov[k]="derived"
ev=base.get("evidenceRefs") if isinstance(base.get("evidenceRefs"),list) else []
have={(r.get("locator"),r.get("sha256")) for r in ev if isinstance(r,dict)}
for r in ev_derived:
    if (r.get("locator"),r.get("sha256")) not in have: ev.append(r)
out["evidenceRefs"]=ev[-32:]; prov["evidenceRefs"]="derived" if ev_derived else ("inherited" if ev else "derived")
out["stage"]=stage; prov["stage"]="derived"
out["provenance"]=prov
json.dump(out,open(out_p,"w"),ensure_ascii=False)
PY
        set +e
        CORD_PLG_COMPOSED_SAVE=1 CORD_PLG_PREFIX="$PREFIX" CORD_PLG_SKIP_MANUAL_COVERAGE=1 CORD_PLG_LEDGER_ORIGIN="${CORD_PLG_LEDGER_ORIGIN:-auto_save}" "$SCRIPT_DIR/cord-plg" --json checkpoint create <"$_tmp/fields.json" >"$_tmp/create.json"
        _rc=$?
        set -e
        if [ "$_rc" -eq 0 ] && [ -s "$_tmp/coverage.json" ]; then
          python3 -S - "$_tmp/create.json" "$_tmp/coverage.json" "$PREFIX" "$SCRIPT_DIR/lib/plg-session.py" <<'PY' || :
import json,re,sys
reply_p,proof_p,prefix,mod=sys.argv[1:]
try:
    reply=json.load(open(reply_p))
    if reply.get("result") == "pass" and re.fullmatch(r"sha256:[0-9a-f]{64}",str(reply.get("capsule_sha256") or "")):
        ns={"__name__":"cord_plg_session"}
        exec(compile(open(mod,"rb").read(),mod,"exec"),ns)
        if not ns["ack_publication"](prefix,json.load(open(proof_p)),reply["capsule_sha256"]): sys.exit(1)
except Exception:
    sys.exit(1)
PY
        fi
        if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/create.json"
        else python3 -S -c 'import json,sys;o=json.load(open(sys.argv[1]));print(("memory save --auto: "+o["capsule_sha256"][:19]+" (tool-made; durable fields inherited)") if o.get("result")=="pass" else ("memory save --auto: "+str(o.get("reason"))+"\n  next: "+str(o.get("next"))))' "$_tmp/create.json"; fi
        rm -rf "$_tmp"; exit "$_rc"
      fi
      # `memory save` is the canonical spelling of `checkpoint create`: same
      # stdin, same JSON, same lineage. Only the ledger origin differs.
      # same command in-process: no second script start, same output bytes
      CORD_PLG_LEDGER_ORIGIN="${CORD_PLG_LEDGER_ORIGIN:-memory_save}"; export CORD_PLG_LEDGER_ORIGIN
      load_prefix_ownership || die failed "required installer ownership helper is missing from this pack"
      [ -f "$SCRIPT_DIR/lib/plg-checkpoint-ready.sh" ] || die failed "checkpoint module is missing; reinstall from the pack"
      # shellcheck disable=SC1091
      . "$SCRIPT_DIR/lib/plg-checkpoint-ready.sh"
      plg_checkpoint_load "$SCRIPT_DIR" || die failed "checkpoint module is missing; reinstall from the pack"
      plg_manual_checkpoint_install
      CMD=checkpoint; CHECKPOINT_SUB=create; cmd_checkpoint ;;
    ls) trap - EXIT; plg_memory_ls "$PREFIX" "$_mode" "$PWD"; exit $? ;;
    show) trap - EXIT; plg_memory_show "$PREFIX" "$_mode" "$PWD" $MEMORY_TARGET; exit $? ;;
    stats)
      case "${MEMORY_TARGET:-0}" in *[!0-9]*) die failed "memory stats takes an optional number of days" ;; esac
      [ -r "$SCRIPT_DIR/lib/plg-ledger.sh" ] || die failed "ledger module is missing; reinstall from the pack"
      trap - EXIT
      # shellcheck disable=SC1091
      . "$SCRIPT_DIR/lib/plg-ledger.sh"
      CORD_PLG_STATS_CWD="$PWD" plg_ledger_stats "$PREFIX" "$_mode" "${MEMORY_TARGET:-0}"; exit $? ;;
    export)
      trap - EXIT
      [ -r "$SCRIPT_DIR/lib/plg-ledger.sh" ] || die failed "ledger module is missing; reinstall from the pack"
      # shellcheck disable=SC1091
      . "$SCRIPT_DIR/lib/plg-ledger.sh"
      _out=${MEMORY_TARGET:-$PWD/cord-plg-ledger-$(date -u +%Y%m%dT%H%M%SZ).json}
      if _res=$(plg_ledger_export "$PREFIX" "$_out" 2>&1); then
        if [ "$JSON_MODE" -eq 1 ]; then printf '%s\n' "$_res"; else printf 'memory export: %s\n  send this file to the developers; it holds pointers and tags only, workspace paths are hashed\n' "$_out"; fi
        exit 0
      else
        if [ "$JSON_MODE" -eq 1 ]; then printf '{"command":"ledger_export","result":"failed","reason":"export_failed","next":"choose a path that does not exist yet"}\n'; else printf 'memory export: failed (%s)\n' "$(printf %s "$_res" | tail -1)"; fi
        exit 1
      fi ;;
  esac
  trap - EXIT
  # revoke / rollback: compose the new continuation, then write it through the
  # ordinary checkpoint path so lineage, scope and validation all apply.
  _tmp=$(mktemp -d "${TMPDIR:-/tmp}/plg-memory.XXXXXX") || die failed "failed to prepare memory edit"
  set +e
  if [ "$MEMORY_SUB" = rollback ]; then
    plg_memory_compose "$PREFIX" "$PWD" "$_mode" from "$MEMORY_TARGET" >"$_tmp/fields.json" 2>"$_tmp/err"
  else
    # shellcheck disable=SC2086
    printf '%s\n' "$MEMORY_EDITS" | python3 -S -c 'import sys; a=[l.rstrip("\n") for l in sys.stdin]; print("\0".join(a),end="")' >"$_tmp/args"
    _args=$(python3 -S -c 'import sys; print(" ".join(repr(x) for x in open(sys.argv[1]).read().split("\0")))' "$_tmp/args")
    eval "plg_memory_compose \"\$PREFIX\" \"\$PWD\" \"\$_mode\" $_args" >"$_tmp/fields.json" 2>"$_tmp/err"
  fi
  _rc=$?
  set -e
  if [ "$_rc" -ne 0 ]; then
    if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/err"
    else python3 -S -c 'import json,sys
try: o=json.load(open(sys.argv[1])); print("memory: "+str(o.get("reason"))+"\n  next: "+str(o.get("next")))
except Exception: print("memory: "+open(sys.argv[1]).read().strip())' "$_tmp/err"; fi
    rm -rf "$_tmp"; exit 1
  fi
  # the ledger origin names the entry point (memory_revoke / memory_rollback by default; a caller such as the UI may set its own)
  CORD_PLG_COMPOSED_SAVE=1 CORD_PLG_PREFIX="$PREFIX" CORD_PLG_LEDGER_ORIGIN="${CORD_PLG_LEDGER_ORIGIN:-memory_$MEMORY_SUB}" "$SCRIPT_DIR/cord-plg" --json checkpoint create <"$_tmp/fields.json" >"$_tmp/create.json"
  _rc=$?
  if [ "$JSON_MODE" -eq 1 ]; then cat "$_tmp/create.json"
  else python3 -S -c 'import json,sys;o=json.load(open(sys.argv[1]));print(("memory: new continuation "+o["capsule_sha256"][:19]+" is current; previous capsule kept") if o.get("result")=="pass" else ("memory: "+str(o.get("reason"))+"\n  next: "+str(o.get("next"))))' "$_tmp/create.json"; fi
  rm -rf "$_tmp"; exit "$_rc"
}

cmd_mcp() {
  # Cord Memory Runtime over MCP (stdio). The server is a thin JSON-RPC shell
  # around the public CLI contract: every tool call runs cord-plg --json in
  # the named workspace. No port, no daemon, no store access of its own.
  [ -r "$SCRIPT_DIR/lib/plg-mcp.py" ] || die failed "mcp module is missing; reinstall from the pack"
  trap - EXIT
  CORD_PLG_MCP_CLI="$SCRIPT_DIR/cord-plg" CORD_PLG_PREFIX="$PREFIX" \
    CORD_PLG_MCP_VERSION=standalone-v1 \
    exec python3 -S "$SCRIPT_DIR/lib/plg-mcp.py"
}

cmd_hook() {
  # Host events (PostToolUse / Stop): the write side that does not depend on the
  # model. Silent on any failure — a hook must never break the host.
  trap - EXIT
  [ -r "$SCRIPT_DIR/lib/plg-hooks.py" ] || exit 0
  CORD_PLG_HOOK_CLI="$SCRIPT_DIR/cord-plg" CORD_PLG_PREFIX="$PREFIX" \
    exec python3 -S "$SCRIPT_DIR/lib/plg-hooks.py" "$HOOK_EVENT"
}

cmd_workflow() {
  # workflow show: the current capsule's phase, what blocks leaving it, and where
  # it can go — the same adjudicator the save path and the projection use.
  _tmp=$(mktemp -d "${TMPDIR:-/tmp}/plg-workflow.XXXXXX") || die failed "failed to prepare workflow show"
  CORD_PLG_PREFIX="$PREFIX" "$SCRIPT_DIR/cord-plg" --json start >"$_tmp/start.json" 2>/dev/null || true
  trap - EXIT
  python3 -S - "$_tmp/start.json" "$PREFIX" "$PWD" "$JSON_MODE" <<'PY'
import json,os,sys
start,prefix,cwd,json_mode=sys.argv[1:]
prefix=os.path.realpath(prefix)
for f in ("plg-workspace-checkpoint.sh",):
    pass
o=json.load(open(start))
loc=((o.get("continuation") or {}).get("capsule_locator") or "")
d=o.get("active_selection_capsule_sha256") or ""
cap_path=loc[7:] if loc.startswith("file://") else (os.path.join(prefix,"workspace-checkpoints",d[7:],"capsule.json") if d.startswith("sha256:") else None)
out={"command":"workflow_show","result":"pass","workspace":o.get("workspace") or cwd,"workflow":None}
cap=None
if cap_path and os.path.isfile(cap_path):
    try: cap=json.load(open(cap_path,encoding="utf-8"))
    except Exception: cap=None
wf=(cap or {}).get("workflow") if cap else None
if wf:
    mod=os.path.join(prefix,"bin","lib","plg-workflow.py")
    exec(compile(open(mod,"rb").read(),mod,"exec"),globals())
    spec=load_workflow_spec(prefix,wf.get("spec"))
    fields=cap.get("fields") or {}
    names=[p["name"] for p in spec["phases"]] if spec else []
    ph=wf.get("phase"); i=names.index(ph) if ph in names else -1
    nxt=names[i+1] if 0<=i<len(names)-1 else None
    lin=cap.get("lineage") or {}; psha=lin.get("parent_capsule_sha256") or ""
    pf=None
    if psha.startswith("sha256:"):
        try: pf=json.load(open(os.path.join(prefix,"workspace-checkpoints",psha[7:],"capsule.json"),encoding="utf-8")).get("fields")
        except Exception: pf=None
    blocking=[]
    if spec and nxt:
        baseline=lambda since: workflow_baseline_fields(prefix,wf,since,pf)
        blocking=workflow_blocking(spec,ph,"exit",fields,pf,cap.get("touched_files") or [],bool(wf.get("carry_over")),baseline)
        blocking+=workflow_blocking(spec,nxt,"enter",fields,pf,cap.get("touched_files") or [],bool(wf.get("carry_over")),baseline)
    out["workflow"]={"spec":wf.get("spec"),"phase":ph,"entered_head":wf.get("entered_head"),"carry_over":bool(wf.get("carry_over")),
                     "can_advance_to":[nxt] if nxt and not blocking else [],"next_phase":nxt,"blocking":blocking,
                     "terminal":bool(spec and i>=0 and spec["phases"][i].get("terminal")),
                     "history":[h["left"] for h in wf.get("history",[])],"spec_available":spec is not None}
if json_mode=="1":
    print(json.dumps(out,separators=(",",":"),ensure_ascii=False))
else:
    w=out["workflow"]
    if not w: print("workflow: none for this workspace (save with --phase <name> to start one; default spec coding/v0)")
    else:
        print("workflow: "+str(w["spec"])+" · phase "+str(w["phase"])+(" · finished" if w["terminal"] else ""))
        if w["history"]: print("  history: "+" → ".join(w["history"]+[str(w["phase"])]))
        if w["next_phase"]:
            print("  next: "+w["next_phase"]+("" if not w["blocking"] else "  (blocked: "+", ".join(w["blocking"])+")"))
        if w["carry_over"]: print("  carry_over: true")
PY
  _rc=$?
  rm -rf "$_tmp"; exit "$_rc"
}

run_command() {
  case "$CMD" in
    workflow) cmd_workflow ;;
    hook) cmd_hook ;;
    mcp) cmd_mcp ;;
    install) cmd_install ;;
    doctor) cmd_doctor ;;
    uninstall) cmd_uninstall ;;
    status) cmd_status ;;
    checkpoint) cmd_checkpoint ;;
    start) cmd_start ;;
    memory) cmd_memory ;;
    *) die failed "unknown command: $CMD" ;;
  esac
}

run_command "$@"
