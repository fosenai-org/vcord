#!/bin/sh
# The installer publishes two user commands for one installed entry: vcord,
# the primary name, and cord-plg, the compatible one. Both are exact symlinks
# the manifest records. A name that is already taken refuses the install or
# the upgrade before anything changes and says which file holds it. Uninstall
# removes both by the record and nothing when either was changed. An install
# made before the primary command existed recorded none: it still passes its
# doctor, and the next install adds the link.
#
# With no directory named, an install that already stands at ~/.cord-plg stays
# there and a machine without one installs under ~/.vcord; the two never both
# become writable by a default.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/vcord-command.XXXXXX")")
trap '[ "${KEEP:-0}" = 1 ] || rm -rf "$BOX"' EXIT
PACK=$BOX/pack
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
bash "$ROOT/scripts/make-private-pack.sh" --native "${PLG_TEST_NATIVE_DIR:?run through acceptance/run.sh}/cord-plg-native" --out "$PACK" --lang zh >/dev/null

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
H=
home() { [ -z "$H" ] || [ "${KEEP:-0}" = 1 ] || rm -rf "$H"; H=$BOX/$1; mkdir -p "$H/.local/bin"; chmod 700 "$H" "$H/.local" "$H/.local/bin"; P=$H/.vcord; E=$P/bin/cord-plg; V=$H/.local/bin/vcord; C=$H/.local/bin/cord-plg; }
run() { env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C "$@"; }
# Runs in the isolated home; the result is in $rc and its output in the named file.
attempt() { out=$1; shift; if run "$@" >"$out" 2>&1; then rc=0; else rc=$?; fi; }
passed() { [ "$rc" -eq 0 ]; }
refused() { [ "$rc" -ne 0 ]; }
recorded() { python3 -S -c 'import json,sys; print(json.load(open(sys.argv[1])).get(sys.argv[2], "<absent>"))' "$P/manifest.json" "$1"; }
links_to_entry() { [ -L "$1" ] && [ "$(readlink "$1")" = "$E" ]; }
gone() { [ ! -e "$1" ] && [ ! -L "$1" ]; }
theirs() { printf '#!/bin/sh\necho theirs\n' >"$1"; chmod 755 "$1"; }
# The state an install from before the primary command left: no link, no record.
as_before_the_primary_command() {
  rm "$V"
  python3 -S -c 'import json,sys
p=sys.argv[1]; d=json.load(open(p))
for k in ("primary_command_locator","primary_command_target"): d.pop(k)
json.dump(d, open(p,"w"), indent=2, sort_keys=True)' "$P/manifest.json"
}

# ── 1. a new install has both names for one entry
home new
attempt "$BOX/new.install" "$PACK/install"; check install_succeeds passed
check both_names_link_to_the_one_entry sh -c '[ "$(readlink "$1")" = "$3" ] && [ "$(readlink "$2")" = "$3" ]' _ "$V" "$C" "$E"
check the_manifest_records_both sh -c '[ "$1" = "$2" ] && [ "$3" = "$4" ] && [ "$5" = "$6" ]' _ \
  "$(recorded primary_command_locator)" "$V" "$(recorded command_shim_locator)" "$C" "$(recorded primary_command_target)" "$E"
run vcord status >"$BOX/new.v.status" 2>&1 && run cord-plg status >"$BOX/new.c.status" 2>&1 || true
check each_name_says_its_own_next_step sh -c 'grep -q "vcord start" "$1" && ! grep -q "cord-plg start" "$1" && grep -q "cord-plg start" "$2" && ! grep -q vcord "$2"' _ "$BOX/new.v.status" "$BOX/new.c.status"
run vcord --json status >"$BOX/new.v.json" 2>/dev/null || true; run cord-plg --json status >"$BOX/new.c.json" 2>/dev/null || true
check the_compatible_name_keeps_its_machine_result python3 -S -c 'import json,sys
c=json.load(open(sys.argv[1])); v=json.load(open(sys.argv[2]))
assert c["next"]=="cord-plg start" and v["next"]=="vcord start", (c, v)
c.pop("next"); v.pop("next"); assert c==v and c["result"]=="pass", (c, v)' "$BOX/new.c.json" "$BOX/new.v.json"
run vcord help >"$BOX/new.v.help" 2>&1 || true; run cord-plg help >"$BOX/new.c.help" 2>&1 || true
check help_names_the_command_asked_through sh -c 'head -1 "$1" | grep -q "^Usage: vcord <command> \[options\]$" && head -1 "$2" | grep -q "^Usage: cord-plg <command> \[options\]$" && ! grep -E -q "(^|[^./~])vcord" "$2"' _ "$BOX/new.v.help" "$BOX/new.c.help"
check help_keeps_paths_and_variables sh -c 'grep -q "~/.cord-plg" "$1" && grep -q "CORD_PLG_PREFIX" "$1" && grep -q "CORD_PLG_WORK_ID" "$1" && [ "$(wc -l <"$1")" = "$(wc -l <"$2")" ]' _ "$BOX/new.v.help" "$BOX/new.c.help"
attempt "$BOX/new.doctor" vcord doctor; check doctor_passes passed

# ── 2. a recorded link that is gone fails the doctor and stops the uninstall
rm "$V"
attempt "$BOX/new.doctor2" cord-plg doctor; check doctor_fails_without_the_recorded_link refused
attempt "$BOX/new.uninstall0" cord-plg uninstall; check uninstall_refuses_without_the_recorded_link refused
check the_refused_uninstall_removed_nothing sh -c '[ -d "$1" ] && [ -L "$2" ]' _ "$P" "$C"
ln -s "$E" "$V"
attempt "$BOX/new.uninstall" vcord uninstall; check uninstall_succeeds passed
check uninstall_removed_both_names_and_the_prefix sh -c '[ ! -e "$1" ] && [ ! -L "$1" ] && [ ! -L "$2" ] && [ ! -e "$3" ]' _ "$V" "$C" "$P"

