#!/bin/sh
# Both hosts list the server as vcord. An install moves its own entry from an earlier name and keeps
# every entry it cannot prove is its own: another program, another install, an entry the user changed.
# When vcord already names someone else's entry, that host reports it and keeps what was there; the
# install itself still completes. Every written Codex file is read back with a TOML parser.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/vcord-host-registration.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang en >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }

# The installer reads TOML without a parser; this suite reads what it wrote with one.
TOMLPY=
for candidate in python3 python3.13 python3.12 python3.11; do
  if command -v "$candidate" >/dev/null 2>&1 && "$candidate" -c 'import tomllib' 2>/dev/null; then TOMLPY=$(command -v "$candidate"); break; fi
done
check a_toml_parser_is_available test -n "$TOMLPY"

cat >"$BOX/hosts.py" <<'PY'
import json, sys, pathlib, tomllib
home = pathlib.Path(sys.argv[1])
out = {"claude": {}, "codex": {}, "codex_parse": "absent"}
claude = home / ".claude.json"
if claude.exists():
    out["claude"] = json.loads(claude.read_text()).get("mcpServers", {})
codex = home / ".codex/config.toml"
if codex.exists():
    try:
        out["codex"] = tomllib.loads(codex.read_text()).get("mcp_servers", {})
        out["codex_parse"] = "ok"
    except tomllib.TOMLDecodeError as error:
        out["codex_parse"] = "error: %s" % error
print(json.dumps(out))
PY
home() { H=$BOX/$1; P=$H/prefix; mkdir -p "$H/.local/bin" "$H/.claude" "$H/.codex"; chmod 700 "$H" "$H/.local" "$H/.local/bin"; }
install_() { env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --verbose --prefix "${2:-$P}" >"$BOX/$1.out" 2>&1; }
state() { "$TOMLPY" -I "$BOX/hosts.py" "$H" >"$BOX/$1.json"; }
# expect NAME STATE PYTHON-EXPRESSION over d (the state), H and P
expect() { n=$1; f=$2; shift 2; check "$n" python3 -S -c 'import json,sys; d=json.load(open(sys.argv[1])); H,P=sys.argv[3],sys.argv[4]; assert eval(sys.argv[2]), d' "$BOX/$f.json" "$*" "$H" "$P"; }
said() { grep -q -F "loading_point_$2: $3" "$BOX/$1.out"; }
rewrite() { python3 -S - "$H" "$@" <<'PY'
import json, pathlib, re, sys
home = pathlib.Path(sys.argv[1]); action = sys.argv[2]
claude, codex = home / ".claude.json", home / ".codex/config.toml"
def points(prefix, change):
    record = pathlib.Path(prefix) / "loading-points.json"; state = json.loads(record.read_text())
    for point in state["points"]: change(point)
    record.write_text(json.dumps(state))
if action == "earlier":  # what an install made before the rename looks like
    d = json.loads(claude.read_text()); d["mcpServers"]["cord-memory"] = d["mcpServers"].pop("vcord"); claude.write_text(json.dumps(d))
    codex.write_text(codex.read_text().replace("[mcp_servers.vcord]", "[mcp_servers.cord_memory]"))
    points(sys.argv[3], lambda p: p.__setitem__("mcp_server", {"claude-code": "cord-memory", "codex": "cord_memory"}.get(p["name"], p.get("mcp_server"))))
elif action == "october":  # and before it bound the entry to the host: no env, no ownership flag
    d = json.loads(claude.read_text()); d["mcpServers"]["cord-memory"].pop("env"); claude.write_text(json.dumps(d))
    codex.write_text(re.sub(r"(?m)^env = \{[^\n]*\n", "", codex.read_text()))
    points(sys.argv[3], lambda p: [p.pop(k, None) for k in ("mcp_owned", "mcp_env", "mcp_install_id")])
elif action == "changed":  # the user changed this install's own entry
    d = json.loads(claude.read_text()); d["mcpServers"]["vcord"]["env"]["EXTRA"] = "1"; claude.write_text(json.dumps(d))
    codex.write_text(codex.read_text().replace('args = ["mcp"]', 'args = ["mcp", "--verbose"]'))
elif action == "mine":  # the user's own servers next to ours
    d = json.loads(claude.read_text()); d["mcpServers"]["mine"] = {"command": "/opt/tools/bin/mine"}; claude.write_text(json.dumps(d))
    codex.write_text(codex.read_text() + '\n[mcp_servers.mine]\ncommand = "/opt/tools/bin/mine"\n')
PY
}

