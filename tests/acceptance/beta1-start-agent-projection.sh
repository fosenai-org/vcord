#!/bin/sh
# `start --agent` renders the bare start result for an Agent to read at session
# start. It is a read-only view over the JSON contract: it never registers or
# replaces a selection, names no vendor, and stays bounded.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-agent-projection.XXXXXX")")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"
WORK="$BOX/work"
mkdir -p "$PREFIX" "$PREFIX/home" "$WORK"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=test\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
git -C "$WORK" init -q
git -C "$WORK" config user.email test@example.invalid
git -C "$WORK" config user.name Test
printf 'one\n' >"$WORK/work.txt"
git -C "$WORK" add work.txt
git -C "$WORK" commit -qm base
CLI="$PREFIX/bin/cord-plg"
HEAD_SHORT=$(git -C "$WORK" rev-parse --short HEAD)

ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }

# 1. fresh workspace: ready, no continuation, fresh facts match git
(cd "$WORK" && "$CLI" start --agent) >"$BOX/fresh.md" 2>"$BOX/fresh.err"
check fresh_exit_zero test -s "$BOX/fresh.md"
check fresh_is_ready grep -q '^- result: ready$' "$BOX/fresh.md"
check fresh_mode grep -q '^- mode: fresh$' "$BOX/fresh.md"
check fresh_no_continuation sh -c '! grep -q "^## Continuation" "$1"' _ "$BOX/fresh.md"
check fresh_facts_head grep -q "^- head: $HEAD_SHORT\$" "$BOX/fresh.md"
check fresh_facts_clean grep -q '^- dirty_files: 0$' "$BOX/fresh.md"
check fresh_bounded test "$(wc -c <"$BOX/fresh.md" | tr -d ' ')" -le 8192
check names_no_vendor sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1"' _ "$BOX/fresh.md"
check facts_marked_non_authority grep -q 'not authority' "$BOX/fresh.md"

# 2. after a checkpoint: resume with continuation and untrusted-navigation marker
# (A JSON save with a summary; plain-text saves are being retired.)
printf '%s' '{"summary":"Implement the parser next; tests are already frozen.","objective":"parser","constraints":[],"stage":"tests frozen","unresolved":[],"evidenceRefs":[],"next":"implement the parser"}' \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/create.json" 2>"$BOX/create.err"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/resume.md" 2>"$BOX/resume.err"
check resume_is_ready grep -q '^- result: ready$' "$BOX/resume.md"
check resume_has_continuation grep -q '^## Continuation' "$BOX/resume.md"
check resume_capsule_sha grep -Eq '^- capsule_sha256: (sha256:)?[0-9a-f]{64}$' "$BOX/resume.md"
check resume_summary_present grep -q '^- summary: Implement the parser next' "$BOX/resume.md"
check resume_summary_untrusted grep -q 'untrusted navigation' "$BOX/resume.md"

# 3. dirty tree after a checkpoint is the basis moving forward (M2 ⓪): a resume
#    that names it, fresh facts still shown, projection itself writes nothing
printf 'two\n' >>"$WORK/work.txt"
set +e
(cd "$WORK" && "$CLI" start --agent) >"$BOX/dirty.md" 2>"$BOX/dirty.err"; dirty_ec=$?
set -e
check dirty_is_resume test "$dirty_ec" -eq 0
check dirty_mode_resume grep -q '^- mode: resume$' "$BOX/dirty.md"
check dirty_basis_line grep -q '^- basis: git .* (same); state changed since checkpoint$' "$BOX/dirty.md"
check dirty_counted grep -q '^- dirty_files: 1$' "$BOX/dirty.md"
check projection_writes_nothing_in_workspace test "$(git -C "$WORK" status --porcelain | wc -l | tr -d ' ')" -eq 1
git -C "$WORK" checkout -q -- work.txt

# 4. read-only guard: cannot combine with --json / --fresh / explicit handoff; only start accepts it
set +e
(cd "$WORK" && "$CLI" --json start --agent) >"$BOX/g1.out" 2>&1; g1=$?
(cd "$WORK" && "$CLI" start --agent --fresh) >"$BOX/g2.out" 2>&1; g2=$?
(cd "$WORK" && "$CLI" start --agent --capsule "$BOX/x" --sha256 sha256:0 --request "$BOX/r") >"$BOX/g3.out" 2>&1; g3=$?
(cd "$WORK" && "$CLI" doctor --agent) >"$BOX/g4.out" 2>&1; g4=$?
set -e
check guard_json test "$g1" -ne 0
check guard_fresh test "$g2" -ne 0
check guard_explicit test "$g3" -ne 0
check guard_other_command test "$g4" -ne 0
check guard_fresh_did_not_register sh -c '! ls "$1/workspace-checkpoints" 2>/dev/null | grep -q fresh' _ "$PREFIX"

