#!/bin/sh
# Workflow v0: the phase machine. Forward one step needs the spec's conditions;
# backward is re-planning; skipping is refused; a refusal never blocks the save;
# no phase request → no workflow key and a projection identical to today's.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${P3C_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/p3c-workflow.XXXXXX")}
[ -n "${P3C_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; WORK="$BOX/work"; PLAIN="$BOX/plain"; BAD="$BOX/badspec"
mkdir -p "$PREFIX/home" "$WORK" "$PLAIN" "$BAD"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=p3c\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"; export CORD_PLG_PREFIX="$PREFIX"
for d in "$WORK" "$PLAIN" "$BAD"; do
  git -C "$d" init -q; git -C "$d" config user.email x@y; git -C "$d" config user.name x
  printf 'x\n' >"$d/f"; git -C "$d" add f; git -C "$d" commit -qm base
done

ok=0; bad=0
check() { name=$1; shift; if "$@" >/dev/null 2>&1; then ok=$((ok+1)); printf 'ok %s\n' "$name"; else bad=$((bad+1)); printf 'not ok %s\n' "$name" >&2; fi; }
save() { d=$1; shift; printf '%s' "$1" | (cd "$d" && "$CLI" --json memory save); }
wf() { python3 -c 'import json,sys;o=json.load(open(sys.argv[1]));w=o.get("workflow") or {};print(o["result"],w.get("phase"),w.get("refused"),",".join(w.get("blocking",[])),",".join(w.get("can_advance_to",[])))' "$1"; }
F='"objective":"ship X","constraints":["one object"],"stage":"s","next":"n"'

# 1. frame; skip refused (saved, phase stays); plan; execute needs touched files
save "$WORK" "{\"phase\":\"frame\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >"$BOX/1.json"
check frame_entered test "$(wf "$BOX/1.json")" = "pass frame None  plan"
save "$WORK" "{\"phase\":\"execute\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >"$BOX/2.json"
check skip_refused_saved test "$(wf "$BOX/2.json")" = "pass frame phase_skip next_allowed:plan plan"
check skip_still_wrote_capsule python3 -c 'import json,sys;a=json.load(open(sys.argv[1]));b=json.load(open(sys.argv[2]));assert a["capsule_sha256"]!=b["capsule_sha256"]' "$BOX/1.json" "$BOX/2.json"
save "$WORK" "{\"phase\":\"plan\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >"$BOX/3.json"
check plan_entered test "$(wf "$BOX/3.json")" = "pass plan None  execute"
save "$WORK" "{\"phase\":\"execute\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >"$BOX/4.json"
check leave_plan_needs_obligations_and_plan_file test "$(wf "$BOX/4.json")" = "pass plan phase_blocked unresolved_empty,evidence_below_1 execute"
printf 'the plan\n' >"$WORK/plan.md"
save "$WORK" "{\"phase\":\"execute\",$F,\"unresolved\":[\"u1\",\"u2\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/5.json"
check execute_entered test "$(wf "$BOX/5.json")" = "pass execute None  verify"
(cd "$WORK" && "$CLI" start --agent) >"$BOX/p5.md" 2>&1 || true
check projection_phase_line grep -q '^- workflow: coding/v0 · phase execute (entered at .*) · next: verify$' "$BOX/p5.md"

# 2. obligations closed during execute without evidence: verify is entered, finish is blocked
save "$WORK" "{\"phase\":\"verify\",$F,\"unresolved\":[],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/6.json"
check verify_entered test "$(wf "$BOX/6.json")" = "pass verify None  "
(cd "$WORK" && "$CLI" start --agent) >"$BOX/p6.md" 2>&1 || true
check projection_names_blocker grep -q '^- to leave verify: 2_obligation(s)_closed_since_plan_without_evidence$' "$BOX/p6.md"
save "$WORK" "{\"phase\":\"finish\",$F,\"unresolved\":[],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/7.json"
check premature_finish_blocked test "$(wf "$BOX/7.json")" = "pass verify phase_blocked 2_obligation(s)_closed_since_plan_without_evidence "
save "$WORK" "{\"phase\":\"finish\",$F,\"unresolved\":[],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"},{\"locator\":\"f\",\"note\":\"tests 2/2\"}]}" >"$BOX/8.json"
check finish_with_evidence test "$(wf "$BOX/8.json")" = "pass finish None  "
(cd "$WORK" && "$CLI" start --agent) >"$BOX/p8.md" 2>&1 || true
# E17: a terminal phase closes the work; the next read is fresh with the finished work named
check projection_finished grep -q '^## Previous work here is finished (nothing inherited)$' "$BOX/p8.md"

# 3. carry-over, inheritance, going back
save "$WORK" "{\"phase\":\"plan\",$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/9.json"
check back_to_plan_allowed test "$(wf "$BOX/9.json")" = "pass plan None  execute"
save "$WORK" "{$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/10.json"
check no_request_inherits_phase test "$(wf "$BOX/10.json")" = "pass plan None  execute"
save "$WORK" "{\"phase\":\"execute\",$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >/dev/null
save "$WORK" "{\"phase\":\"verify\",$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >/dev/null
save "$WORK" "{\"phase\":\"finish\",$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/11.json"
check finish_with_open_obligation_blocked test "$(wf "$BOX/11.json")" = "pass verify phase_blocked unresolved_not_empty_use_carry_over "
save "$WORK" "{\"phase\":\"finish\",\"carry_over\":true,$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[{\"locator\":\"plan.md\",\"note\":\"plan\"}]}" >"$BOX/12.json"
check finish_with_carry_over test "$(wf "$BOX/12.json")" = "pass finish None  "
(cd "$WORK" && "$CLI" start --agent) >"$BOX/p12.md" 2>&1 || true
check projection_carried_over sh -c 'grep -q "carried over — put these in your first save" "$1" && grep -q "^  - u3$" "$1"' _ "$BOX/p12.md"
CAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/12.json")
check capsule_workflow_shape python3 -c 'import json,sys;w=json.load(open(sys.argv[1]))["workflow"];assert w["spec"]=="coding/v0" and w["phase"]=="finish" and w["carry_over"] is True and [h["left"] for h in w["history"]][:3]==["frame","plan","execute"] and w["history"][1]["unresolved"]==["u1","u2"]' "$CAP"
check ledger_records_phase sh -c 'grep "\"kind\":\"checkpoint\"" "$1/ledger/projections.jsonl" | tail -1 | grep -q "\"phase_from\":\"verify\",\"phase_to\":\"finish\""' _ "$PREFIX"

# 4. no phase ever → no workflow key; projection has no workflow line
save "$PLAIN" "{$F,\"unresolved\":[\"a\"],\"evidenceRefs\":[]}" >"$BOX/plain.json"
PCAP=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capsule_locator"][7:])' "$BOX/plain.json")
check plain_capsule_has_no_workflow python3 -c 'import json,sys;c=json.load(open(sys.argv[1]));assert "workflow" not in c' "$PCAP"
check plain_result_has_no_workflow python3 -c 'import json,sys;assert "workflow" not in json.load(open(sys.argv[1]))' "$BOX/plain.json"
(cd "$PLAIN" && "$CLI" start --agent) >"$BOX/pplain.md" 2>&1 || true
check plain_projection_no_workflow_line sh -c '! grep -q "^- workflow:" "$1"' _ "$BOX/pplain.md"

# 5. bad spec selection: save succeeds, refused=workflow_spec_invalid, no workflow key; unknown phase refused
printf '{"spec":"nope/v9"}\n' >"$BAD/cord-workflow.json"
save "$BAD" "{\"phase\":\"frame\",$F,\"unresolved\":[],\"evidenceRefs\":[]}" >"$BOX/bad.json"
check bad_spec_refused_but_saved test "$(wf "$BOX/bad.json")" = "pass None workflow_spec_invalid  "
# Preserve the explicit handoff while testing an unknown phase. Dropping it
# with an open obligation correctly reopens the terminal task instead.
save "$WORK" "{\"phase\":\"nonsense\",\"carry_over\":true,$F,\"unresolved\":[\"u3\"],\"evidenceRefs\":[]}" >"$BOX/unk.json"
check unknown_phase_refused test "$(wf "$BOX/unk.json")" = "pass finish unknown_phase  "
check retired_workflow_is_oracle_only sh -c 'test ! -e "$1/bin/lib/plg-workflow.py" && test -f "$2/tests/oracle/lib/plg-workflow.py"' _ "$PREFIX" "$ROOT"

# 6. CLI surface: --phase / --carry-over, workflow show, misuse
save "$WORK" "{\"phase\":\"plan\",$F,\"unresolved\":[\"u4\"],\"evidenceRefs\":[{\"locator\":\"plan.md\"}]}" >/dev/null
out=$(printf '%s' "{$F,\"unresolved\":[\"u4\"],\"evidenceRefs\":[{\"locator\":\"plan.md\"}]}" | (cd "$WORK" && "$CLI" --json memory save --phase execute))
check cli_phase_flag python3 -c 'import json,sys;w=json.loads(sys.argv[1])["workflow"];assert w["phase"]=="execute" and w["requested"]=="execute"' "$out"
(cd "$WORK" && "$CLI" --json workflow show) >"$BOX/show.json"
check cli_workflow_show_json python3 -c 'import json,sys;w=json.load(open(sys.argv[1]))["workflow"];assert w["phase"]=="execute" and w["next_phase"]=="verify" and w["history"][-1]=="plan"' "$BOX/show.json"
(cd "$WORK" && "$CLI" workflow show) >"$BOX/show.txt"
check cli_workflow_show_text sh -c 'grep -q "^workflow: coding/v0 · phase execute" "$1" && grep -q "^  next: verify" "$1"' _ "$BOX/show.txt"
out=$(printf 'plain text\n' | (cd "$WORK" && "$CLI" --json memory save --phase verify) || true)
check cli_phase_needs_json_fields python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="failed" and o["reason"]=="workflow_phase_needs_fields"' "$out"
out=$(cd "$WORK" && "$CLI" --json start --phase verify 2>&1 || true)
check cli_phase_only_with_save python3 -c 'import json,sys;o=json.loads(sys.argv[1]);assert o["result"]=="failed" and "only valid with memory save" in o["reason"]' "$out"
(cd "$PLAIN" && "$CLI" workflow show) >"$BOX/show-plain.txt"
check cli_show_none grep -q '^workflow: none' "$BOX/show-plain.txt"
check help_lists_workflow sh -c '"$1" help | grep -q "^  workflow show"' _ "$CLI"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