# ── 3. a taken name refuses a new install before anything changes
home taken; theirs "$V"
attempt "$BOX/taken.install" "$PACK/install"; check a_taken_name_refuses_the_install refused
check the_refusal_names_the_file grep -q -F "$V" "$BOX/taken.install"
attempt "$BOX/taken.json" "$PACK/install" --json
check its_machine_result_says_what_to_do python3 -S -c 'import json,sys
d=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1])
assert d["result"] == "failed" and sys.argv[2] in d["reason"] and "rename that file" in d["next"], d' "$BOX/taken.json" "$V"
check the_refusal_changed_nothing sh -c '[ ! -e "$1" ] && [ ! -L "$2" ] && [ "$("$3")" = theirs ]' _ "$P" "$C" "$V"

# ── 4. a name taken elsewhere in PATH refuses as well
home elsewhere; mkdir -p "$H/tools"; theirs "$H/tools/vcord"
check a_name_taken_elsewhere_in_path_refuses sh -c '! env -i HOME="$1" PATH="$1/tools:$1/.local/bin:$2" LANG=C "$3" >"$4" 2>&1' _ "$H" "$SYSTEM_PATH" "$PACK/install" "$BOX/elsewhere.install"
check that_refusal_names_the_file_and_changed_nothing sh -c 'grep -q -F "$1" "$2" && [ ! -e "$3" ] && [ ! -L "$4" ]' _ "$H/tools/vcord" "$BOX/elsewhere.install" "$P" "$C"

# ── 5. a link to another place under the same name is not ours
home foreign; mkdir -p "$H/other/bin"; theirs "$H/other/bin/cord-plg"; ln -s "$H/other/bin/cord-plg" "$V"
attempt "$BOX/foreign.install" "$PACK/install"; check a_foreign_link_under_the_name_refuses refused
check the_foreign_link_is_untouched sh -c '[ "$(readlink "$1")" = "$2" ] && [ ! -e "$3" ]' _ "$V" "$H/other/bin/cord-plg" "$P"

# ── 6. an install from before the primary command: still matching, then upgraded
home earlier
run "$PACK/install" >/dev/null 2>&1
as_before_the_primary_command
attempt "$BOX/earlier.doctor" cord-plg doctor; check an_earlier_install_passes_its_doctor passed
attempt "$BOX/earlier.upgrade" "$PACK/install"; check upgrade_succeeds passed
check upgrade_adds_the_primary_name_and_keeps_the_other sh -c '[ "$(readlink "$1")" = "$3" ] && [ "$(readlink "$2")" = "$3" ] && [ "$4" = "$1" ]' _ "$V" "$C" "$E" "$(recorded primary_command_locator)"
attempt "$BOX/earlier.uninstall" cord-plg uninstall
check uninstall_after_upgrade_removes_both sh -c '[ "$1" -eq 0 ] && [ ! -L "$2" ] && [ ! -L "$3" ] && [ ! -e "$4" ]' _ "$rc" "$V" "$C" "$P"

# ── 7. an earlier install can be uninstalled without the link it never had
home earlier2
run "$PACK/install" >/dev/null 2>&1
as_before_the_primary_command
attempt "$BOX/earlier2.uninstall" cord-plg uninstall; check an_earlier_install_uninstalls passed
check and_leaves_nothing sh -c '[ ! -L "$1" ] && [ ! -e "$2" ] && [ ! -L "$3" ] && [ ! -e "$3" ]' _ "$C" "$P" "$V"

# ── 8. an upgrade onto a taken name is refused and the old install stays whole
home upgrade_taken
run "$PACK/install" >/dev/null 2>&1
as_before_the_primary_command
before=$(recorded install_id); theirs "$V"
attempt "$BOX/upgrade_taken.out" "$PACK/install"; check upgrade_onto_a_taken_name_is_refused refused
check the_old_install_is_whole sh -c '[ "$1" = "$2" ] && [ "$("$3")" = theirs ] && [ "$(readlink "$4")" = "$5" ]' _ "$(recorded install_id)" "$before" "$V" "$C" "$E"
attempt "$BOX/upgrade_taken.doctor" cord-plg doctor; check and_still_passes_its_doctor passed
check no_upgrade_leftovers sh -c 'for p in "$1".staging.* "$1".failed.*; do [ ! -e "$p" ] || exit 1; done' _ "$P"

# ── 9. an upgrade does not move the commands to another directory
home moved; mkdir -p "$H/.npm-global/bin"; chmod 700 "$H/.npm-global" "$H/.npm-global/bin"
run "$PACK/install" >/dev/null 2>&1
before=$(recorded install_id)
if env -i HOME="$H" PATH="$H/.npm-global/bin:$SYSTEM_PATH" LANG=C "$PACK/install" >"$BOX/moved.upgrade" 2>&1; then rc=0; else rc=$?; fi
check upgrade_from_another_command_directory_is_refused refused
check that_refusal_names_the_directory_to_restore grep -q -F "$H/.local/bin" "$BOX/moved.upgrade"
if env -i HOME="$H" PATH="$H/.npm-global/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --json >"$BOX/moved.json" 2>&1; then rc=0; else rc=$?; fi
check its_machine_result_says_what_to_do_too python3 -S -c 'import json,sys
d=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1])
assert d["result"] == "failed" and sys.argv[2] in d["reason"] and "back in PATH" in d["next"], d' "$BOX/moved.json" "$H/.local/bin"
check and_leaves_the_install_and_both_directories_as_they_were sh -c '[ "$1" = "$2" ] && [ "$(readlink "$3")" = "$5" ] && [ "$(readlink "$4")" = "$5" ] && [ -z "$(ls -A "$6")" ]' _ \
  "$(recorded install_id)" "$before" "$V" "$C" "$E" "$H/.npm-global/bin"