# 5. failure still renders a readable projection and a non-zero exit
NOGIT="$BOX/nogit"; mkdir -p "$NOGIT"
set +e
(cd "$NOGIT" && "$CLI" start --agent) >"$BOX/fail.md" 2>"$BOX/fail.err"; fail_ec=$?
set -e
check fail_exit_nonzero test "$fail_ec" -ne 0
check fail_is_failed grep -q '^- result: failed$' "$BOX/fail.md"
check fail_has_reason grep -q '^- reason: workspace_not_git$' "$BOX/fail.md"
check fail_has_next grep -q '^- next: ' "$BOX/fail.md"
check fail_no_coding_go_ahead sh -c '! grep -q "Continue the user.s coding work" "$1"' _ "$BOX/fail.md"

# 7. classified expiry (policy v0): structured v3 checkpoint, validity per field
git -C "$WORK" checkout -q -- work.txt
printf 'e1\n' >"$WORK/evidence.txt"; git -C "$WORK" add evidence.txt; git -C "$WORK" commit -qm evidence
EV_SHA=sha256:$(python3 -c 'import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$WORK/evidence.txt")
printf '%s' "{\"objective\":\"ship X\",\"constraints\":[\"one object\",\"no PR\"],\"stage\":\"half done\",\"unresolved\":[\"doctor json missing\"],\"evidenceRefs\":[{\"locator\":\"evidence.txt\",\"sha256\":\"$EV_SHA\",\"note\":\"4/4\"}],\"next\":{\"state\":\"unknown\",\"reason\":\"blocked on owner\"}}" \
  | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/v3.json" 2>"$BOX/v3.err"
check v3_create_pass python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));assert o["result"]=="pass"' "$BOX/v3.json"
V3_CAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/v3.json")
check v3_schema python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));assert d["schema_version"].endswith("/v3") and set(d["fields"])=={"objective","constraints","stage","unresolved","evidenceRefs","next"}' "$V3_CAP"
cp "$V3_CAP" "$BOX/v3-before.json"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v3-resume.md" 2>"$BOX/v3-resume.err"
check v3_resume_all_fresh sh -c 'grep -q "^### Unresolved obligations (never dropped) — fresh$" "$1" && grep -q "^### Objective — fresh$" "$1" && grep -q "^### Stage — fresh$" "$1"' _ "$BOX/v3-resume.md"
check v3_unknown_reason_verbatim grep -q '^- unknown (blocked on owner)$' "$BOX/v3-resume.md"
check v3_order_unresolved_before_objective python3 - "$BOX/v3-resume.md" <<'PY'
import sys; t=open(sys.argv[1]).read()
assert t.index("### Unresolved") < t.index("### Objective") < t.index("### Constraints") < t.index("### Next") < t.index("### Evidence") < t.index("### Stage") < t.index("### Summary") < t.index("## Fresh workspace facts")
PY
# Task3b: cross a clock second, compare raw bytes (no timestamp normalization).
sleep 1
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v3-repeat.md"
(cd "$WORK" && "$CLI" start --hook) >"$BOX/v3-hook.md"
check same_state_identical_bytes cmp -s "$BOX/v3-resume.md" "$BOX/v3-repeat.md"
check hook_matches_agent_bytes cmp -s "$BOX/v3-resume.md" "$BOX/v3-hook.md"
check generated_absent_all_modes sh -c '! grep -q "^- generated:" "$@"' _ "$BOX/fresh.md" "$BOX/resume.md" "$BOX/fail.md" "$BOX/v3-hook.md"
check basis_after_stable_content python3 - "$BOX/v3-resume.md" <<'PY'
import sys
t=open(sys.argv[1]).read()
assert t.index('### Constraints') < t.index('## Current basis observation') < t.index('## Instruction')
PY
check observation_time_stays_in_ledger python3 - "$PREFIX/ledger/projections.jsonl" <<'PY'
import json,sys
rows=[json.loads(l) for l in open(sys.argv[1])]
rows=[r for r in rows if r.get('kind')=='projection']
assert len(rows)>=2 and all(r.get('ts') for r in rows)
assert rows[-1]['ts'] != rows[-3]['ts']
PY
check v3_evidence_locator_only sh -c '! grep -q "^e1$" "$1" && grep -q "evidence.txt — 4/4" "$1"' _ "$BOX/v3-resume.md"
# code moves: durable half stays fresh, code-bound half goes stale, next needs review, evidence sha mismatch is invalid
printf 'e2\n' >"$WORK/evidence.txt"; git -C "$WORK" commit -qam "move head"
set +e
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v3-drift.md" 2>"$BOX/v3-drift.err"; drift_ec=$?
set -e
check v3_forward_is_resume test "$drift_ec" -eq 0
check v3_forward_mode grep -q '^- mode: resume$' "$BOX/v3-drift.md"
check v3_drift_durable_fresh sh -c 'grep -q "^### Unresolved obligations (never dropped) — fresh$" "$1" && grep -q "^### Objective — fresh$" "$1" && grep -q "^### Constraints — fresh$" "$1"' _ "$BOX/v3-drift.md"
check v3_drift_stage_stale grep -q '^### Stage — stale$' "$BOX/v3-drift.md"
check v3_drift_next_needs_review grep -q '^### Next — needs_review$' "$BOX/v3-drift.md"
check v3_drift_evidence_invalid grep -q '^- invalid: evidence.txt' "$BOX/v3-drift.md"
check v3_drift_basis_line grep -q '^- basis: git .* → now .* (moved)' "$BOX/v3-drift.md"
check real_drift_changes_output_not_durable_prefix python3 - "$BOX/v3-resume.md" "$BOX/v3-drift.md" <<'PY'
import sys
a,b=[open(p).read() for p in sys.argv[1:]]
assert a!=b
assert a.split('### Next')[0] == b.split('### Next')[0]
assert b.index('### Constraints') < b.index('- basis:')
PY
check v3_render_does_not_write cmp -s "$BOX/v3-before.json" "$V3_CAP"
check v3_touched_files_recorded python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));assert [e["path"] for e in d["touched_files"]]==["evidence.txt"] and d["touched_files"][0]["sha256"].startswith("sha256:")' "$V3_CAP"
check v3_drift_touched_named grep -q '^- touched files changed: evidence.txt' "$BOX/v3-drift.md"
# 7b. three tiers (policy v0.1): only files this work did not touch changed →
# needs_review, not stale; a touched file changed → stale; forward movement resumes
printf '%s' '{"objective":"ship X","constraints":[],"stage":"half done","unresolved":[],"evidenceRefs":[],"next":"finish"}' \
  | (cd "$WORK" && "$CLI" --json memory save) >"$BOX/v3b.json" 2>&1