# ── 1. a new install lists vcord, and only vcord, in both hosts
home fresh; install_ fresh; state fresh
check a_new_install_is_ready grep -q '^ready: pass$' "$BOX/fresh.out"
check both_hosts_report_the_server sh -c 'grep -q "^loading_point_claude-code-mcp: pass" "$1" && grep -q "^loading_point_codex-mcp: pass" "$1"' _ "$BOX/fresh.out"
expect claude_lists_vcord_only fresh 'list(d["claude"]) == ["vcord"] and d["claude"]["vcord"]["command"] == P + "/bin/cord-plg"'
expect codex_lists_vcord_only fresh 'd["codex_parse"] == "ok" and list(d["codex"]) == ["vcord"] and d["codex"]["vcord"]["command"] == P + "/bin/cord-plg"'
check the_managed_text_names_vcord_and_the_earlier_names sh -c 'for f in "$1/.claude/CLAUDE.md" "$1/.codex/AGENTS.md"; do grep -qF "the \`vcord\` MCP tools" "$f" && grep -q "cord-memory" "$f" && grep -q "cord_memory" "$f" || exit 1; done' _ "$H"
hooks() { python3 -S -c 'import json,sys; d=json.load(open(sys.argv[1]))["hooks"]; print(sum(len(e["hooks"]) for v in d.values() for e in v))' "$H/.claude/settings.json"; }
before=$(hooks); install_ fresh2; state fresh2
expect installing_again_adds_no_second_entry fresh2 'list(d["claude"]) == ["vcord"] and d["codex_parse"] == "ok" and list(d["codex"]) == ["vcord"]'
check nor_a_second_hook test "$(hooks)" = "$before"

# ── 2. an install made under the earlier names moves to vcord; its hooks stay as many as they were
home earlier; install_ earlier0; rewrite earlier "$P"
before=$(hooks); install_ earlier; state earlier
expect the_earlier_claude_entry_becomes_vcord earlier 'list(d["claude"]) == ["vcord"]'
expect the_earlier_codex_entry_becomes_vcord earlier 'd["codex_parse"] == "ok" and list(d["codex"]) == ["vcord"]'
check its_hooks_are_as_many_as_before test "$(hooks)" = "$before"

home october; install_ october0; rewrite earlier "$P"; rewrite october "$P"; install_ october; state october
expect an_entry_from_before_the_host_binding_moves_too october 'list(d["claude"]) == ["vcord"] and d["codex_parse"] == "ok" and list(d["codex"]) == ["vcord"]'

# ── 3. another program under an earlier name is the user's: kept, vcord added next to it
home other
printf '{"mcpServers":{"cord-memory":{"command":"/opt/tools/bin/other","args":["serve"]}}}\n' >"$H/.claude.json"
printf '[mcp_servers.cord_memory]\ncommand = "/opt/tools/bin/other"\nargs = ["serve"]\n' >"$H/.codex/config.toml"
install_ other; state other
expect another_program_under_the_earlier_claude_name_is_kept other 'd["claude"]["cord-memory"]["command"] == "/opt/tools/bin/other" and sorted(d["claude"]) == ["cord-memory", "vcord"]'
expect another_program_under_the_earlier_codex_name_is_kept other 'd["codex_parse"] == "ok" and d["codex"]["cord_memory"]["command"] == "/opt/tools/bin/other" and sorted(d["codex"]) == ["cord_memory", "vcord"]'

# ── 4. the same shape for another install is that install's: kept
home another; install_ another0 "$H/elsewhere"; rewrite earlier "$H/elsewhere"; rm "$H/.local/bin/vcord" "$H/.local/bin/cord-plg"
install_ another; state another
expect an_entry_of_another_install_is_kept_in_claude another 'd["claude"]["cord-memory"]["command"] == H + "/elsewhere/bin/cord-plg" and d["claude"]["vcord"]["command"] == P + "/bin/cord-plg"'
expect an_entry_of_another_install_is_kept_in_codex another 'd["codex_parse"] == "ok" and d["codex"]["cord_memory"]["command"] == H + "/elsewhere/bin/cord-plg" and d["codex"]["vcord"]["command"] == P + "/bin/cord-plg"'