attempt "$BOX/moved.doctor" vcord doctor; check and_the_install_still_passes_its_doctor passed
attempt "$BOX/moved.uninstall" vcord uninstall
check its_uninstall_leaves_no_link_anywhere sh -c '[ "$1" -eq 0 ] && [ -z "$(ls -A "$2")" ] && [ -z "$(ls -A "$3")" ] && [ ! -e "$4" ]' _ "$rc" "$H/.local/bin" "$H/.npm-global/bin" "$P"

# ── 10. a recorded primary link in another directory is not this install's
home astray; mkdir -p "$H/elsewhere"
run "$PACK/install" >/dev/null 2>&1
ln -s "$E" "$H/elsewhere/vcord"
python3 -S -c 'import json,sys
p=sys.argv[1]; d=json.load(open(p)); d["primary_command_locator"]=sys.argv[2]
json.dump(d, open(p,"w"), indent=2, sort_keys=True)' "$P/manifest.json" "$H/elsewhere/vcord"
attempt "$BOX/astray.doctor" cord-plg doctor; check a_primary_link_recorded_elsewhere_fails_the_doctor refused
attempt "$BOX/astray.uninstall" cord-plg uninstall
check and_stops_the_uninstall_with_everything_in_place sh -c '[ "$1" -ne 0 ] && [ -d "$2" ] && [ -L "$3" ] && [ -L "$4" ] && [ -L "$5" ]' _ "$rc" "$P" "$C" "$V" "$H/elsewhere/vcord"

# ── 11. every help text names the command it was asked through
home helps
run "$PACK/install" >/dev/null 2>&1
run vcord checkpoint create --help >"$BOX/helps.v" 2>&1 || true; run cord-plg checkpoint create --help >"$BOX/helps.c" 2>&1 || true
check subcommand_help_names_the_command_asked_through sh -c 'grep -q "vcord checkpoint create" "$1" && grep -q "vcord --json start" "$1" && ! grep -q "cord-plg" "$1" && grep -q "cord-plg checkpoint create" "$2" && ! grep -q vcord "$2" && [ "$(wc -l <"$1")" = "$(wc -l <"$2")" ]' _ "$BOX/helps.v" "$BOX/helps.c"

run vcord --json nosuchcommand >"$BOX/helps.v.json" 2>/dev/null || true; run cord-plg --json nosuchcommand >"$BOX/helps.c.json" 2>/dev/null || true
check a_refused_argument_points_at_the_help_of_the_name_asked_through python3 -S -c 'import json,sys
v=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1]); c=json.loads(open(sys.argv[2]).read().strip().splitlines()[-1])
assert v["next"] == "vcord help" and c["next"] == "cord-plg help", (v, c)
v.pop("next"); c.pop("next"); assert v == c, (v, c)' "$BOX/helps.v.json" "$BOX/helps.c.json"

# ── 12. to the hooks, either name is one start and one save; the stop adds no save
cat >"$BOX/hook_pair.py" <<'PY'
import json, os, pathlib, subprocess, sys
name, home, system_path = sys.argv[1:4]
written = sys.argv[4] if len(sys.argv) > 4 else name      # how the hook reads the call
options = sys.argv[5:]                                    # options before the subcommand
written_options = os.environ.get("WRITTEN_OPTIONS")       # how those options are written, when quoting matters
mode = os.environ.get("PAIR_MODE", "call")                # call | printed | refused
save_only = os.environ.get("OPTIONS_ON") == "save"        # the start is written and run without the options
home = pathlib.Path(home); work = home / "work"; work.mkdir()
env = {"HOME": str(home), "PATH": f"{home}/.local/bin:{system_path}", "LANG": "C", "GIT_CONFIG_NOSYSTEM": "1"}
def run(*cmd, data=None, may_fail=False):
    p = subprocess.run(list(cmd), env=env, cwd=work, input=data, text=True, capture_output=True, timeout=120)
    assert may_fail or p.returncode == 0, (cmd, p.stdout[-300:], p.stderr[-300:])
    return p.returncode, p.stdout
run("git", "init", "-q")
run("git", "-c", "user.name=probe", "-c", "user.email=probe@example.invalid", "commit", "-q", "--allow-empty", "-m", "probe")
session = "pair"
def hook(event, **items):
    return run(name, "hook", event, data=json.dumps(dict(session_id=session, cwd=str(work), **items)))[1]
def text(command):
    carried = options if options and command[1:1 + len(options)] == options else []
    shown = written_options.split("\x1f") if carried and written_options is not None else carried
    return " ".join([written, *shown, *command[1 + len(carried):]])
def tool(command, ident, receipt, code=0):
    hook("post-tool", tool_name="Bash", tool_use_id=ident, tool_input={"command": text(command)},
         tool_response={"stdout": receipt, "exit_code": code})
run(name, "--json", "memory", "save", data=json.dumps(dict(objective="pair", constraints=[], stage="review", unresolved=[], evidenceRefs=[], next="check")))
hook("user-prompt", prompt="Continue the work.")
start = [name, *([] if save_only else options), "--json", "start"]
save = [name, *options, "--json", "memory", "save", "--merge"]
saved = None
if mode == "printed":
    tool(start, "start", text(start)[5:] + "\n"); tool(save, "save", text(save)[5:] + "\n")