V3B_CAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/v3b.json")
check v3b_touched_is_since_parent python3 -c 'import json,sys;d=json.load(open(sys.argv[1]));assert [e["path"] for e in d["touched_files"]]==["evidence.txt"], d["touched_files"]' "$V3B_CAP"
printf 'unrelated\n' >"$WORK/other.txt"; git -C "$WORK" add other.txt; git -C "$WORK" commit -qm "someone else"
set +e
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v3-elsewhere.md" 2>"$BOX/v3-elsewhere.err"; else_ec=$?
set -e
check tier_forward_resumes test "$else_ec" -eq 0
check tier_elsewhere_line grep -q '^- 1 file(s) changed elsewhere, none of the 1 this work touched' "$BOX/v3-elsewhere.md"
check tier_elsewhere_stage_needs_review grep -q '^### Stage — needs_review$' "$BOX/v3-elsewhere.md"
check tier_elsewhere_evidence_needs_review grep -q '^### Evidence (locators only; read on demand) — needs_review$' "$BOX/v3-elsewhere.md"
check tier_elsewhere_durable_fresh sh -c 'grep -q "^### Objective — fresh$" "$1" && grep -q "^### Constraints — fresh$" "$1"' _ "$BOX/v3-elsewhere.md"
printf 'e3\n' >"$WORK/evidence.txt"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v3-touched.md" 2>"$BOX/v3-touched.err" || true
check tier_touched_line grep -q '^- touched files changed: evidence.txt' "$BOX/v3-touched.md"
check tier_touched_stage_stale grep -q '^### Stage — stale$' "$BOX/v3-touched.md"
git -C "$WORK" checkout -q -- evidence.txt

# 7c. obligation closure needs evidence: obligations gone since the parent with
# no evidence recorded → unresolved needs_review + header line; with evidence → fresh
printf '%s' '{"objective":"ship X","constraints":[],"stage":"half done","unresolved":["a","b"],"evidenceRefs":[],"next":"finish"}' \
  | (cd "$WORK" && "$CLI" --json memory save) >/dev/null 2>&1
printf '%s' '{"objective":"ship X","constraints":[],"stage":"done","unresolved":[],"evidenceRefs":[],"next":"none"}' \
  | (cd "$WORK" && "$CLI" --json memory save) >/dev/null 2>&1
(cd "$WORK" && "$CLI" start --agent) >"$BOX/closed-noev.md" 2>&1 || true
check closure_no_evidence_header grep -q '^- 2 obligation(s) closed since the previous checkpoint with no evidence recorded' "$BOX/closed-noev.md"
check closure_no_evidence_unresolved_needs_review grep -q '^### Unresolved obligations (never dropped) — needs_review$' "$BOX/closed-noev.md"
check closure_save_not_blocked sh -c 'cd "$1" && "$2" --json start | python3 -c "import json,sys;o=json.load(sys.stdin);assert o[\"result\"]==\"ready\""' _ "$WORK" "$CLI"
printf '%s' '{"objective":"ship X","constraints":[],"stage":"done","unresolved":[],"evidenceRefs":[{"locator":"evidence.txt","note":"tests 4/4"}],"next":"none"}' \
  | (cd "$WORK" && "$CLI" --json memory save) >/dev/null 2>&1
