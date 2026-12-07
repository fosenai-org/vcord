#!/bin/sh
# Ordinary workspace continuation presentation. No Core execution or receipt queries.
json_field() {
  python3 -S -c 'import json,sys
obj=json.loads(sys.argv[1])
key=sys.argv[2]
val=obj.get(key, "")
if val is None:
    print("")
elif isinstance(val, bool):
    print("true" if val else "false")
elif isinstance(val, (dict, list)):
    json.dump(val, sys.stdout, separators=(",", ":"))
    print("")
else:
    print(val)
' "$1" "$2"
}

plg2b_file_uri() {
  python3 -S -c 'import os,pathlib,sys
print(pathlib.Path(os.path.realpath(sys.argv[1])).as_uri())' "$1"
}

plg2b_print_fail() {
  reason=$1
  next=$2
  if [ "$LANG_CODE" = zh ]; then
    printf '%s\n%s%s\n%s%s\n' \
      "✗ 无法安全继续" \
      "原因：" "$reason" \
      "下一步：" "$next"
  else
    printf '%s\n%s%s\n%s%s\n' \
      "✗ Not safe to continue" \
      "Reason: " "$reason" \
      "Next: " "$next"
  fi
}

plg2b_finish() {
  code=$1
  trap - EXIT
  exit "$code"
}

plg2b_emit_start_json() {
  python3 -S -c 'import json,sys
nxt=sys.argv[5]
obj={
  "command": "start",
  "result": sys.argv[1],
  "disposition": sys.argv[2],
  "reason_class": sys.argv[3],
  "human_action_required": sys.argv[4] == "true",
  "next": None if nxt == "__null__" else nxt,
  "call_id": sys.argv[6],
  "receipt_query": sys.argv[7],
  "receipt": sys.argv[8],
}
json.dump(obj, sys.stdout, separators=(",", ":"), ensure_ascii=False)
print("")
' "$@"
}

plg2b_emit_start_idle() {
  plg2b_emit_start_json "$1" "$2" "$3" "$4" "$5" "" not_run not_run
}

cmd_checkpoint() {
  [ "${CHECKPOINT_SUB:-}" = create ] || die failed "checkpoint requires create"
  # Keep the ordinary legacy spelling; machine output must stay byte-clean.
  [ "$JSON_MODE" -eq 1 ] || [ "${CORD_PLG_LEDGER_ORIGIN:-}" != "" ] || printf 'note: use cord-plg memory save\n' >&2
  cmd_checkpoint_create
}

cmd_checkpoint_create() {
  need_python
  [ -z "${REQUEST_ARG:-}${OUT_ARG:-}" ] || die failed "Core checkpoint requests are retired"
  cmd_workspace_checkpoint_create
}