else:
    tool(start, "start", run(*start)[1])
    change = {"stage_note": "reviewed"} if mode == "call" else {"unresolved_done": [{"index": 99, "evidence": {"locator": "nowhere"}}]}
    code, receipt = run(*save, data=json.dumps(change), may_fail=True)
    tool(save, "save", receipt, code)
    try: saved = json.loads(receipt.strip().splitlines()[-1]).get("result")
    except (ValueError, IndexError): saved = "unreadable"
stopped = hook("stop", stop_hook_active=False)
prefix = home / ".vcord"
events = [json.loads(l) for l in (prefix / "sessions" / session / "events.jsonl").read_text().splitlines()]
tools = [e for e in events if e.get("kind") == "tool"]
state = json.loads((prefix / "hook-state" / (session + ".json")).read_text())
print(json.dumps({"saved": saved,
                  "start_accepted": [e.get("start_accepted") for e in tools if e.get("start")],
                  "save_accepted": [e.get("save_accepted") for e in tools if e.get("save")],
                  "auto_saves": state.get("auto_saves", 0),
                  "refusal_said": "refused" in stopped}))
PY
for name in vcord cord-plg; do
  home "pair_$name"
  run "$PACK/install" >/dev/null 2>&1
  python3 -S "$BOX/hook_pair.py" "$name" "$H" "$SYSTEM_PATH" >"$BOX/pair.$name" 2>"$BOX/pair.$name.err" || true
done
seen_once() { python3 -S -c 'import json,sys
d=json.load(open(sys.argv[1]))
assert d == {"saved": "pass", "start_accepted": [True], "save_accepted": [True], "auto_saves": 0, "refusal_said": False}, d' "$1" 2>/dev/null; }
check the_primary_name_is_one_start_one_save_and_no_stop_save seen_once "$BOX/pair.vcord"
check the_compatible_name_is_one_start_one_save_and_no_stop_save seen_once "$BOX/pair.cord-plg"
check both_names_read_the_same_to_the_hooks cmp -s "$BOX/pair.vcord" "$BOX/pair.cord-plg"

# ── 13. the ways a shell writes the call read the same; a name that only ends alike does not
pair() { key=$1; shift; home "pair_$key"; run "$PACK/install" >/dev/null 2>&1
  python3 -S "$BOX/hook_pair.py" vcord "$H" "$SYSTEM_PATH" "$@" >"$BOX/pair.$key" 2>"$BOX/pair.$key.err" || true; }
pair quoted '"vcord"'
pair quoted_path "\"$BOX/pair_quoted_path/.local/bin/vcord\""
pair lang vcord --lang en
check a_quoted_name_reads_the_same seen_once "$BOX/pair.quoted"
check a_quoted_path_reads_the_same seen_once "$BOX/pair.quoted_path"
check options_before_the_subcommand_read_the_same seen_once "$BOX/pair.lang"
pair alike demo-vcord
check a_name_that_only_ends_alike_is_neither python3 -S -c 'import json,sys
d=json.load(open(sys.argv[1]))
assert d["start_accepted"] == [] and d["save_accepted"] == [] and d["auto_saves"] == 1, d' "$BOX/pair.alike"
home "pair spaced"; run "$PACK/install" >/dev/null 2>&1
OPTIONS_ON=save WRITTEN_OPTIONS="--prefix$(printf '\037')\"$H/.vcord\"" python3 -S "$BOX/hook_pair.py" vcord "$H" "$SYSTEM_PATH" vcord --prefix "$H/.vcord" \
  >"$BOX/pair.spaced" 2>"$BOX/pair.spaced.err" || true
check a_quoted_option_value_with_a_space_reads_the_same seen_once "$BOX/pair.spaced"
for name in vcord cord-plg; do
  home "pair_printed_$name"; run "$PACK/install" >/dev/null 2>&1
  PAIR_MODE=printed python3 -S "$BOX/hook_pair.py" "$name" "$H" "$SYSTEM_PATH" "echo $name" >"$BOX/pair.printed.$name" 2>"$BOX/pair.printed.$name.err" || true
  check "printing_the_${name}_call_is_no_attempt_and_no_refusal" python3 -S -c 'import json,sys
d=json.load(open(sys.argv[1]))
assert d["start_accepted"] == [] and d["save_accepted"] == [] and d["refusal_said"] is False, d' "$BOX/pair.printed.$name"
  home "pair_refused_$name"; run "$PACK/install" >/dev/null 2>&1
  PAIR_MODE=refused python3 -S "$BOX/hook_pair.py" "$name" "$H" "$SYSTEM_PATH" >"$BOX/pair.refused.$name" 2>"$BOX/pair.refused.$name.err" || true
  check "a_${name}_save_that_is_refused_is_still_said" python3 -S -c 'import json,sys
d=json.load(open(sys.argv[1]))
assert d["saved"] not in ("pass", None) and d["save_accepted"] == [False] and d["refusal_said"] is True, d' "$BOX/pair.refused.$name"
done

# ── 14. a failed upgrade leaves the links as they were and can be run again
mkdir -p "$BOX/fault"; REAL_READLINK=$(PATH=$SYSTEM_PATH command -v readlink)
cat >"$BOX/fault/readlink" <<'SH'
#!/bin/sh
# Answers once with a foreign target for the compatible command's link.
case "${1:-}" in */.local/bin/cord-plg)
  if [ ! -e "$FAULT_STATE" ]; then : >"$FAULT_STATE"; printf '/foreign/target\n'; exit 0; fi ;;