# ── 5. this install's own entry changed by the user is no longer provably its own: kept and reported
home changed; install_ changed0; rewrite changed; state changed.before; install_ changed; state changed
check the_changed_entries_are_reported sh -c 'grep -q "^loading_point_claude-code-mcp: failed (mcp_entry_changed)" "$1" && grep -q "^loading_point_codex-mcp: failed (mcp_entry_changed)" "$1" && grep -q "^ready: pass$" "$1"' _ "$BOX/changed.out"
check and_kept_as_the_user_left_them cmp -s "$BOX/changed.before.json" "$BOX/changed.json"
check the_user_is_told_which_hosts_were_not_moved sh -c 'grep -q -F "claude-code: this install'"'"'s registration was edited" "$1" && grep -q -F "codex: this install'"'"'s registration was edited" "$1"' _ "$BOX/changed.out"

env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$P/bin/cord-plg" --verbose uninstall --prefix "$P" >"$BOX/remove-changed.out" 2>&1
state changed.removed
check uninstall_preserves_the_changed_entries cmp -s "$BOX/changed.before.json" "$BOX/changed.removed.json"

home extended; install_ extended0
python3 - "$H/.codex/config.toml" <<'PYEXTENDED'
from pathlib import Path
import sys
p = Path(sys.argv[1])
end = "# cord-plg:mcp:end\n"
p.write_text(p.read_text().replace(end, end + "startup_timeout_sec = 42\n"))
PYEXTENDED
state extended.before
install_ extended
check a_setting_after_the_marker_belongs_to_the_server said extended codex-mcp 'failed (mcp_entry_changed)'
env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$P/bin/cord-plg" --verbose uninstall --prefix "$P" >"$BOX/remove-extended.out" 2>&1
state extended.removed
expect the_edited_table_survives_uninstall extended.removed 'd["codex_parse"] == "ok" and d["codex"]["vcord"]["startup_timeout_sec"] == 42 and d["codex"]["vcord"]["command"] == P + "/bin/cord-plg"'

home alias
python3 -c 'import json,sys; json.dump({"mcpServers":{"personal":{"command":sys.argv[1],"args":["mcp"]}}},sys.stdout)' "$P/bin/cord-plg" >"$H/.claude.json"
install_ alias; state alias
expect an_unrecorded_alias_survives_install alias 'set(d["claude"]) == {"personal","vcord"}'
python3 - "$H/.claude.json" <<'PYALIAS'
from pathlib import Path
import json, sys
p = Path(sys.argv[1])
config = json.loads(p.read_text())
config["mcpServers"]["personal"] = config["mcpServers"]["vcord"]
p.write_text(json.dumps(config))
PYALIAS
install_ alias2; state alias2
expect an_identical_alias_survives_reinstall alias2 'set(d["claude"]) == {"personal","vcord"} and d["claude"]["personal"]["command"] == P + "/bin/cord-plg"'
env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$P/bin/cord-plg" --verbose uninstall --prefix "$P" >"$BOX/remove-alias.out" 2>&1
state alias.removed
expect uninstall_removes_just_the_recorded_name alias.removed 'list(d["claude"]) == ["personal"]'

home occupied; install_ occupied0 "$H/original"
rm "$H/.local/bin/vcord" "$H/.local/bin/cord-plg"
host_hashes() {
  (cd "$H" && shasum .claude.json .claude/settings.json .claude/CLAUDE.md .codex/config.toml .codex/hooks.json .codex/AGENTS.md)
}
host_hashes >"$BOX/original.sha"
install_ occupied
check occupied_claude_registration_is_reported said occupied claude-code-mcp 'failed (mcp_server_name_taken)'
check occupied_codex_registration_is_reported said occupied codex-mcp 'failed (mcp_server_name_taken)'
check the_user_is_told_neither_host_runs_this_install sh -c 'grep -q -F "claude-code: this host already has a vcord entry" "$1" && grep -q -F "codex: this host already has a vcord entry" "$1"' _ "$BOX/occupied.out"
check neither_notice_points_at_uninstall_or_a_bare_rerun sh -c '! grep -q -e "uninstall the other install" -e "run ./install again" "$1" && ! grep -q -e "run ./install again" "$2"' _ "$BOX/occupied.out" "$BOX/changed.out"
host_hashes >"$BOX/occupied.sha"
check a_second_install_leaves_both_hosts_intact cmp -s "$BOX/original.sha" "$BOX/occupied.sha"
env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$P/bin/cord-plg" --verbose uninstall --prefix "$P" >"$BOX/remove-occupied.out" 2>&1
host_hashes >"$BOX/occupied.removed.sha"
check removing_the_second_install_leaves_both_hosts_intact cmp -s "$BOX/original.sha" "$BOX/occupied.removed.sha"

