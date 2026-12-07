#!/bin/sh
# Bare start projects bounded, Harness-neutral context and never launches one.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-harness-context.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"
WORK="$BOX/work space 中文"
mkdir -p "$PREFIX" "$WORK"
git -C "$WORK" init -q
git -C "$WORK" config user.email x@y
git -C "$WORK" config user.name x
printf 'base\n' >"$WORK/f"
git -C "$WORK" add f
git -C "$WORK" commit -qm base
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
mkdir -p "$PREFIX/home"
CLI="$PREFIX/bin/cord-plg"

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }

(cd "$WORK" && "$CLI" --json start) >"$BOX/start.json" 2>"$BOX/start.err"
check json_context_exact python3 - "$BOX/start.json" "$WORK" <<'PY'
import json,os,sys
o=json.load(open(sys.argv[1],encoding="utf-8"))
assert o["command"]=="start" and o["result"]=="ready" and o["mode"]=="fresh"
assert o["workspace"]==os.path.realpath(sys.argv[2])
assert o["next"]=="" and o["human_action_required"] is False
assert "continuation" not in o
PY
check json_is_bounded test "$(wc -c <"$BOX/start.json" | tr -d ' ')" -le 4096

(cd "$WORK" && "$CLI" --lang en start) >"$BOX/human.out" 2>"$BOX/human.err"
check human_is_ready grep -q '^✓ Cord PLG is ready$' "$BOX/human.out"
check fresh_human_names_fresh_work grep -q '^Next: start the coding task in this Agent$' "$BOX/human.out"
check fresh_human_does_not_claim_handoff sh -c '! grep -Fq "continue with Cord PLG" "$1"' _ "$BOX/human.out"
check human_names_no_vendor sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1"' _ "$BOX/human.out"

(cd "$WORK" && "$CLI" --lang zh start) >"$BOX/human-zh.out" 2>"$BOX/human-zh.err"
check fresh_human_zh_names_fresh_work grep -q '^下一步：在当前 Agent 中开始编码任务$' "$BOX/human-zh.out"
check fresh_human_zh_does_not_claim_handoff sh -c '! grep -Fq "继续使用 Cord PLG" "$1"' _ "$BOX/human-zh.out"
check no_runtime_discovery_in_product sh -c '! grep -Eiq "codex|grok|claude|chatgpt|command -v .*agent|/Applications/" "$1" "$2"' _ "$ROOT/rust/src/start_projection.rs" "$ROOT/bin/cord-plg"
check help_is_neutral sh -c '"$1" help | grep -q "any compatible Agent"' _ "$CLI"

set +e
"$CLI" --json start --capsule "$BOX/x" >"$BOX/partial.json" 2>"$BOX/partial.err"
partial_ec=$?
set -e
check partial_explicit_fails test "$partial_ec" -ne 0
check partial_explicit_single_json python3 - "$BOX/partial.json" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); assert o["command"]=="start" and o["result"]=="failed"
PY

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