esac
exec "$REAL_READLINK" "$@"
SH
chmod 700 "$BOX/fault/readlink"
links() { for l in "$V" "$C"; do if [ -L "$l" ]; then printf '%s -> %s\n' "$l" "$(readlink "$l")"; fi; done; }
failed_upgrade() { # $1 case: the old state is prepared by the caller
  links >"$BOX/$1.links.before"; cp "$P/manifest.json" "$BOX/$1.manifest.before"
  if env -i HOME="$H" PATH="$BOX/fault:$H/.local/bin:$SYSTEM_PATH" LANG=C FAULT_STATE="$BOX/$1.hit" REAL_READLINK="$REAL_READLINK" \
       "$PACK/install" >"$BOX/$1.upgrade" 2>&1; then rc=0; else rc=$?; fi
  check "$1_the_fault_is_reached_and_the_upgrade_fails" sh -c '[ "$1" -ne 0 ] && [ -e "$2" ]' _ "$rc" "$BOX/$1.hit"
  links >"$BOX/$1.links.after"
  check "$1_links_and_manifest_are_as_before" sh -c 'cmp -s "$1" "$2" && cmp -s "$3" "$4"' _ \
    "$BOX/$1.links.before" "$BOX/$1.links.after" "$BOX/$1.manifest.before" "$P/manifest.json"
  attempt "$BOX/$1.retry" "$PACK/install"
  check "$1_the_same_upgrade_then_succeeds" sh -c '[ "$1" -eq 0 ] && [ "$(readlink "$2")" = "$4" ] && [ "$(readlink "$3")" = "$4" ]' _ "$rc" "$V" "$C" "$E"
}
home lost_links
run "$PACK/install" >/dev/null 2>&1
rm "$V" "$C"
python3 -S -c 'import json,sys
p=sys.argv[1]; d=json.load(open(p))
for k in ("primary_command_locator","primary_command_target"): d.pop(k)
json.dump(d, open(p,"w"), indent=2, sort_keys=True)' "$P/manifest.json"
failed_upgrade lost_links
home no_record
run "$PACK/install" >/dev/null 2>&1
rm "$V" "$C"
python3 -S -c 'import json,sys
p=sys.argv[1]; d=json.load(open(p))
for k in ("primary_command_locator","primary_command_target","command_shim_locator","command_shim_target"): d.pop(k)
json.dump(d, open(p,"w"), indent=2, sort_keys=True)' "$P/manifest.json"
failed_upgrade no_record
home whole
run "$PACK/install" >/dev/null 2>&1
as_before_the_primary_command
failed_upgrade whole

# ── 15. where an install goes when no directory is named
id_of() { python3 -S -c 'import json,sys; print(json.load(open(sys.argv[1]))["install_id"])' "$1/manifest.json"; }
said_prefix() { python3 -S -c 'import json,sys; print(json.loads(open(sys.argv[1]).read().strip().splitlines()[-1]).get("prefix"))' "$1"; }
home fresh_default
attempt "$BOX/fresh_default.install" "$PACK/install"
check a_machine_without_an_install_gets_vcord sh -c '[ "$1" -eq 0 ] && [ -d "$2/.vcord/bin" ] && [ ! -e "$2/.cord-plg" ] && [ "$(readlink "$3")" = "$2/.vcord/bin/cord-plg" ]' _ "$rc" "$H" "$V"
run vcord --json status >"$BOX/fresh_default.status" 2>/dev/null || true
check and_the_installed_command_says_so sh -c '[ "$1" = "$2" ]' _ "$(said_prefix "$BOX/fresh_default.status")" "$H/.vcord"

home standing; OLD=$H/.cord-plg
run "$PACK/install" --prefix "$OLD" >/dev/null 2>&1
before=$(id_of "$OLD")
attempt "$BOX/standing.upgrade" "$PACK/install"
check an_install_at_the_old_default_is_upgraded_where_it_stands sh -c '[ "$1" -eq 0 ] && [ "$2" != "$3" ] && [ ! -e "$4/.vcord" ] && [ "$(readlink "$5")" = "$4/.cord-plg/bin/cord-plg" ] && [ "$(readlink "$6")" = "$4/.cord-plg/bin/cord-plg" ]' _ \
  "$rc" "$(id_of "$OLD")" "$before" "$H" "$V" "$C"
run "$PACK/bin/cord-plg" --json status >"$BOX/standing.status" 2>/dev/null || true
check and_the_pack_reads_it_there_too sh -c '[ "$1" = "$2" ]' _ "$(said_prefix "$BOX/standing.status")" "$OLD"

home both; OLD=$H/.cord-plg
run "$PACK/install" --prefix "$OLD" >/dev/null 2>&1
before=$(id_of "$OLD"); mkdir "$H/.vcord"
attempt "$BOX/both.install" "$PACK/install"
check two_default_directories_refuse_the_install refused
check that_refusal_names_both sh -c 'grep -q -F "$1/.cord-plg" "$2" && grep -q -F "$1/.vcord" "$2"' _ "$H" "$BOX/both.install"
attempt "$BOX/both.status" "$PACK/bin/cord-plg" status; check and_refuse_a_read_from_the_pack refused
check and_nothing_changed sh -c '[ "$1" = "$2" ] && [ -z "$(ls -A "$3/.vcord")" ]' _ "$(id_of "$OLD")" "$before" "$H"
attempt "$BOX/both.named" "$PACK/install" --prefix "$OLD"; check a_named_directory_still_upgrades passed
attempt "$BOX/both.installed" vcord doctor; check and_the_installed_command_is_not_stopped_by_the_other_directory passed