# ── 6. vcord already names someone else's entry: that host reports it and keeps it
home taken
printf '{"mcpServers":{"vcord":{"command":"/opt/tools/bin/theirs"}}}\n' >"$H/.claude.json"
printf '[mcp_servers."vcord"]\ncommand = "/opt/tools/bin/theirs"\n' >"$H/.codex/config.toml"
install_ taken; state taken
check a_taken_name_is_reported_and_the_install_completes sh -c 'grep -q "^loading_point_claude-code-mcp: failed (mcp_server_name_taken)" "$1" && grep -q "^loading_point_codex-mcp: failed (mcp_server_name_taken)" "$1" && grep -q "^ready: pass$" "$1"' _ "$BOX/taken.out"
expect their_entries_stay_and_the_written_toml_still_parses taken 'd["claude"] == {"vcord": {"command": "/opt/tools/bin/theirs"}} and d["codex_parse"] == "ok" and d["codex"] == {"vcord": {"command": "/opt/tools/bin/theirs"}}'
home taken_inline; printf '[mcp_servers]\nvcord = { command = "/opt/tools/bin/theirs" }\n' >"$H/.codex/config.toml"
install_ taken_inline; state taken_inline
check an_inline_entry_takes_the_name_too said taken_inline codex-mcp 'failed (mcp_server_name_taken)'
expect and_the_inline_file_still_parses taken_inline 'd["codex_parse"] == "ok" and d["codex"] == {"vcord": {"command": "/opt/tools/bin/theirs"}}'
home whole_inline; printf 'mcp_servers = { mine = { command = "/opt/tools/bin/mine" } }\n' >"$H/.codex/config.toml"
install_ whole_inline
state whole_inline
check a_table_written_inline_is_not_added_to said whole_inline codex-mcp 'failed (mcp_table_inline)'
expect and_its_servers_are_left_as_they_were whole_inline 'd["codex_parse"] == "ok" and d["codex"] == {"mine": {"command": "/opt/tools/bin/mine"}}'
check and_the_inline_line_itself_is_unchanged grep -qxF 'mcp_servers = { mine = { command = "/opt/tools/bin/mine" } }' "$H/.codex/config.toml"

# ── 7. uninstall removes only this install's entries
H=$BOX/fresh; P=$H/prefix; rewrite mine
env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$P/bin/cord-plg" --verbose uninstall --prefix "$P" >"$BOX/uninstall.out" 2>&1 || true
state uninstalled
expect uninstall_keeps_the_users_servers uninstalled 'd["claude"] == {"mine": {"command": "/opt/tools/bin/mine"}} and d["codex_parse"] == "ok" and d["codex"] == {"mine": {"command": "/opt/tools/bin/mine"}}'

# ── 8. a registration that does not run to the end says so instead of reporting ready alone
home unfinished; install_ unfinished0; printf 'not json\n' >"$P/loading-points.json"
env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --verbose --prefix "$P" >"$BOX/unfinished.out" 2>"$BOX/unfinished.err" || true
check a_registration_that_did_not_finish_is_reported sh -c 'grep -q "^loading_points: failed (registration_did_not_finish)" "$1" && grep -q "registering with the hosts did not finish" "$2"' _ "$BOX/unfinished.out" "$BOX/unfinished.err"

# ── 9. a window opened before the rename keeps working across it; one opened after reaches the same server
home window; install_ window0; rewrite earlier "$P"
python3 -S "$ROOT/tests/acceptance/fixtures/mcp_rename_window.py" "$H" "$P" "$PACK" "$SYSTEM_PATH" >"$BOX/window.out" 2>&1 || true
while read -r first second third _; do
  case "$first" in ok) check "$second" true ;; not) check "$third" false ;; esac
done <"$BOX/window.out"
check the_window_fixture_ran_to_the_end grep -q 'and_reading_it_writes_nothing' "$BOX/window.out"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
