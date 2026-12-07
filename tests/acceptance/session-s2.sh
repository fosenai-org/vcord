#!/bin/sh
# S2: facts are derived from the session, knowledge is declared. `memory save
# --auto` derives stage + verification evidence from the session record (verifier
# rules are data); the capsule carries provenance (derived | declared | inherited);
# the projection says "tool saw" / "inherited" only where provenance says so; a
# killed session's facts are folded into memory at the next start; a declared
# capsule renders byte-for-byte as before.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/s2.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=s2\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"; STORE="$PREFIX/workspace-checkpoints"
git -C "$WORK" init -q; git -C "$WORK" config user.email x@y; git -C "$WORK" config user.name x
printf 'x\n' >"$WORK/f"; git -C "$WORK" add f; git -C "$WORK" commit -qm base
ok=0; bad=0
check() { n=$1; shift; if "$@" >/dev/null 2>&1; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }
J() { python3 -c 'import json,sys;o=json.loads(sys.argv[1]);exec(sys.argv[2])' "$@"; }
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
ev() { python3 -c 'import json,sys;print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"tool_name":sys.argv[3],"tool_input":json.loads(sys.argv[4]),"tool_response":json.loads(sys.argv[5])}))' "$@"; }
post() { ev "$@" | (cd "$WORK" && "$CLI" hook post-tool >/dev/null); }
postfail() { python3 -c 'import json,sys;print(json.dumps({"session_id":sys.argv[1],"cwd":sys.argv[2],"hook_event_name":"PostToolUseFailure","tool_name":"Bash","tool_input":{"command":sys.argv[3]},"error":"Exit code "+sys.argv[5]+"\n"+json.loads(sys.argv[4]),"is_interrupt":False}))' "$@" | (cd "$WORK" && "$CLI" hook post-tool >/dev/null); }
start_hook() { printf '{"session_id":"%s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$1" "$W" | (cd "$WORK" && "$CLI" start --hook) >/dev/null 2>&1 || true; }
# The capsule the last save selected, as the product names it. File times
# cannot say which of two saves was last: they can be equal.
latest_capsule() { (cd "$WORK" && "$CLI" --json start) | python3 -c 'import json,os,sys;o=json.loads(sys.stdin.read().strip().splitlines()[-1]);print(os.path.join(sys.argv[1],o["continuation"]["capsule_sha256"][7:],"capsule.json"))' "$STORE"; }

# a declared capsule first (the knowledge half)
printf '{"objective":"real goal","constraints":["k1"],"stage":"agent stage","unresolved":["u1"],"evidenceRefs":[{"locator":"f"}],"next":"n1"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
DECL=$(latest_capsule)
check declared_has_no_provenance_key python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert "provenance" not in c' "$DECL"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/declared.md"
check declared_render_no_words sh -c '! grep -q "tool saw\|(inherited)" "$1"' _ "$BOX/declared.md"

# 1. a session with a failing verification, then an edit: derived stage says exactly that
start_hook sA
post sA "$W" Write '{"file_path":"'"$W"'/ledger.py","content":"x"}' '{}'
postfail sA "$W" "python3 -m unittest discover -v" '"test_a ... ERROR\nRan 9 tests in 0.01s\n\nFAILED (errors=8)\n"' 1
post sA "$W" Edit '{"file_path":"'"$W"'/ledger.py"}' '{}'
(cd "$WORK" && "$CLI" --json memory save --auto --session sA) >"$BOX/auto1.json"
check auto_derives_pass J "$(cat "$BOX/auto1.json")" 'assert o["result"]=="pass"'
A1=$(latest_capsule)
check stage_derived_fail python3 -c 'import json,sys;f=json.load(open(sys.argv[1]))["fields"];s=f["stage"]["value"];assert s.startswith("tool saw: verified `python3 -m unittest discover -v` → fail (Ran 9 tests") and "since then 1 file(s) changed: ledger.py" in s' "$A1"
check evidence_derived_ref python3 -c 'import json,sys;f=json.load(open(sys.argv[1]))["fields"];ev=f["evidenceRefs"]["value"];d=[r for r in ev if r.get("note","").startswith("derived: fail")];assert d and d[0]["locator"].startswith("session:sA#") and d[0]["sha256"].startswith("sha256:") and ev[0]["locator"]=="f"' "$A1"
check provenance_marked python3 -c 'import json,sys;p=json.load(open(sys.argv[1]))["provenance"];assert p=={"objective":"inherited","constraints":"inherited","unresolved":"inherited","next":"inherited","stage":"derived","evidenceRefs":"derived"}' "$A1"
check knowledge_inherited_verbatim python3 -c 'import json,sys;f=json.load(open(sys.argv[1]))["fields"];assert f["objective"]["value"]=="real goal" and f["unresolved"]["value"]==["u1"] and f["next"]["value"]["text"]=="n1"' "$A1"

# 2. then a passing verification: stage flips, both runs stay as evidence, nothing declared changed
post sA "$W" Bash '{"command":"python3 -m unittest discover -v"}' '{"stdout":"","stderr":"Ran 9 tests in 0.03s\n\nOK\n"}'
(cd "$WORK" && "$CLI" --json memory save --auto --session sA >/dev/null)
A2=$(latest_capsule)
check stage_derived_pass python3 -c 'import json,sys;s=json.load(open(sys.argv[1]))["fields"]["stage"]["value"];assert "→ pass (Ran 9 tests" in s and "nothing changed since" in s' "$A2"
check both_runs_in_evidence python3 -c 'import json,sys;ev=json.load(open(sys.argv[1]))["fields"]["evidenceRefs"]["value"];assert sum(1 for r in ev if r.get("note","").startswith("derived:"))==2' "$A2"
S3=0; (cd "$WORK" && "$CLI" --json memory save --auto --session sA >/dev/null) || S3=$?
A3=$(latest_capsule)
check evidence_no_duplicates sh -c '[ "$1" -eq 0 ] && python3 -c "import json,sys;ev=json.load(open(sys.argv[1]))[\"fields\"][\"evidenceRefs\"][\"value\"];assert sum(1 for r in ev if r.get(\"note\",\"\").startswith(\"derived:\"))==2" "$2"' _ "$S3" "$A3"

# 3. the projection uses provenance words only where they apply
(cd "$WORK" && "$CLI" start --agent) >"$BOX/auto.md"
check render_tool_saw grep -q '^### Stage (tool saw) — ' "$BOX/auto.md"
check render_inherited grep -q '^### Objective (inherited) — ' "$BOX/auto.md"
check render_stage_line grep -q '^- tool saw: verified' "$BOX/auto.md"

# 4. (H3) verifier rules are report grammars, never command names: a command that only mentions a
#    test path is not a verification; a report from a framework we know is, and the exit code decides
post sA "$W" Bash '{"command":"ls -la"}' '{"stdout":"total 0","stderr":""}'
post sA "$W" Bash '{"command":"sed -n 1,3p tests/acceptance/x.sh"}' '{"stdout":"#!/bin/sh","stderr":""}'
post sA "$W" Bash '{"command":"cargo test"}' '{"stdout":"test result: ok. 12 passed; 0 failed","stderr":""}'
postfail sA "$W" "make my-own-runner" '"some framework nobody wrote a rule for\nnot ok 1 - parser\nok 2 - lexer\n# tests 2\n# fail 1\n"' 2
(cd "$WORK" && "$CLI" --json memory save --auto --session sA >/dev/null)
A4=$(latest_capsule)
check ls_not_verification python3 -c 'import json,sys;ev=json.load(open(sys.argv[1]))["fields"]["evidenceRefs"]["value"];assert not any("ls -la" in r["locator"] for r in ev)' "$A4"
check cargo_recognised python3 -c 'import json,sys;ev=json.load(open(sys.argv[1]))["fields"]["evidenceRefs"]["value"];assert any("cargo test" in r["locator"] and r.get("note","").startswith("derived: pass — test result: ok") for r in ev)' "$A4"
check path_mention_not_verification python3 -c 'import json,sys;ev=json.load(open(sys.argv[1]))["fields"]["evidenceRefs"]["value"];assert not any("sed -n" in r["locator"] for r in ev)' "$A4"
check tap_from_unknown_tool_by_exit_code python3 -c 'import json,sys;s=json.load(open(sys.argv[1]))["fields"]["stage"]["value"];assert "make my-own-runner` → fail (# tests 2" in s' "$A4"
check verifiers_shipped test -f "$PREFIX/bin/verifiers/v1.json"

# 5. a killed session's facts are folded at the next start, from its record alone
start_hook sB
post sB "$W" Write '{"file_path":"'"$W"'/cli.py","content":"y"}' '{}'
postfail sB "$W" "python3 -m unittest discover -v" '"Ran 9 tests in 0.02s\n\nFAILED (errors=2)\n"' 1
n_before=$(ls "$STORE" | grep -c '^[0-9a-f]\{64\}$')
start_hook sC
n_after=$(ls "$STORE" | grep -c '^[0-9a-f]\{64\}$')
check killed_folded_new_capsule test "$n_after" -gt "$n_before"
K=$(latest_capsule)
check killed_fold_stage python3 -c 'import json,sys;s=json.load(open(sys.argv[1]))["fields"]["stage"]["value"];assert "FAILED" not in s and "→ fail (Ran 9 tests" in s and "session sB was killed" in s' "$K"
check killed_fold_ledger grep -q '"origin":"hook_auto_save"' "$PREFIX/ledger/projections.jsonl"
check killed_marked python3 -c 'import json,sys;m=json.load(open(sys.argv[1]));assert m["end_kind"]=="killed"' "$PREFIX/sessions/sB/meta.json"
# a killed session with no tool events folds nothing
start_hook sD
n_d=$(ls "$STORE" | grep -c '^[0-9a-f]\{64\}$')
start_hook sE
check empty_killed_folds_nothing test "$(ls "$STORE" | grep -c '^[0-9a-f]\{64\}$')" = "$n_d"
# Repeated starts must not resurrect already folded facts or grow the lineage.
for repeated in sF sG sH; do
  start_hook "$repeated"
  check "repeated_start_no_checkpoint_$repeated" test "$(ls "$STORE" | grep -c '^[0-9a-f]\{64\}$')" = "$n_d"
done

# 6. provenance is validated fail-closed on save; an agent save carries none (declared by default)
set +e; out=$(printf '{"objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n","provenance":{"stage":"magic"}}' | (cd "$WORK" && "$CLI" --json memory save)); set -e
check bad_provenance_refused J "$out" 'assert o["result"]=="failed" and o["reason"]=="fields_json_invalid"'
set +e; out=$(printf '{"objective":"o","constraints":[],"stage":"s","unresolved":[],"evidenceRefs":[],"next":"n","provenance":{"bogus":"derived"}}' | (cd "$WORK" && "$CLI" --json memory save)); set -e
check unknown_field_provenance_refused J "$out" 'assert o["result"]=="failed"'
printf '{"objective":"o2","constraints":[],"stage":"s2","unresolved":[],"evidenceRefs":[],"next":"n2"}' | (cd "$WORK" && "$CLI" --json memory save >/dev/null)
check agent_save_no_provenance python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert "provenance" not in c and c["fields"]["stage"]["value"]=="s2"' "$(latest_capsule)"

# 7. the derived stage after a kill is what a resumed session reads first (no "auto-save" boilerplate)
check no_boilerplate_wording sh -c '! grep -rq "auto-save by the tool at" "$1"' _ "$STORE"

printf '\nsummary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