says_to_name_a_directory() { python3 -S -c 'import json,sys
d=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1])
assert d["result"] == "failed" and sys.argv[2] in d["reason"] and "--prefix" in d["next"] and "pack" not in d["next"], d' "$1" "$2"; }
home unowned; mkdir "$H/.cord-plg"; echo theirs >"$H/.cord-plg/notes"
attempt "$BOX/unowned.install" "$PACK/install" --json
check a_directory_that_is_not_an_install_is_not_a_new_machine sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && [ "$(cat "$2/.cord-plg/notes")" = theirs ] && [ ! -L "$3" ] && [ ! -L "$4" ]' _ "$rc" "$H" "$V" "$C"
check and_the_refusal_says_to_name_a_directory says_to_name_a_directory "$BOX/unowned.install" "$H/.cord-plg"

home emptyold; mkdir "$H/.cord-plg"
attempt "$BOX/emptyold.install" "$PACK/install" --json
check an_empty_directory_at_the_old_default_is_not_taken_over sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && [ -d "$2/.cord-plg" ] && [ -z "$(ls -A "$2/.cord-plg")" ] && [ ! -L "$3" ] && [ ! -L "$4" ]' _ "$rc" "$H" "$V" "$C"
check and_that_refusal_says_to_name_a_directory says_to_name_a_directory "$BOX/emptyold.install" "$H/.cord-plg"

home linked; mkdir "$H/kept"; echo theirs >"$H/kept/notes"; ln -s "$H/kept" "$H/.cord-plg"
attempt "$BOX/linked.install" "$PACK/install" --json
check a_link_at_the_old_default_is_not_a_new_machine sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && [ "$(cat "$2/kept/notes")" = theirs ] && [ "$(readlink "$2/.cord-plg")" = "$2/kept" ]' _ "$rc" "$H"
check and_the_refusal_says_it_is_a_link sh -c 'grep -q "is a link" "$1"' _ "$BOX/linked.install"

home dangling; ln -s "$H/gone" "$H/.cord-plg"
attempt "$BOX/dangling.install" "$PACK/install" --json
check a_dangling_link_at_the_old_default_is_refused_for_what_it_is sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && [ "$(readlink "$2/.cord-plg")" = "$2/gone" ] && [ ! -e "$2/gone" ]' _ "$rc" "$H"
check and_that_refusal_says_to_name_a_directory_not_to_fetch_a_pack says_to_name_a_directory "$BOX/dangling.install" "$H/.cord-plg"

# An install elsewhere that PATH no longer shows is still where the hosts run.
home hosted; mkdir -p "$H/.claude" "$H/.codex" "$H/.npm-global/bin"; chmod 700 "$H/.npm-global" "$H/.npm-global/bin"; ELSE=$H/custom
env -i HOME="$H" PATH="$H/.npm-global/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --prefix "$ELSE" >/dev/null 2>&1
before=$(id_of "$ELSE"); cksum "$H/.claude.json" "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/hosted.before"
check the_hosts_are_registered_to_the_install sh -c 'grep -q -F "$1/bin/cord-plg" "$2/.claude.json" && grep -q -F "$1/bin/cord-plg" "$2/.codex/config.toml"' _ "$ELSE" "$H"
attempt "$BOX/hosted.install" "$PACK/install" --json
cksum "$H/.claude.json" "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/hosted.after"
check an_install_only_the_hosts_still_show_is_not_a_new_machine sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && [ ! -e "$2/.cord-plg" ] && cmp -s "$3" "$4" && [ ! -L "$5" ] && [ ! -L "$6" ]' _   "$rc" "$H" "$BOX/hosted.before" "$BOX/hosted.after" "$V" "$C"
check that_refusal_names_where_the_hosts_run python3 -S -c 'import json,sys
d=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1])
assert d["result"] == "failed" and "already exists at " + sys.argv[2] in d["reason"] and "--prefix" in d["next"], d' "$BOX/hosted.install" "$ELSE"
attempt "$BOX/hosted.named" "$PACK/install" --prefix "$ELSE"
cksum "$H/.claude.json" "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/hosted.after"
check naming_it_from_another_command_directory_changes_nothing sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4" && [ ! -L "$5" ] && [ ! -L "$6" ]' _ "$rc" "$H" "$BOX/hosted.before" "$BOX/hosted.after" "$V" "$C"
check and_says_which_directory_to_put_back sh -c 'grep -q -F "$1/.npm-global/bin" "$2" && grep -q PATH "$2"' _ "$H" "$BOX/hosted.named"
if env -i HOME="$H" PATH="$H/.npm-global/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --prefix "$ELSE" >"$BOX/hosted.back" 2>&1; then rc=0; else rc=$?; fi
check naming_it_with_that_directory_back_upgrades_it_and_keeps_the_hosts_there sh -c '[ "$1" -eq 0 ] && [ "$2" != "$3" ] && [ ! -e "$4/.vcord" ] && grep -q -F "$5/bin/cord-plg" "$4/.claude.json" && grep -q -F "$5/bin/cord-plg" "$4/.codex/config.toml" && ! grep -q -F "$4/.vcord" "$4/.claude.json" "$4/.codex/config.toml" && [ "$(readlink "$4/.npm-global/bin/vcord")" = "$5/bin/cord-plg" ] && [ ! -L "$6" ] && [ ! -L "$7" ]' _ "$rc" "$(id_of "$ELSE")" "$before" "$H" "$ELSE" "$V" "$C"

