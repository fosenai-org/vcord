#!/bin/sh
# Same installed command; only admitted hot-path invocations leave the shell.

plg_native_verify() {
  # Cold install/doctor verification is independent of the trusted bootstrap.
  _native_bin=$1/${2:-cord-plg-native}
  _native_hash=$_native_bin.sha256
  [ -f "$_native_bin" ] && [ ! -L "$_native_bin" ] && [ -x "$_native_bin" ] || return 1
  [ -f "$_native_hash" ] && [ ! -L "$_native_hash" ] || return 1
  _native_expected=$(python3 -S -c '
import os,stat,sys
fd=os.open(sys.argv[1],os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
with os.fdopen(fd,"rb") as f:
    if not stat.S_ISREG(os.fstat(f.fileno()).st_mode): raise SystemExit(1)
    raw=f.read(1024*1024+1)
if len(raw)>1024*1024: raise SystemExit(1)
raw=raw.rstrip(b"\n")
if len(raw)!=64 or any(c not in b"0123456789abcdef" for c in raw): raise SystemExit(1)
print(raw.decode("ascii"))
' "$_native_hash" 2>/dev/null) || return 1
  [ "${#_native_expected}" -eq 64 ] || return 1
  case "$_native_expected" in *[!0-9a-f]*) return 1 ;; esac
  if command -v sha256sum >/dev/null 2>&1; then
    _native_actual=$(LC_ALL=C sha256sum "$_native_bin") || return 1
    _native_actual=${_native_actual%% *}
  elif command -v openssl >/dev/null 2>&1; then
    # Use the host's compiled SHA-256 implementation when present. On macOS
    # shasum starts Perl for every tool event; keep it as a portability fallback.
    # Still hash every binary byte and compare both sidecar and manifest.
    _native_actual=$(LC_ALL=C openssl dgst -sha256 "$_native_bin") || return 1
    _native_actual=${_native_actual##* }
  elif command -v shasum >/dev/null 2>&1; then
    _native_actual=$(LC_ALL=C shasum -a 256 "$_native_bin") || return 1
    _native_actual=${_native_actual%% *}
  else
    return 1
  fi
  [ "$_native_actual" = "$_native_expected" ] || return 1
}

plg_native_dispatch() {
  case "$CMD:${MEMORY_SUB:-}${CHECKPOINT_SUB:-}" in
    hook:|start:|memory:save|memory:fork|memory:join|memory:transfer|memory:register-task|memory:audit|memory:audit-generation|memory:audit-ledger|memory:audit-structure|memory:close|memory:report|memory:history|memory:details|memory:project|memory:migrate-identity|checkpoint:create|mcp:|workflow:) ;;
    # The experience export reads core logic (verification classification), so
    # it is native; the plain ledger export stays where it is.
    memory:export) [ "${EXPERIENCE_SEEN:-0}" -eq 1 ] || return 0 ;;
    *) return 0 ;;
  esac
  if [ "$CMD" = mcp ]; then
    # The MCP server is the native binary itself (C8): no Python on the
    # agent's path. Tool calls run it again with the CLI's own arguments.
    [ "$USER_SEEN" -eq 0 ] && [ "$AGENT_SEEN" -eq 0 ] && [ "$JSON_MODE" -eq 0 ] \
      || die failed "unexpected argument"
    CORD_PLG_MCP_VERSION=standalone-v1
    export CORD_PLG_MCP_VERSION
  fi
  case "$CMD:${MEMORY_SUB:-}" in
    memory:audit|memory:audit-generation|memory:audit-ledger|memory:audit-structure) [ "$FRESH_SEEN" -eq 0 ] || die failed "file audit does not accept --fresh" ;;
  esac
  # The hot path is native only: there is no Python compatibility route behind
  # it (C8). A source checkout without the native pair cannot serve it.
  if [ ! -e "$SCRIPT_DIR/cord-plg-native" ] && [ ! -L "$SCRIPT_DIR/cord-plg-native" ] \
    && [ ! -e "$SCRIPT_DIR/cord-plg-bootstrap" ] && [ ! -L "$SCRIPT_DIR/cord-plg-bootstrap" ]; then
    die failed "this command needs the native runtime; install from a pack (or build it with scripts/build-native.sh)"
  fi
  # `start --fresh` (the Owner chose new work here) is composed by native:
  # open or lost-basis work is closed first, then it starts fresh.
  if [ "$FRESH_SEEN" -ne 0 ]; then
    [ "$AGENT_SEEN" -eq 0 ] || die failed "--agent is read-only: it cannot be combined with --json or --fresh"
  fi
  if [ -z "${CORD_PLG_LEDGER_ORIGIN:-}" ]; then
    case "$CMD" in
      memory)
        if [ "${MEMORY_SUB:-}" = close ]; then CORD_PLG_LEDGER_ORIGIN=memory_close
        elif [ "$MEMORY_MERGE" -eq 1 ]; then CORD_PLG_LEDGER_ORIGIN=memory_save_merge
        elif [ "$MEMORY_AUTO" -eq 1 ]; then CORD_PLG_LEDGER_ORIGIN=auto_save
        else CORD_PLG_LEDGER_ORIGIN=memory_save; fi
        ;;
      checkpoint) CORD_PLG_LEDGER_ORIGIN=checkpoint_create ;;
    esac
    export CORD_PLG_LEDGER_ORIGIN
  fi
  [ "$USER_SEEN" -eq 0 ] || die failed "unexpected argument"
  if [ -n "$POLICY_ARG" ]; then
    [ "$CMD" = start ] && [ "$AGENT_SEEN" -eq 1 ] || die failed "--policy is only valid with start --agent / --hook"
  fi
  case "$CMD" in
    start|hook|workflow)
      [ -z "$PHASE_ARG" ] && [ "$CARRY_OVER_SEEN" -eq 0 ] \
        || die failed "--phase / --carry-over are only valid with memory save"
      ;;
  esac
  case "$CMD" in
    start)
      [ -z "$PREFIX_ARG$PHASE_ARG" ] && [ "$CARRY_OVER_SEEN" -eq 0 ] || die failed "unexpected argument"
      [ "$AGENT_SEEN" -eq 0 ] || [ "$JSON_MODE" -eq 0 ] || die failed "--agent is read-only: it cannot be combined with --json"
      ;;
    hook)
      [ -z "$PHASE_ARG$POLICY_ARG" ] && [ "$CARRY_OVER_SEEN" -eq 0 ] && [ "$AGENT_SEEN" -eq 0 ] || die failed "unexpected argument"
      ;;
    memory|checkpoint)
      [ "$AGENT_SEEN" -eq 0 ] || die failed "unexpected argument"
      [ "$CMD" != checkpoint ] || [ -z "$PREFIX_ARG" ] || die failed "unexpected argument"
      ;;
  esac
  # This generation promises a paired bootstrap. It is trusted startup code
  # (like this shell), independently verified by install/doctor, not runtime
  # self-authentication. Missing it must never downgrade to the cold path.
  [ -f "$SCRIPT_DIR/cord-plg-bootstrap" ] && [ ! -L "$SCRIPT_DIR/cord-plg-bootstrap" ] \
    && [ -x "$SCRIPT_DIR/cord-plg-bootstrap" ] \
    && [ -f "$SCRIPT_DIR/cord-plg-bootstrap.sha256" ] \
    && [ ! -L "$SCRIPT_DIR/cord-plg-bootstrap.sha256" ] \
    || die failed "native bootstrap is missing or invalid; reinstall from the pack"
  _native_prefix=$(abs_path "$PREFIX")
  has_glob_chars "$_native_prefix" && die failed "prefix path must not contain glob characters"
  _native_mode=text
  [ "$JSON_MODE" -eq 0 ] || _native_mode=json
  [ "$AGENT_SEEN" -eq 0 ] || _native_mode=agent
  [ "$HOOK_SEEN" -eq 0 ] || _native_mode=hook
  set -- --prefix "$_native_prefix" --mode "$_native_mode"
  [ "${WORK_ID_SEEN:-0}" -eq 0 ] || set -- "$@" --work-id "$WORK_ID_ARG"
  _native_policy=${POLICY_ARG:-${CORD_PLG_POLICY:-}}
  if [ "$AGENT_SEEN" -ne 1 ]; then
    # MCP's private combined JSON view renders the same policy as --agent.
    if [ "$CMD" != start ] || [ "$JSON_MODE" -ne 1 ] \
      || [ "${CORD_PLG_MCP_START_BUNDLE:-}" != 1 ]; then
      _native_policy=
    fi
  fi
  [ -z "$_native_policy" ] || set -- "$@" --policy "$(abs_path "$_native_policy")"
  [ -z "$PHASE_ARG" ] || set -- "$@" --phase "$PHASE_ARG"
  [ "$CARRY_OVER_SEEN" -eq 0 ] || set -- "$@" --carry-over
  [ -z "$MEMORY_SESSION" ] || set -- "$@" --session "$MEMORY_SESSION"
  case "$CMD" in
    hook) set -- "$@" hook "$HOOK_EVENT" ;;
    mcp) set -- "$@" --cli "$SCRIPT_DIR/cord-plg" mcp ;;
    workflow) set -- "$@" workflow ;;
    start)
      set -- "$@" start
      [ "$FRESH_SEEN" -eq 0 ] || set -- "$@" --fresh
      [ "${NEW_TASK_SEEN:-0}" -eq 0 ] || set -- "$@" --new-task
      ;;
    memory)
      if [ "$MEMORY_SUB" = register-task ]; then
        set -- "$@" register-task --workspace "$REGISTER_WORKSPACE" --expected-capsule "$REGISTER_EXPECTED"
        [ "$REGISTER_DRY" -eq 0 ] || set -- "$@" --dry-run
        [ -z "$REGISTER_PLAN" ] || set -- "$@" --apply-plan "$REGISTER_PLAN"
      elif [ "$MEMORY_SUB" = project ]; then
        [ "$JSON_MODE" -eq 1 ] || die failed "memory project requires --json"
        set -- "$@" project
      elif [ "$MEMORY_SUB" = report ]; then
        set -- "$@" report
        [ -z "${REPORT_ID:-}" ] || set -- "$@" --report-id "$REPORT_ID"
      elif [ "$MEMORY_SUB" = migrate-identity ]; then
        set -- "$@" migrate-identity
        [ -z "${MIGRATE_PLAN:-}" ] || set -- "$@" --migration-plan "$MIGRATE_PLAN"
        [ -z "${MIGRATE_FROM:-}" ] || set -- "$@" --source-workspace "$MIGRATE_FROM"
        [ "${MEMORY_APPLY:-0}" -eq 0 ] || set -- "$@" --apply
      elif [ "$MEMORY_SUB" = history ]; then
        set -- "$@" history
        [ -z "${HISTORY_KIND:-}" ] || set -- "$@" --kind "$HISTORY_KIND"
        [ -z "${HISTORY_GREP:-}" ] || set -- "$@" --grep "$HISTORY_GREP"
        [ -z "${HISTORY_LAST:-}" ] || set -- "$@" --last "$HISTORY_LAST"
        [ -z "${HISTORY_MAX_BYTES:-}" ] || set -- "$@" --max-bytes "$HISTORY_MAX_BYTES"
        [ -z "${HISTORY_CURSOR:-}" ] || set -- "$@" --cursor "$HISTORY_CURSOR"
        [ -z "${HISTORY_RELATION:-}" ] || set -- "$@" --relation "$HISTORY_RELATION"
        [ "${HISTORY_UNLINKED:-0}" -eq 0 ] || set -- "$@" --unlinked
      elif [ "$MEMORY_SUB" = details ]; then
        set -- "$@" details --field "$DETAILS_FIELD" --capsule "$DETAILS_CAPSULE"
        [ -z "${DETAILS_FROM:-}" ] || set -- "$@" --from "$DETAILS_FROM"
        [ -z "${DETAILS_OFFSET:-}" ] || set -- "$@" --offset "$DETAILS_OFFSET"
        [ -z "${DETAILS_MAX_BYTES:-}" ] || set -- "$@" --max-bytes "$DETAILS_MAX_BYTES"
        [ -z "${DETAILS_OBSERVATION:-}" ] || set -- "$@" --observation "$DETAILS_OBSERVATION"
      elif [ "$MEMORY_SUB" = export ]; then
        _experience_out=${MEMORY_TARGET:-$PWD/cord-experience-$(date -u +%Y%m%dT%H%M%SZ).jsonl}
        case "$_experience_out" in /*) ;; *) _experience_out=$PWD/$_experience_out ;; esac
        set -- "$@" export-experience --out "$_experience_out"
        [ "${WITH_TEXT_SEEN:-0}" -eq 0 ] || set -- "$@" --with-text
      elif [ "$MEMORY_SUB" = audit-generation ]; then set -- "$@" generation-audit
      elif [ "$MEMORY_SUB" = audit-structure ]; then set -- "$@" structure-audit
      elif [ "$MEMORY_SUB" = audit-ledger ]; then set -- "$@" ledger-audit
      elif [ "$MEMORY_SUB" = audit ]; then set -- "$@" session-audit
      elif [ "$MEMORY_SUB" = transfer ]; then
        set -- "$@" state-transfer
      elif [ "$MEMORY_SUB" = fork ] || [ "$MEMORY_SUB" = join ]; then
        [ -z "$PHASE_ARG" ] && [ "$CARRY_OVER_SEEN" -eq 0 ] || die failed "task operations do not change phase"
        set -- "$@" "$MEMORY_SUB"
      elif [ "$MEMORY_SUB" = close ]; then
        [ -z "$PHASE_ARG" ] && [ -z "$MEMORY_SESSION" ] || die failed "unexpected argument"
        set -- "$@" close
      elif [ "$MEMORY_MERGE" -eq 1 ]; then set -- "$@" merge
      elif [ "$MEMORY_AUTO" -eq 1 ]; then set -- "$@" auto
      else set -- "$@" save; fi
      ;;
    *)
      if [ "$MEMORY_MERGE" -eq 1 ]; then set -- "$@" merge
      elif [ "$MEMORY_AUTO" -eq 1 ]; then set -- "$@" auto
      else set -- "$@" save; fi
      ;;
  esac
  # `checkpoint create` is the old spelling of `memory save` (same as the
  # compatibility path says it).
  [ "$CMD" != checkpoint ] || [ "$JSON_MODE" -eq 1 ] \
    || printf 'note: use %s memory save\n' "$HUMAN_COMMAND" >&2
  trap - EXIT
  CORD_PLG_LANG=$LANG_CODE
  CORD_PLG_HUMAN_COMMAND=$HUMAN_COMMAND
  CORD_PLG_REPORT_LANG_ONCE=$LANG_ARG
  export CORD_PLG_LANG CORD_PLG_HUMAN_COMMAND CORD_PLG_REPORT_LANG_ONCE
  exec "$SCRIPT_DIR/cord-plg-bootstrap" "$CMD" "$JSON_MODE" "$VERBOSE" "$PREFIX" -- "$@"
}