(cd "$WORK" && "$CLI" start --agent) >"$BOX/closed-ev.md" 2>&1 || true
check closure_with_evidence_fresh sh -c 'grep -q "^### Unresolved obligations (never dropped) — fresh$" "$1" && ! grep -q "closed since the previous checkpoint" "$1"' _ "$BOX/closed-ev.md"
# rejections and legacy
printf '%s' '{"objective":"x","bogus":1}' | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/v3-bad.json" 2>&1 || true
check v3_unknown_key_rejected grep -q 'fields_unknown_key:bogus' "$BOX/v3-bad.json"
printf '%s' '{"objective":{"state":"unknown"}}' | (cd "$WORK" && "$CLI" --json checkpoint create) >"$BOX/v3-bad2.json" 2>&1 || true
check v3_unknown_needs_reason grep -q 'field_unknown_needs_reason:objective' "$BOX/v3-bad2.json"
# A v2 (summary-only) capsule as older installs wrote it; saves no longer can.
sh "$ROOT/tests/acceptance/fixtures/legacy-record.sh" "$PREFIX" "$(CDPATH= cd -- "$WORK" && pwd -P)" text 'plain legacy summary' >"$BOX/v2.json" 2>&1
(cd "$WORK" && "$CLI" start --agent) >"$BOX/v2-resume.md" 2>&1
check legacy_text_still_v2 grep -q "plain legacy summary" "$BOX/v2-resume.md"

# 8. activation budget (policy v0 Q2): over 8 KB, drop from the tail; obligations and drift verdict never dropped
python3 - >"$BOX/big.json" <<'PY'
import json
# input stays under the 8192-byte stdin cap; the rendered view (derived summary,
# headers, validity tags) is larger, which is exactly what the budget must handle
big=lambda n,w: [("%s-%02d "%(w,i))+("x"*480) for i in range(n)]
doc={"objective":"o "+"y"*990,"constraints":big(5,"c"),"stage":"s "+"z"*990,
  "unresolved":["obligation-%02d must not be lost"%i for i in range(12)],
  "evidenceRefs":[{"locator":"ev-%02d.txt"%i,"note":"n"*240} for i in range(6)],
  "next":"n "+"w"*990}
raw=json.dumps(doc); assert len(raw.encode())<=8192, len(raw.encode()); print(raw)
PY
(cd "$WORK" && "$CLI" --json checkpoint create) <"$BOX/big.json" >"$BOX/big-create.json" 2>&1 || true
check big_create_pass python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["result"]=="pass"' "$BOX/big-create.json"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/big.md" 2>"$BOX/big.err"; big_ec=$?
check big_exit_zero test "$big_ec" -eq 0
check big_within_budget test "$(wc -c <"$BOX/big.md" | tr -d ' ')" -le 8192
check big_is_markdown_not_json grep -q '^# Cord PLG handoff projection$' "$BOX/big.md"
check big_all_obligations_present test "$(grep -c '^- \[[0-9]*\] obligation-' "$BOX/big.md")" = 12
check big_drift_verdict_present grep -q '^- basis: git' "$BOX/big.md"
# W3 N2–N3: whole items under a kept shell; what is left out is named.
check big_omitted_line grep -q '^## Omitted (over budget)$' "$BOX/big.md"
check big_omitted_names_sections grep -Eq '^- Not shown within the 8192-byte first screen: .*sections .*(facts|summary|stage)' "$BOX/big.md"
check big_objective_kept_before_tail python3 - "$BOX/big.md" <<'PY'
import sys; t=open(sys.argv[1]).read()
# objective and next are chosen first; facts/summary/stage go before them
assert "### Objective" in t and "### Next" in t
named = next(l for l in t.splitlines() if l.startswith("- Not shown within"))
for name in ("facts","summary","stage"):
    assert name in named or ("### Stage" in t and name == "stage") or ("## Fresh workspace facts" in t and name == "facts")
PY
check big_render_read_only sh -c 'cd "$1" && "$2" start --agent >/dev/null 2>&1; "$2" --json start | python3 -c "import json,sys;o=json.load(sys.stdin);assert o[\"result\"]==\"ready\""' _ "$WORK" "$CLI"

# 6. product stays runtime-neutral
check no_runtime_discovery_in_product sh -c '! grep -Eiq "codex|grok|claude|chatgpt|command -v .*agent|/Applications/" "$1"' _ "$ROOT/rust/src/projection.rs"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