home hosted_gone; mkdir -p "$H/.claude" "$H/.codex"; ELSE=$H/custom
run "$PACK/install" --prefix "$ELSE" >/dev/null 2>&1
rm "$V" "$C"; rm -rf "$ELSE"; cksum "$H/.claude.json" "$H/.codex/config.toml" >"$BOX/hosted_gone.before"
attempt "$BOX/hosted_gone.install" "$PACK/install" --json
cksum "$H/.claude.json" "$H/.codex/config.toml" >"$BOX/hosted_gone.after"
check hosts_registered_to_a_place_that_is_gone_stop_the_default sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4"' _ "$rc" "$H" "$BOX/hosted_gone.before" "$BOX/hosted_gone.after"
check and_that_refusal_says_to_name_a_directory_too says_to_name_a_directory "$BOX/hosted_gone.install" "$ELSE"
attempt "$BOX/hosted_gone.named" "$PACK/install" --verbose --prefix "$H/.vcord"
check a_named_directory_then_installs sh -c '[ "$1" -eq 0 ] && [ -d "$2/.vcord/bin" ] && grep -q "^ready: pass$" "$3"' _ "$rc" "$H" "$BOX/hosted_gone.named"
# The entry the hosts still hold names another install; it is kept and reported, not taken over.
check and_keeps_the_entry_it_cannot_prove_its_own sh -c 'grep -q -F "$2/bin/cord-plg" "$1/.claude.json" && ! grep -q -F "$1/.vcord/bin/cord-plg\"" "$1/.claude.json" && grep -q "^loading_point_claude-code-mcp: failed (mcp_server_name_taken)" "$3"' _ "$H" "$ELSE" "$BOX/hosted_gone.named"

# A space in the install's directory is part of its name, not the end of it.
home spaced; mkdir -p "$H/.claude" "$H/.codex" "$H/.npm-global/bin"; chmod 700 "$H/.npm-global" "$H/.npm-global/bin"; ELSE="$H/Archive One"
env -i HOME="$H" PATH="$H/.npm-global/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --prefix "$ELSE" >/dev/null 2>&1
cksum "$H/.claude.json" "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/spaced.before"
attempt "$BOX/spaced.install" "$PACK/install" --json
cksum "$H/.claude.json" "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/spaced.after"
check an_install_in_a_directory_with_a_space_is_still_found sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4"' _ "$rc" "$H" "$BOX/spaced.before" "$BOX/spaced.after"
check and_the_refusal_names_the_whole_directory python3 -S -c 'import json,sys
d=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1])
assert d["result"] == "failed" and "already exists at " + sys.argv[2] + ";" in d["reason"], d' "$BOX/spaced.install" "$ELSE"

# Only Codex still registered, and as an inline table: the same registration, written another legal way.
home inline; mkdir -p "$H/.codex" "$H/.npm-global/bin"; chmod 700 "$H/.npm-global" "$H/.npm-global/bin"; ELSE=$H/custom
env -i HOME="$H" PATH="$H/.npm-global/bin:$SYSTEM_PATH" LANG=C "$PACK/install" --prefix "$ELSE" >/dev/null 2>&1
rm -f "$H/.codex/hooks.json"
python3 -S - "$H/.codex/config.toml" <<'PY'
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
block = re.search(r"(?ms)^# cord-plg:mcp:begin [^\n]*\n\[mcp_servers\.([^\]\n]+)\]\n(command = [^\n]+)\nargs = \[\"mcp\"\]\n(env = [^\n]+)\n# cord-plg:mcp:end\n", text)
inline = "[mcp_servers]\n%s = { %s, args = [\"mcp\"], %s }\n" % block.group(1, 2, 3)
open(sys.argv[1], "w", encoding="utf-8").write(text[: block.start()] + inline + text[block.end() :])
PY
check the_registration_is_now_an_inline_table sh -c 'grep -q "^[a-z_]* = { command = " "$1" && ! grep -q "cord-plg:mcp:begin" "$1"' _ "$H/.codex/config.toml"
cksum "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/inline.before"
attempt "$BOX/inline.install" "$PACK/install" --json
cksum "$H/.codex/config.toml" "$ELSE/manifest.json" >"$BOX/inline.after"
check a_registration_written_as_an_inline_table_is_still_found sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4"' _ "$rc" "$H" "$BOX/inline.before" "$BOX/inline.after"
check and_that_refusal_names_where_it_runs grep -q -F "already exists at $ELSE;" "$BOX/inline.install"

# A registration this cannot read stops the default instead of being passed over.
home unread; mkdir -p "$H/.codex"
SERVER=$(python3 -S -c 'import json,sys; print(json.load(open(sys.argv[1]))["mcp"]["server"])' "$PACK/bin/adapters/loading-points/codex.json")
printf '[mcp_servers.%s]\ncommand = """\n/opt/tools/kept/bin/cord-plg"""\n' "$SERVER" >"$H/.codex/config.toml"
cksum "$H/.codex/config.toml" >"$BOX/unread.before"
attempt "$BOX/unread.install" "$PACK/install" --json
cksum "$H/.codex/config.toml" >"$BOX/unread.after"
check a_registration_that_cannot_be_read_stops_the_default sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4"' _ "$rc" "$H" "$BOX/unread.before" "$BOX/unread.after"
check and_that_refusal_names_the_file says_to_name_a_directory "$BOX/unread.install" "$H/.codex/config.toml"

