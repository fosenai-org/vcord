#!/bin/sh
# Install projects into the loading points of hosts that already exist under
# $HOME; it creates no host directory, discovers no executable, preserves the
# user's own lines, upgrades on reinstall without duplicating a projection, and uninstall removes only its own block.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-loading-points.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin

bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang en >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
mkhome() { h=$1; mkdir -p "$h/.local/bin"; chmod 700 "$h" "$h/.local" "$h/.local/bin"; }
do_install() { HOME="$1" PATH="$1/.local/bin:$SYSTEM_PATH" "$PACK/install" --verbose --prefix "$2"; }

# Adapter descriptors are data; read the two shapes from them rather than naming hosts here.
ADAPTERS=$ROOT/bin/adapters/loading-points
JSON_AD=$(grep -l '"json-hooks"' "$ADAPTERS"/*.json | head -1)
TOML_AD=$(grep -l '"toml-hooks"' "$ADAPTERS"/*.json | head -1)
field() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }
J_HOME=$(field "$JSON_AD" 'd["home_dir"]'); J_INS=$(field "$JSON_AD" 'd["instruction_file"]'); J_HOOK=$(field "$JSON_AD" 'd["hook"]["file"]'); J_ROOT=$(field "$JSON_AD" 'd["hook"].get("root_key","hooks")')
T_HOME=$(field "$TOML_AD" 'd["home_dir"]'); T_INS=$(field "$TOML_AD" 'd["instruction_file"]'); T_HOOK=$(field "$TOML_AD" 'd["hook"]["file"]')
N_ADAPTERS=$(ls "$ADAPTERS"/*.json | wc -l | tr -d ' ')

# ── 1. home with zero hosts: nothing written, no host dir created
H0=$BOX/h0; mkhome "$H0"
do_install "$H0" "$BOX/p0" >"$BOX/i0.out" 2>&1
check zero_hosts_install_ok grep -q '^ready: pass$' "$BOX/i0.out"
check zero_hosts_all_not_applicable test "$(grep -c '^loading_point_.*: not_applicable' "$BOX/i0.out")" = "$N_ADAPTERS"
check zero_hosts_no_dir_created sh -c '! test -e "$1/$2" && ! test -e "$1/$3"' _ "$H0" "$J_HOME" "$T_HOME"

# ── 2. home with one json-hooks host that has user content in both files
H1=$BOX/h1; mkhome "$H1"; mkdir -p "$H1/$J_HOME"
mkdir -p "$BOX/w1"; git -C "$BOX/w1" init -q; git -C "$BOX/w1" -c user.email=x@y -c user.name=x commit -q --allow-empty -m base
printf '# my rules\n\nkeep me\n' >"$H1/$J_INS"
printf '{\n  "%s": {"SessionStart": [{"matcher": "", "hooks": [{"type": "command", "command": "/usr/bin/true"}]}]},\n  "theme": "dark"\n}\n' "$J_ROOT" >"$H1/$J_HOOK"
do_install "$H1" "$BOX/p1" >"$BOX/i1.out" 2>&1
check one_host_pass grep -q "^loading_point_$(field "$JSON_AD" 'd["name"]'): pass" "$BOX/i1.out"
check one_host_user_instruction_kept grep -q '^keep me$' "$H1/$J_INS"
check one_host_block_present grep -q 'cord-plg start --hook' "$H1/$J_INS"
check one_host_user_hook_kept python3 - "$H1/$J_HOOK" "$J_ROOT" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); lst=o[sys.argv[2]]["SessionStart"]
assert o["theme"]=="dark"
assert any(h["command"]=="/usr/bin/true" for e in lst for h in e["hooks"])
# Hot-path hooks call the installed native binary directly (install/doctor verify it)
assert sum(1 for e in lst for h in e["hooks"] if "/bin/cord-plg-native " in h["command"] and h["command"].endswith(" --mode hook start"))==1
PY
check one_host_hook_targets_prefix python3 - "$H1/$J_HOOK" "$J_ROOT" "$BOX/p1" "$JSON_AD" <<'PY'
import json,re,shlex,sys
path,root,prefix,descriptor=sys.argv[1:]
host=json.load(open(descriptor))["name"]
point=next(p for p in json.load(open(prefix+"/loading-points.json"))["points"] if p["name"]==host)
binding=point["host_binding"]; assert re.fullmatch(r"[0-9a-f]{64}",binding)
expected=["env","CORD_PLG_HOST="+host,"CORD_PLG_HOST_BINDING="+binding,
          prefix+"/bin/cord-plg-native","--prefix",prefix,"--mode","hook","start"]
commands=[x["command"] for e in json.load(open(path))[root]["SessionStart"] for x in e["hooks"] if "cord-plg" in x["command"]]
assert len(commands)==1 and shlex.split(commands[0])==expected,commands
PY
# the write side: PostToolUse + Stop entries, same command family, doctor checks them
check write_hooks_installed python3 -c 'import json,sys;h=json.load(open(sys.argv[1]))[sys.argv[2]];assert any(x["command"].endswith("/bin/cord-plg-native --prefix "+sys.argv[3]+" --mode hook hook post-tool") for e in h["PostToolUse"] for x in e["hooks"]) and any(x["command"].endswith(" --mode hook hook stop") for e in h["Stop"] for x in e["hooks"]) and any(x["command"].endswith(" --mode hook hook pre-compact") for e in h["PreCompact"] for x in e["hooks"])' "$H1/$J_HOOK" "$J_ROOT" "$BOX/p1"
check prompt_hook_installed_where_declared python3 -c 'import json,sys;d=json.load(open(sys.argv[3]));h=json.load(open(sys.argv[1]))[sys.argv[2]];declared="UserPromptSubmit" in (d["hook"].get("events") or []);ours=any(x["command"].endswith(" --mode hook hook user-prompt") for e in h.get("UserPromptSubmit",[]) for x in e["hooks"]);assert declared==ours,(declared,ours)' "$H1/$J_HOOK" "$J_ROOT" "$JSON_AD"
check failure_hook_installed python3 -c 'import json,sys;h=json.load(open(sys.argv[1]))[sys.argv[2]];assert any(x["command"].endswith("/bin/cord-plg-native --prefix "+sys.argv[3]+" --mode hook hook post-tool") for e in h["PostToolUseFailure"] for x in e["hooks"])' "$H1/$J_HOOK" hooks "$BOX/p1"   # H3: a non-zero exit only ever arrives here
check hook_post_tool_silent_outside_workspace sh -c 'cd / && printf "{\"session_id\":\"t\",\"cwd\":\"/\",\"tool_name\":\"Edit\"}" | CORD_PLG_PREFIX="$1" "$1/bin/cord-plg" hook post-tool | grep -qc . && exit 1; exit 0' _ "$BOX/p1"
check state_recorded test -f "$BOX/p1/loading-points.json"
# the runtime loads workflow specs from the prefix: the installer must ship them
check workflow_specs_installed sh -c 'test -f "$1/bin/workflows/coding-v0.json" && ! test -e "$1/bin/workflows/biomed-v0.json"' _ "$BOX/p1"
check policy_pack_installed test -f "$BOX/p1/bin/policies/v0.json"
check retired_ui_absent sh -c '! test -e "$1/bin/ui"' _ "$BOX/p1"
# Basis providers are compiled into the native runtime; no Python ones ship.
check no_python_basis_providers_installed sh -c '! test -e "$1/bin/lib/plg-basis.py" && ! test -e "$1/bin/lib/providers"' _ "$BOX/p1"
check workflow_phase_works_from_installed_prefix sh -c 'cd "$2" && printf "%s" "{\"objective\":\"o\",\"constraints\":[],\"stage\":\"s\",\"unresolved\":[],\"evidenceRefs\":[],\"next\":\"n\"}" | CORD_PLG_PREFIX="$1" "$1/bin/cord-plg" --json memory save --phase frame | grep -q "\"phase\":\"frame\""' _ "$BOX/p1" "$BOX/w1"

# Reinstall over an owned prefix is an upgrade: it must not duplicate any host projection.
check reinstall_upgrades sh -c 'HOME="$1" PATH="$1/.local/bin:$4" "$2/install" --verbose --prefix "$3" >"$5" 2>&1 && grep -q "^upgrade: " "$5" && grep -q "^ready: pass$" "$5"' _ "$H1" "$PACK" "$BOX/p1" "$SYSTEM_PATH" "$BOX/i1b.out"
check reinstall_one_block test "$(grep -c 'cord-plg:begin' "$H1/$J_INS")" = 1
check reinstall_one_hook_entry test "$(grep -c -- '--mode hook start"' "$H1/$J_HOOK")" = 1
check reinstall_user_lines_kept grep -q '^keep me$' "$H1/$J_INS"

# doctor reports the point intact; after user deletes the block doctor reports failed but stays ready
HOME="$H1" PATH="$H1/.local/bin:$SYSTEM_PATH" "$BOX/p1/bin/cord-plg" --verbose doctor --prefix "$BOX/p1" >"$BOX/d1.out" 2>&1
check doctor_point_intact grep -q '^loading_point_.*: pass (intact)' "$BOX/d1.out"
python3 - "$H1/$J_INS" <<'PY'
import sys; p=sys.argv[1]; t=open(p).read(); i=t.index("<!-- cord-plg:begin"); j=t.index("<!-- cord-plg:end -->")+len("<!-- cord-plg:end -->"); open(p,"w").write(t[:i]+t[j:])
PY
HOME="$H1" PATH="$H1/.local/bin:$SYSTEM_PATH" "$BOX/p1/bin/cord-plg" --verbose doctor --prefix "$BOX/p1" >"$BOX/d1b.out" 2>&1
check doctor_block_missing_reported grep -q 'instruction_block_missing' "$BOX/d1b.out"
check doctor_block_missing_not_fatal grep -q '^ready: pass$' "$BOX/d1b.out"

# uninstall removes only our entry; user's hook and lines remain
HOME="$H1" PATH="$H1/.local/bin:$SYSTEM_PATH" "$BOX/p1/bin/cord-plg" --verbose uninstall --prefix "$BOX/p1" >"$BOX/u1.out" 2>&1
check uninstall_removed_hook_entry sh -c '! grep -q "start --hook" "$1"' _ "$H1/$J_HOOK"
check uninstall_removed_write_hooks sh -c '! grep -q "hook post-tool\|hook stop\|hook pre-compact\|hook user-prompt" "$1"' _ "$H1/$J_HOOK"
check uninstall_kept_user_hook grep -q '/usr/bin/true' "$H1/$J_HOOK"
check uninstall_kept_user_instruction grep -q '^keep me$' "$H1/$J_INS"

# ── 3. toml-hooks host
H2=$BOX/h2; mkhome "$H2"; mkdir -p "$H2/$T_HOME"
printf 'model = "x"\n' >"$H2/$T_HOOK"
do_install "$H2" "$BOX/p2" >"$BOX/i2.out" 2>&1
check toml_host_pass grep -q "^loading_point_$(field "$TOML_AD" 'd["name"]'): pass" "$BOX/i2.out"
check toml_user_line_kept grep -q '^model = "x"$' "$H2/$T_HOOK"
check toml_block_present grep -q '^\[\[hooks.SessionStart\]\]$' "$H2/$T_HOOK"
check toml_instruction_created grep -q 'cord-plg start --hook' "$H2/$T_INS"
HOME="$H2" PATH="$H2/.local/bin:$SYSTEM_PATH" "$BOX/p2/bin/cord-plg" --verbose uninstall --prefix "$BOX/p2" >"$BOX/u2.out" 2>&1
check toml_uninstall_clean sh -c '! grep -q "cord-plg" "$1" && grep -q "^model = \"x\"$" "$1"' _ "$H2/$T_HOOK"

# ── 4. fail closed: symlinked instruction file is never written
H3=$BOX/h3; mkhome "$H3"; mkdir -p "$H3/$J_HOME" "$BOX/elsewhere"
printf 'outside\n' >"$BOX/elsewhere/target.md"; ln -s "$BOX/elsewhere/target.md" "$H3/$J_INS"
do_install "$H3" "$BOX/p3" >"$BOX/i3.out" 2>&1
check symlink_failed_reported grep -q '^loading_point_.*: failed (instruction_symlink)' "$BOX/i3.out"
check symlink_target_untouched test "$(cat "$BOX/elsewhere/target.md")" = outside
check symlink_install_still_ready grep -q '^ready: pass$' "$BOX/i3.out"

# ── 4b. sandbox grant: a host whose agent commands run in a filesystem sandbox
SB_AD=$(grep -l '"sandbox"' "$ADAPTERS"/*.json | head -1)
S_HOME=$(field "$SB_AD" 'd["home_dir"]'); S_FILE=$(field "$SB_AD" 'd["sandbox"]["file"]'); S_PROF=$(field "$SB_AD" 'd["sandbox"]["profile"]'); S_NAME=$(field "$SB_AD" 'd["name"]'); S_DIR=$(field "$SB_AD" 'd["sandbox"]["grant_dirs"][0]')
H4=$BOX/h4; mkhome "$H4"; mkdir -p "$H4/$S_HOME"
printf 'model = "x"\n\n[projects."/tmp/p"]\ntrust_level = "trusted"\n' >"$H4/$S_FILE"
do_install "$H4" "$BOX/p4" >"$BOX/i4.out" 2>&1
check sandbox_grant_pass grep -q "^loading_point_${S_NAME}-sandbox: pass" "$BOX/i4.out"
check sandbox_top_key_before_first_table python3 - "$H4/$S_FILE" "$S_PROF" <<'PY'
import sys
t=open(sys.argv[1]).read().splitlines(); seen=False
for l in t:
    if l.lstrip().startswith("["): break
    if l.strip()=='default_permissions = "%s"'%sys.argv[2]: seen=True
assert seen
PY
check sandbox_block_present grep -q "^\[permissions\.$S_PROF\.filesystem\]$" "$H4/$S_FILE"
check sandbox_grants_store_dir grep -q "\"$BOX/p4/$S_DIR\" = \"write\"" "$H4/$S_FILE"
check sandbox_store_dir_precreated test -d "$BOX/p4/$S_DIR"
check sandbox_user_lines_kept sh -c 'grep -q "^model = \"x\"$" "$1" && grep -q "^trust_level = \"trusted\"$" "$1"' _ "$H4/$S_FILE"
check sandbox_reinstall_upgrades sh -c 'HOME="$1" PATH="$1/.local/bin:$4" "$2/install" --verbose --prefix "$3" >"$5" 2>&1 && grep -q "^upgrade: " "$5" && grep -q "^ready: pass$" "$5"' _ "$H4" "$PACK" "$BOX/p4" "$SYSTEM_PATH" "$BOX/i4b.out"
check sandbox_reinstall_one_block test "$(grep -c 'cord-plg:sandbox:begin' "$H4/$S_FILE")" = 1
check sandbox_reinstall_one_top_key test "$(grep -c '^default_permissions = ' "$H4/$S_FILE")" = 1
HOME="$H4" PATH="$H4/.local/bin:$SYSTEM_PATH" "$BOX/p4/bin/cord-plg" --verbose doctor --prefix "$BOX/p4" >"$BOX/d4.out" 2>&1
check sandbox_doctor_intact grep -q "^loading_point_${S_NAME}-sandbox: pass (intact)" "$BOX/d4.out"
HOME="$H4" PATH="$H4/.local/bin:$SYSTEM_PATH" "$BOX/p4/bin/cord-plg" --verbose uninstall --prefix "$BOX/p4" >"$BOX/u4.out" 2>&1
check sandbox_uninstall_removes_block sh -c '! grep -q "cord-plg" "$1"' _ "$H4/$S_FILE"
check sandbox_uninstall_removes_top_key sh -c '! grep -q "^default_permissions" "$1"' _ "$H4/$S_FILE"
check sandbox_uninstall_keeps_user sh -c 'grep -q "^model = \"x\"$" "$1" && grep -q "^trust_level" "$1"' _ "$H4/$S_FILE"

# user already selected a profile: grant is refused, nothing written, pointer/hook still projected
H5=$BOX/h5; mkhome "$H5"; mkdir -p "$H5/$S_HOME"
printf 'default_permissions = "mine"\n\n[permissions.mine.filesystem]\n":root" = "read"\n' >"$H5/$S_FILE"
cp "$H5/$S_FILE" "$BOX/h5-before.toml"
do_install "$H5" "$BOX/p5" >"$BOX/i5.out" 2>&1
check sandbox_already_set_failed grep -q "^loading_point_${S_NAME}-sandbox: failed (permission_profile_already_set)" "$BOX/i5.out"
# the same file may legitimately gain the MCP registration block; the sandbox
# part (everything outside cord-plg:mcp markers) must be byte-identical
check sandbox_already_set_untouched sh -c 'python3 -c "
import sys;out=[];skip=False
for l in open(sys.argv[1]).read().splitlines(keepends=True):
    if l.startswith(\"# cord-plg:mcp:begin \"): skip=True; continue
    if skip and l.startswith(\"# cord-plg:mcp:end\"): skip=False; continue
    if not skip: out.append(l)
sys.stdout.write(\"\".join(out).rstrip(\"\\n\")+\"\\n\")" "$2" | cmp -s - "$1"' _ "$BOX/h5-before.toml" "$H5/$S_FILE"
check sandbox_already_set_no_sandbox_block sh -c '! grep -q "cord-plg:sandbox" "$1"' _ "$H5/$S_FILE"
check sandbox_already_set_pointer_still_pass grep -q "^loading_point_${S_NAME}: pass" "$BOX/i5.out"
check sandbox_already_set_install_ready grep -q '^ready: pass$' "$BOX/i5.out"

# ── 4c. MCP registration: hosts that declare an "mcp" file get one server
# entry running `<prefix>/bin/cord-plg mcp`; user entries stay; uninstall
# removes only ours; a foreign entry under our name is refused, not replaced.
JM_AD=$(grep -l '"json-mcp-servers"' "$ADAPTERS"/*.json | head -1)
TM_AD=$(grep -l '"toml-mcp-servers"' "$ADAPTERS"/*.json | head -1)
JM_HOME=$(field "$JM_AD" 'd["home_dir"]'); JM_FILE=$(field "$JM_AD" 'd["mcp"]["file"]'); JM_ROOT=$(field "$JM_AD" 'd["mcp"].get("root_key","mcpServers")'); JM_SRV=$(field "$JM_AD" 'd["mcp"]["server"]'); JM_NAME=$(field "$JM_AD" 'd["name"]')
TM_HOME=$(field "$TM_AD" 'd["home_dir"]'); TM_FILE=$(field "$TM_AD" 'd["mcp"]["file"]'); TM_TBL=$(field "$TM_AD" 'd["mcp"].get("table","mcp_servers")'); TM_SRV=$(field "$TM_AD" 'd["mcp"]["server"]'); TM_NAME=$(field "$TM_AD" 'd["name"]')
H6=$BOX/h6; mkhome "$H6"; mkdir -p "$H6/$JM_HOME" "$H6/$TM_HOME"
printf '{"%s":{"other":{"type":"stdio","command":"/usr/bin/true"}},"theme":"dark"}\n' "$JM_ROOT" >"$H6/$JM_FILE"
printf 'model = "x"\n\n[%s.other]\ncommand = "/usr/bin/true"\n' "$TM_TBL" >"$H6/$TM_FILE"
do_install "$H6" "$BOX/p6" >"$BOX/i6.out" 2>&1
check mcp_json_registered grep -q "^loading_point_${JM_NAME}-mcp: pass" "$BOX/i6.out"
check mcp_json_entry_runs_prefix_mcp python3 - "$H6/$JM_FILE" "$JM_ROOT" "$JM_SRV" "$BOX/p6" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); e=o[sys.argv[2]][sys.argv[3]]
assert e["command"]==sys.argv[4]+"/bin/cord-plg" and e["args"]==["mcp"] and e["type"]=="stdio"
assert o[sys.argv[2]]["other"]["command"]=="/usr/bin/true" and o["theme"]=="dark"
PY
check mcp_toml_registered grep -q "^loading_point_${TM_NAME}-mcp: pass" "$BOX/i6.out"
check mcp_toml_block_present grep -q "^\[$TM_TBL\.$TM_SRV\]$" "$H6/$TM_FILE"
check mcp_toml_command_is_prefix grep -q "^command = \"$BOX/p6/bin/cord-plg\"$" "$H6/$TM_FILE"
check mcp_toml_user_lines_kept sh -c 'grep -q "^model = \"x\"$" "$1" && grep -q "^\[$2.other\]$" "$1"' _ "$H6/$TM_FILE" "$TM_TBL"
check mcp_block_mentions_tools grep -q 'memory_start' "$H6/$(field "$JM_AD" 'd["instruction_file"]')"
check mcp_reinstall_upgrades sh -c 'HOME="$1" PATH="$1/.local/bin:$4" "$2/install" --verbose --prefix "$3" >"$5" 2>&1 && grep -q "^upgrade: " "$5" && grep -q "^ready: pass$" "$5"' _ "$H6" "$PACK" "$BOX/p6" "$SYSTEM_PATH" "$BOX/i6b.out"
check mcp_reinstall_one_toml_block test "$(grep -c 'cord-plg:mcp:begin' "$H6/$TM_FILE")" = 1
check mcp_reinstall_one_json_entry test "$(grep -c '"args"' "$H6/$JM_FILE")" = 1
HOME="$H6" PATH="$H6/.local/bin:$SYSTEM_PATH" "$BOX/p6/bin/cord-plg" --verbose doctor --prefix "$BOX/p6" >"$BOX/d6.out" 2>&1
check mcp_doctor_intact sh -c 'grep -q "^loading_point_$2-mcp: pass (intact)" "$1" && grep -q "^loading_point_$3-mcp: pass (intact)" "$1"' _ "$BOX/d6.out" "$JM_NAME" "$TM_NAME"
HOME="$H6" PATH="$H6/.local/bin:$SYSTEM_PATH" "$BOX/p6/bin/cord-plg" --verbose uninstall --prefix "$BOX/p6" >"$BOX/u6.out" 2>&1
check mcp_uninstall_json_clean python3 - "$H6/$JM_FILE" "$JM_ROOT" "$JM_SRV" <<'PY'
import json,sys
o=json.load(open(sys.argv[1])); assert sys.argv[3] not in o[sys.argv[2]] and o[sys.argv[2]]["other"]["command"]=="/usr/bin/true" and o["theme"]=="dark"
PY
check mcp_uninstall_toml_clean sh -c '! grep -q "cord-plg" "$1" && grep -q "^\[$2.other\]$" "$1"' _ "$H6/$TM_FILE" "$TM_TBL"

# a foreign server already using our name: refused, file untouched, pointer still projected
H7=$BOX/h7; mkhome "$H7"; mkdir -p "$H7/$JM_HOME"
printf '{"%s":{"%s":{"type":"stdio","command":"/usr/bin/true"}}}\n' "$JM_ROOT" "$JM_SRV" >"$H7/$JM_FILE"; cp "$H7/$JM_FILE" "$BOX/h7-before.json"
do_install "$H7" "$BOX/p7" >"$BOX/i7.out" 2>&1
check mcp_name_taken_failed grep -q "^loading_point_${JM_NAME}-mcp: failed (mcp_server_name_taken)" "$BOX/i7.out"
check mcp_name_taken_untouched cmp -s "$BOX/h7-before.json" "$H7/$JM_FILE"
check mcp_name_taken_pointer_still_pass grep -q "^loading_point_${JM_NAME}: pass" "$BOX/i7.out"

# ── 5. host knowledge lives only in adapter data
check core_names_no_host sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1" "$2" "$3"' _ "$ROOT/bin/cord-plg" "$ROOT/bin/lib/plg-loading-point-projection.sh" "$ROOT/rust/src/projection.rs"
check core_no_executable_discovery sh -c '! grep -Eq "command -v .*agent|/Applications/|which " "$1"' _ "$ROOT/bin/lib/plg-loading-point-projection.sh"

# ── 6. --hook is silent outside a workspace, identical to --agent inside one
NOGIT=$BOX/nogit; mkdir -p "$NOGIT"
out=$(cd "$NOGIT" && HOME="$H0" CORD_PLG_PREFIX="$BOX/p0" "$BOX/p0/bin/cord-plg" start --hook </dev/null; echo "rc=$?")
check hook_silent_outside_workspace test "$out" = "rc=0"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