# A readable peer cannot speak for the Cord registration above it.
printf '\n[mcp_servers.viewer]\ncommand = "/usr/bin/true"\n' >>"$H/.codex/config.toml"
cksum "$H/.codex/config.toml" >"$BOX/peer.before"
attempt "$BOX/peer.install" "$PACK/install" --json
cksum "$H/.codex/config.toml" >"$BOX/peer.after"
check a_peer_cannot_hide_an_unread_cord_registration sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4"' _ "$rc" "$H" "$BOX/peer.before" "$BOX/peer.after"
check the_unread_registration_still_names_the_file says_to_name_a_directory "$BOX/peer.install" "$H/.codex/config.toml"

home text_example; mkdir -p "$H/.codex"
cat >"$H/.codex/config.toml" <<EOF
developer_instructions = '''
Example:
[mcp_servers.$SERVER]
command = "/example/notes/bin/cord-plg"
'''
EOF
attempt "$BOX/text.install" "$PACK/install"
check a_registration_inside_instruction_text_is_not_a_server sh -c '[ "$1" -eq 0 ] && [ -d "$2/.vcord/bin" ] && grep -qF /example/notes/bin/cord-plg "$2/.codex/config.toml"' _ "$rc" "$H"
# The example survives and the writer adds an actual managed server after it.
check the_new_server_is_registered_alongside_the_example python3 -S -c 'import json,sys
from pathlib import Path
home=Path(sys.argv[1]); state=json.loads((home/".vcord/loading-points.json").read_text())
assert any(row["name"]=="codex-mcp" and row["status"]=="pass" for row in state["results"])
block=(home/".codex/config.toml").read_text().split("# cord-plg:mcp:begin ",1)[1].split("# cord-plg:mcp:end",1)[0]
assert "command = "+json.dumps(str(home/".vcord/bin/cord-plg")) in block' "$H"

home absolute_env; mkdir -p "$H/.claude"; ELSE="$H/kept dir"
run "$PACK/install" --prefix "$ELSE" >/dev/null 2>&1
rm "$V" "$C" "$H/.claude.json"
python3 -S - "$ELSE/bin/cord-plg" "$H/.claude/settings.json" <<'PY'
import json, shlex, sys
hook = {"type": "command", "command": "/usr/bin/env LANG=C " + shlex.quote(sys.argv[1]) + " start --hook"}
with open(sys.argv[2], "w") as dst:
    json.dump({"hooks": {"SessionStart": [{"hooks": [hook]}]}}, dst)
PY
cksum "$H/.claude/settings.json" "$ELSE/manifest.json" >"$BOX/env.before"
attempt "$BOX/env.install" "$PACK/install" --json
cksum "$H/.claude/settings.json" "$ELSE/manifest.json" >"$BOX/env.after"
check an_absolute_env_hook_keeps_the_existing_install sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && cmp -s "$3" "$4"' _ "$rc" "$H" "$BOX/env.before" "$BOX/env.after"
check the_hook_refusal_names_its_install says_to_name_a_directory "$BOX/env.install" "$ELSE"


# A hook of the user's that only prints such a path runs no install.
home printed; mkdir -p "$H/.claude"
printf '%s\n' '{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"printf \"%s\" \"/opt/tools/notes/bin/cord-plg\""}]}]}}' >"$H/.claude/settings.json"
attempt "$BOX/printed.install" "$PACK/install"
check a_hook_that_only_prints_such_a_path_is_not_an_install sh -c '[ "$1" -eq 0 ] && [ -d "$2/.vcord/bin" ] && grep -q -F "printf" "$2/.claude/settings.json"' _ "$rc" "$H"


home custom; ELSE=$H/custom
run "$PACK/install" --prefix "$ELSE" >/dev/null 2>&1
before=$(id_of "$ELSE")
attempt "$BOX/custom.install" "$PACK/install"
check an_install_elsewhere_is_not_a_new_machine sh -c '[ "$1" -ne 0 ] && [ ! -e "$2/.vcord" ] && [ ! -e "$2/.cord-plg" ] && [ "$3" = "$4" ]' _ "$rc" "$H" "$(id_of "$ELSE")" "$before"
check that_refusal_names_where_it_is grep -q -F "$ELSE" "$BOX/custom.install"
attempt "$BOX/custom.json" "$PACK/install" --json
check its_machine_result_says_to_name_it python3 -S -c 'import json,sys
d=json.loads(open(sys.argv[1]).read().strip().splitlines()[-1])
assert d["result"] == "failed" and sys.argv[2] in d["reason"] and "--prefix" in d["next"], d' "$BOX/custom.json" "$ELSE"
attempt "$BOX/custom.named" "$PACK/install" --prefix "$ELSE"
check naming_it_upgrades_it sh -c '[ "$1" -eq 0 ] && [ "$2" != "$3" ] && [ ! -e "$4/.vcord" ]' _ "$rc" "$(id_of "$ELSE")" "$before" "$H"

home named
attempt "$BOX/named.arg" "$PACK/install" --prefix "$H/by-argument"
check a_named_directory_is_used_on_a_new_machine sh -c '[ "$1" -eq 0 ] && [ -d "$2/by-argument/bin" ] && [ ! -e "$2/.vcord" ] && [ ! -e "$2/.cord-plg" ]' _ "$rc" "$H"
home named_env
if env -i HOME="$H" PATH="$H/.local/bin:$SYSTEM_PATH" LANG=C CORD_PLG_PREFIX="$H/by-variable" "$PACK/install" >"$BOX/named.env" 2>&1; then rc=0; else rc=$?; fi
check the_variable_names_it_as_before sh -c '[ "$1" -eq 0 ] && [ -d "$2/by-variable/bin" ] && [ ! -e "$2/.vcord" ] && [ ! -e "$2/.cord-plg" ]' _ "$rc" "$H"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
