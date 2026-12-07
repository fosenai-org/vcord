#!/bin/sh
# P3: the MCP server is a thin shell over the CLI contract. One stdio session
# drives initialize → tools/list → fresh start → save → resume → show → revoke →
# rollback → resources, then negatives: unknown tool, bad workspace, missing
# fields, non-JSON line. The projection ledger must record trigger=mcp.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PRODUCT_ROOT=${PLG_PRODUCT_ROOT:-$ROOT}
BOX=${P3_MCP_BOX:-$(mktemp -d "${TMPDIR:-/tmp}/p3-mcp-server.XXXXXX")}
[ -n "${P3_MCP_BOX:-}" ] || trap 'rm -rf "$BOX"' EXIT
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; WORK="$BOX/work"; OTHER="$BOX/other"
mkdir -p "$PREFIX/home" "$WORK" "$OTHER"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=p3\n' >"$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
CLI="$PREFIX/bin/cord-plg"
for d in "$WORK" "$OTHER"; do
  git -C "$d" init -q; git -C "$d" config user.email x@y; git -C "$d" config user.name x
  printf 'x\n' >"$d/f"; git -C "$d" add f; git -C "$d" commit -qm base
done

ok=0; bad=0
check() { name=$1; shift; if "$@" >/dev/null 2>&1; then ok=$((ok+1)); printf 'ok %s\n' "$name"; else bad=$((bad+1)); printf 'not ok %s\n' "$name" >&2; fi; }

python3 - "$CLI" "$WORK" "$OTHER" "$BOX/session.json" <<'PY'
import json,subprocess,sys
cli,ws,other,out=sys.argv[1:]
import os
env=dict(os.environ); env["CORD_PLG_MCP_TOOLS"]="core"
p=subprocess.Popen([cli,"mcp"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=other,env=env)
log={}
def rpc(key,i,method,params=None):
    p.stdin.write(json.dumps({"jsonrpc":"2.0","id":i,"method":method,"params":params or {}})+"\n"); p.stdin.flush()
    log[key]=json.loads(p.stdout.readline()); return log[key]
def call(key,i,name,args): return rpc(key,i,"tools/call",{"name":name,"arguments":args})
rpc("init",1,"initialize",{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"acceptance","version":"0"}})
p.stdin.write(json.dumps({"jsonrpc":"2.0","method":"notifications/initialized"})+"\n"); p.stdin.flush()
rpc("tools",2,"tools/list")
call("start_fresh",3,"memory_start",{"workspace":ws})
fields={"objective":"mcp objective","constraints":["c1"],"stage":"s","unresolved":["u1"],"evidenceRefs":[],"next":"n"}
call("save",4,"memory_save",{"workspace":ws,"fields":fields})
call("start_resume",5,"memory_start",{"workspace":ws})
call("show",6,"memory_show",{"workspace":ws})
call("revoke",7,"memory_revoke",{"workspace":ws,"unresolved":0})
first=log["save"]["result"]["structuredContent"]["capsule_sha256"].split(":")[1]
call("rollback",8,"memory_rollback",{"workspace":ws,"sha":first})
call("ls",9,"memory_ls",{})
rpc("resources",10,"resources/list")
rpc("capsule",11,"resources/read",{"uri":"cord-memory://workspace"+ws+"/capsule"})
rpc("projection",12,"resources/read",{"uri":"cord-memory://workspace"+ws+"/projection"})
call("unknown_tool",13,"nope",{})
call("bad_workspace",14,"memory_start",{"workspace":"/definitely/not/here"})
call("relative_workspace",15,"memory_start",{"workspace":"relative"})
call("missing_fields",16,"memory_save",{"workspace":ws,"fields":{"objective":"x"}})
call("extra_field",17,"memory_save",{"workspace":ws,"fields":dict(fields,bogus=1)})
call("other_is_independent",18,"memory_start",{"workspace":other})
# No-HEAD admission cannot establish known-zero declarations; the exact
# unavailable count is also exercised by the native no-HEAD unit control.
from pathlib import Path
empty=Path(other).parent/"no-head"; empty.mkdir()
subprocess.run(["git","init","-q",str(empty)],check=True)
# A separate connection probes admission; an already-selected connection must
# keep its task even when a later cwd points at this empty repository.
probe={"jsonrpc":"2.0","id":35,"method":"tools/call","params":{"name":"memory_start","arguments":{"workspace":str(empty)}}}
probe_run=subprocess.run([cli,"mcp"],cwd=empty,env=env,text=True,capture_output=True,input=json.dumps(probe)+"\n",timeout=30)
log["no_head"]=json.loads(probe_run.stdout)
# workflow through MCP: enter frame, skip refused (still saved), show, start carries workflow
call("wf_frame",30,"memory_save",{"workspace":ws,"fields":fields,"phase":"frame"})
call("wf_skip",31,"memory_save",{"workspace":ws,"fields":fields,"phase":"verify"})
call("wf_show",32,"workflow_show",{"workspace":ws})
call("wf_start",33,"memory_start",{"workspace":ws})
call("wf_bad_phase_type",34,"memory_save",{"workspace":ws,"fields":fields,"phase":7})
rpc("ping",19,"ping")
rpc("method_missing",20,"no/such")
p.stdin.write("this is not json\n"); p.stdin.flush(); log["parse"]=json.loads(p.stdout.readline())
p.stdin.write(json.dumps({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"memory_start","arguments":"str"}})+"\n"); p.stdin.flush(); log["bad_args"]=json.loads(p.stdout.readline())
p.stdin.close(); p.wait(timeout=30)
log["exit"]={"code":p.returncode,"stderr":p.stderr.read()}
json.dump(log,open(out,"w"))
PY

L="$BOX/session.json"
j() { python3 -c 'import json,sys; L=json.load(open(sys.argv[1])); exec(sys.argv[2])' "$L" "$1"; }
check initialize_protocol j 'assert L["init"]["result"]["protocolVersion"]=="2025-06-18" and L["init"]["result"]["serverInfo"]["name"]=="cord-memory"'
python3 - "$CLI" "$WORK" "$BOX/core.json" <<'PY'
import json,subprocess,sys
cli,ws,out=sys.argv[1:]
p=subprocess.Popen([cli,"mcp"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=ws)
log={}
def rpc(key,i,method,params=None):
    p.stdin.write(json.dumps({"jsonrpc":"2.0","id":i,"method":method,"params":params or {}})+"\n"); p.stdin.flush()
    log[key]=json.loads(p.stdout.readline()); return log[key]
rpc("init",1,"initialize",{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"acceptance","version":"0"}})
p.stdin.write(json.dumps({"jsonrpc":"2.0","method":"notifications/initialized"})+"\n"); p.stdin.flush()
rpc("tools",2,"tools/list")
rpc("ls",3,"tools/call",{"name":"memory_ls","arguments":{}})
rpc("inc",4,"tools/call",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":"half way","unresolved_add":["finish x"]}})
rpc("empty",5,"tools/call",{"name":"memory_save","arguments":{"workspace":ws}})
p.stdin.close(); p.wait(timeout=30); json.dump(log,open(out,"w"))
PY
check core_surface_three_tools python3 -c 'import json,sys;L=json.load(open(sys.argv[1]));assert [t["name"] for t in L["tools"]["result"]["tools"]]==["memory_start","memory_save","verify"]' "$BOX/core.json"
check core_surface_hides_others python3 -c 'import json,sys;L=json.load(open(sys.argv[1]));assert "error" in L["ls"] or L["ls"].get("result",{}).get("isError")' "$BOX/core.json"
check core_incremental_save python3 -c 'import json,sys;r=json.load(open(sys.argv[1]))["inc"]["result"];assert not r.get("isError") and r["structuredContent"]["result"]=="pass"' "$BOX/core.json"
check core_empty_save_rejected python3 -c 'import json,sys;L=json.load(open(sys.argv[1]));r=L["empty"];assert "error" in r or r["result"].get("isError")' "$BOX/core.json"
check incremental_inherits sh -c 'cd "$1" && "$2" --json memory show | python3 -c "import json,sys;c=json.load(sys.stdin)[\"capsule\"];f=c[\"fields\"];assert f[\"stage\"][\"value\"]==\"half way\" and \"finish x\" in f[\"unresolved\"][\"value\"] and c[\"provenance\"][\"objective\"]==\"inherited\" and c[\"provenance\"][\"stage\"]==\"declared\""' _ "$WORK" "$CLI"
check tools_list_three j 'assert [t["name"] for t in L["tools"]["result"]["tools"]]==["memory_start","memory_save","verify"]'
check tool_schema_partial_save j 'sch=L["tools"]["result"]["tools"][1]["inputSchema"]; assert "required" not in sch and set(sch["properties"])>={"stage_note","unresolved_add","unresolved_done","constraints_add","next","fields"}'
check no_head_not_known_zero j 'r=L["no_head"]["result"];s=r["structuredContent"];assert "declared checks: none" not in json.dumps(r) and s.get("evidence_basis",{}).get("declared_checks") is None'
check start_fresh_ready j 's=L["start_fresh"]["result"]["structuredContent"]; assert s["result"]=="ready" and s["mode"]=="fresh" and not L["start_fresh"]["result"].get("isError")'
check save_is_checkpoint_create j 's=L["save"]["result"]["structuredContent"]; assert s["command"]=="checkpoint_create" and s["result"]=="pass"'
check start_resume_after_save j 's=L["start_resume"]["result"]["structuredContent"]; assert s["result"]=="ready" and s["mode"]=="resume"'
check resume_text_is_projection j 't=L["start_resume"]["result"]["content"][0]["text"]; assert t.startswith("# Cord task state (navigation)") and "mcp objective" in t'
check retired_show_refused j 'assert L["show"]["error"]["code"] == -32602'
check retired_revoke_refused j 'assert L["revoke"]["error"]["code"] == -32602'
check retired_rollback_refused j 'assert L["rollback"]["error"]["code"] == -32602'
check retired_ls_refused j 'assert L["ls"]["error"]["code"] == -32602'
check resources_list j 'u=[r["uri"] for r in L["resources"]["result"]["resources"]]; assert "cord-memory://workspaces" in u and any(x.endswith("/work/projection") for x in u)'
check resource_capsule_is_current j 'c=json.loads(L["capsule"]["result"]["contents"][0]["text"]); assert c["fields"]["objective"]["value"]=="mcp objective" and c["fields"]["unresolved"]["state"]=="known"'
check resource_projection_markdown j 'assert L["projection"]["result"]["contents"][0]["mimeType"]=="text/markdown"'
check unknown_tool_is_rpc_error j 'assert L["unknown_tool"]["error"]["code"]==-32602'
check bad_workspace_is_tool_error j 'r=L["bad_workspace"]["result"]; assert r["isError"] and r["structuredContent"]["reason_class"]=="invalid_arguments"'
check relative_workspace_rejected j 'assert L["relative_workspace"]["result"]["isError"]'
check partial_fields_merge j 'r=L["missing_fields"]["result"]; assert not r.get("isError") and r["structuredContent"]["result"]=="pass"'
check extra_field_rejected j 'r=L["extra_field"]["result"]; assert r["isError"] and "bogus" in r["content"][0]["text"]'
check other_workspace_does_not_rebind j 's=L["other_is_independent"]["result"]["structuredContent"]; assert s["mode"]=="resume" and s["task_context"]["work_id"]==L["start_resume"]["result"]["structuredContent"]["task_context"]["work_id"]'
check wf_frame_entered j 'w=L["wf_frame"]["result"]["structuredContent"]["workflow"]; assert w["phase"]=="frame" and w["refused"] is None and w["can_advance_to"]==["plan"]'
check wf_skip_refused_but_saved j 'r=L["wf_skip"]["result"]; w=r["structuredContent"]["workflow"]; assert r["structuredContent"]["result"]=="pass" and w["refused"]=="phase_skip" and w["phase"]=="frame" and r["content"][0]["text"].startswith("saved; workflow stays in frame")'
check retired_wf_show_refused j 'assert L["wf_show"]["error"]["code"] == -32602'
check wf_start_carries_workflow j 'assert L["wf_start"]["result"]["structuredContent"]["workflow"]["phase"]=="frame"'
check wf_bad_phase_type_rejected j 'assert L["wf_bad_phase_type"]["result"]["isError"]'
check ping j 'assert L["ping"]["result"]=={}'
check method_not_found j 'assert L["method_missing"]["error"]["code"]==-32601'
check parse_error j 'assert L["parse"]["error"]["code"]==-32700'
check bad_arguments_type j 'assert L["bad_args"]["error"]["code"]==-32602'
# C2a: a host registration with CORD_PLG_MCP_DETAIL=compact gets the model-facing
# projection of the same native results; without it, machine clients keep the full result.
COMPACT="$BOX/compact"; mkdir -p "$COMPACT"; git -C "$COMPACT" init -q; git -C "$COMPACT" config user.email x@y; git -C "$COMPACT" config user.name x
printf 'x\n' >"$COMPACT/f"; git -C "$COMPACT" add f; git -C "$COMPACT" commit -qm base
python3 - "$CLI" "$COMPACT" "$BOX/detail.json" <<'PY'
import json,os,subprocess,sys,time
cli,ws,out=sys.argv[1:]; res={}
for detail in ("full","compact"):
    env=dict(os.environ); env.pop("CORD_PLG_MCP_DETAIL",None)
    if detail=="compact": env["CORD_PLG_MCP_DETAIL"]="compact"
    p=subprocess.Popen([cli,"mcp"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=ws,env=env)
    n=[0]; r={}
    def rpc(key,method,params=None):
        n[0]+=1; p.stdin.write(json.dumps({"jsonrpc":"2.0","id":n[0],"method":method,"params":params or {}})+"\n"); p.stdin.flush()
        r[key]=json.loads(p.stdout.readline())["result"]
    rpc("init","initialize",{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"acceptance","version":"0"}})
    fields={"objective":"o-"+detail,"constraints":["c"],"stage":"s","unresolved":["u1"],"evidenceRefs":[],"next":"n"}
    rpc("save","tools/call",{"name":"memory_save","arguments":{"workspace":ws,"fields":fields}})
    started=time.monotonic()
    rpc("start","tools/call",{"name":"memory_start","arguments":{"workspace":ws}})
    r["start_wall_ms"]=(time.monotonic()-started)*1000
    rpc("verify","tools/call",{"name":"verify","arguments":{"workspace":ws,"command":"echo compact-check"}})
    p.stdin.close(); p.wait(timeout=30); res[detail]=r
json.dump(res,open(out,"w"))
PY
d() { python3 -c "import json,sys;D=json.load(open(sys.argv[1]));F,C=D['full'],D['compact'];exec(sys.argv[2])" "$BOX/detail.json" "$1"; }
check compact_default_is_full d 'assert "agent_view" in F["start"]["structuredContent"] and "binding" in F["start"]["structuredContent"]'
check compact_start_view_and_state d 's=C["start"]["structuredContent"];assert s["result"]=="ready" and s["mode"]=="resume" and "u1" in s["view"] and json.loads(C["start"]["content"][0]["text"])==s and not {"agent_view","binding","continuation","receipt"}&set(s)'
check compact_save_keeps_hook_receipt d 's=C["save"]["structuredContent"];assert s["result"]=="pass" and s["capsule_sha256"].startswith("sha256:") and "capsule_locator" not in s'
# L4: what backs the saved fields is stated on every save and on the agent's own
# start — recorded runs by origin and the absence of any declared check.
check save_states_evidence_basis d 'for R in (F,C):
  b=R["save"]["structuredContent"]["evidence_basis"]; assert b["declared_checks"]==0 and b["recorded_runs"]==b["agent_chosen_runs"]+b["declared_runs"]
assert json.loads(C["save"]["content"][0]["text"])["evidence_basis"]==C["save"]["structuredContent"]["evidence_basis"]'
check start_names_absent_declared_checks d 'v=C["start"]["structuredContent"]["view"]; e=v.index("### Evidence"); assert "- declared checks: none in this workspace (.cord/verify.json absent or declares no commands)" in v[e:v.index("### Stage")] and "verification basis:" in v[e:]'
# L3: the agent's own start carries a decision frame (facts for its own judgement,
# never a verdict) and every save says where it leaves the obligations.
check start_has_decision_frame d 'v=C["start"]["structuredContent"]["view"]; i=v.index("## Decision summary (complete frame: details field=context)"); b=v[i:i+600]; assert "- objective:" not in b and "- obligations: closed" in b and "- instructions:" in b and "last verification" in b and "drift" not in b.lower(); assert i < v.index("### Unresolved")'
check save_states_decision_frame d 'for R in (F,C):
  f=R["save"]["structuredContent"]["decision_frame"]; assert set(f)>={"open","closed","steps_since_last_closure","edits_after_last_verification"} and f["open"]==1'
check compact_verify_keeps_outcome d 's=C["verify"]["structuredContent"];assert s["result"]=="pass" and s["exit_code"]==0 and "compact-check" in s["output_tail"] and "basis" not in s and {"schema","source","status","observation_id","execution_id","event_ref"}<=set(s["recording"])<={"schema","source","status","work_id","observation_id","execution_id","event_ref","execution_ref"}'
d 'size=lambda r:len(json.dumps(r["structuredContent"]));print("compact bytes", {k:(size(F[k]),size(C[k])) for k in ("start","save","verify")})' >&2
# Like the first-screen body, the user-facing report is common required text,
# not audit overhead to discard. Keep the original ratio on the remaining data.
check compact_task_identity_without_connection_metadata d 'for k in ("start","verify"):
  c=C[k]["structuredContent"]["task_context"]; f=F[k]["structuredContent"]["task_context"]; assert c=={"work_id":f["work_id"]} and f["trusted_user_input"] is False and f["binding"]=="mcp_connection"'
check compact_is_smaller d 'size=lambda r:len(json.dumps({k:v for k,v in r["structuredContent"].items() if k!="user_report"}));view=len(json.dumps(C["start"]["structuredContent"]["view"]));assert (size(C["start"])-view)*3<=size(F["start"])-view and all(size(C[k])*2<=size(F[k]) for k in ("save","verify"))'
check portable_report_bytes_bounded_for_small_task d 'assert all(len(json.dumps(R["save"]["structuredContent"]["user_report"]))<=5000 for R in (F,C))'
# W3 report delivery: an ordinary save carries no report and no digest of one; the facts stay.
check default_save_has_no_current_report_digest d 'for R in (F,C):
  u=R["save"]["structuredContent"]["user_report"]; assert u["report_status"]=="not_requested" and "text" not in u and "text_sha256" not in u and u["last_provided"] is None and "query" in u'
check mcp_save_default_keeps_facts d 'for R in (F,C):
  s=R["save"]["structuredContent"]; assert s["result"]=="pass" and s["capsule_sha256"].startswith("sha256:") and "decision_frame" in s and "evidence_basis" in s'
# W3: report:true provides a report on this connection; a second one on the same connection starts after the first; a new connection starts its own range.
python3 - "$CLI" "$COMPACT" "$BOX/report.json" <<'PY'
import json,os,subprocess,sys
cli,ws,out=sys.argv[1:]; res={}
big="很长的进展说明。"*118  # under the 1000-character field cap; stage_note + next together exceed 4 KiB
def session(detail,calls):
    env=dict(os.environ); env.pop("CORD_PLG_MCP_DETAIL",None)
    if detail=="compact": env["CORD_PLG_MCP_DETAIL"]="compact"
    p=subprocess.Popen([cli,"mcp"],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True,cwd=ws,env=env)
    r=[]
    for i,(name,args) in enumerate(calls,1):
        p.stdin.write(json.dumps({"jsonrpc":"2.0","id":i,"method":"initialize" if name=="init" else "tools/call","params":args})+"\n"); p.stdin.flush()
        r.append(json.loads(p.stdout.readline())["result"])
    p.stdin.close(); p.wait(timeout=30); return r
init=("init",{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"acceptance","version":"0"}})
for detail in ("full","compact"):
    res[detail]=session(detail,[init,
        ("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":"first report","report":True}}),
        ("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":big,"next":big,"report":True}})])
for detail in ("full", "compact"):
    res["window_" + detail]=session(detail,[init,
        ("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":"window begins","report":True}}),
        ("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":"WINDOW-PROGRESS"}}),
        ("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"next":"keep going","report":True}})])
res["reconnect"]=session("full",[init,("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":"after reconnect","report":True}})])
other = os.path.join(os.path.dirname(ws), "other")
res["worlds"]=session("full",[init,
    ("memory_save",{"name":"memory_save","arguments":{"workspace":ws,"stage_note":"world A","report":True}}),
    ("memory_save",{"name":"memory_save","arguments":{"workspace":other,"fields":{"objective":"world B","stage":"world B","next":"continue"},"report":True}})])
import shlex
u=res["worlds"][2]["structuredContent"]["user_report"]
cmd=[cli,*shlex.split(u["retrieve"])[1:]]
res["world_retrieve"]={}
for label,cwd in (("right",other),("wrong",ws)):
    q=subprocess.run(cmd,cwd=cwd,text=True,capture_output=True)
    res["world_retrieve"][label]={"code":q.returncode,"body":json.loads(q.stdout)}
# A report journal is retained for retrieval, not recovered as an unfinished
# host session when an actual host opens the same workspace.
recovery = os.path.join(os.path.dirname(ws), "report-recovery")
subprocess.run(["git", "clone", "-q", ws, recovery], check=True)
r = session("full", [init, ("memory_save", {"name":"memory_save", "arguments":{
    "workspace":recovery,"fields":{"objective":"recovery control","stage":"saved","next":"continue"},"report":True}})])
u = r[1]["structuredContent"]["user_report"]
def read_report():
    return json.loads(subprocess.check_output([cli,"--json","memory","report"],cwd=recovery,text=True))
before = read_report()
subprocess.run([cli,"start","--hook"],cwd=recovery,env=dict(os.environ,CORD_PLG_HOST="claude-code"),
    input=json.dumps({"session_id":"report-recovery-host","cwd":recovery,"hook_event_name":"SessionStart","source":"startup"}),
    text=True,capture_output=True,check=True)
after = read_report()
replay = json.loads(subprocess.check_output([cli,*shlex.split(u["retrieve"])[1:]],cwd=recovery,text=True))
res["report_recovery"]={"before":before,"after":after,"replay":replay,"provided":u}
json.dump(res,open(out,"w"))
PY
r() { python3 -c "import json,sys;D=json.load(open(sys.argv[1]));exec(sys.argv[2])" "$BOX/report.json" "$1"; }
check save_with_report_advances_provided_range r 'a,b=[x["structuredContent"]["user_report"] for x in D["full"][1:]]
assert a["report_status"]=="provided" and a["display"]=="unconfirmed" and a["scope"]["start"]==0 and a["scope"]["previous"] is None
assert b["scope"]["start"]>0 and b["scope"]["previous"]["report_sha256"]==a["text_sha256"] and a["connection_id"]==b["connection_id"] and "--report-id "+a["text_sha256"] in a["retrieve"]'
check explicit_report_compact_preserves_large_body r 'fb=D["full"][2]["structuredContent"]["user_report"]; cb=D["compact"][2]["structuredContent"]["user_report"]
assert len(fb["text"].encode())>4096 and "text" in cb and len(cb["text"].encode())>4096 and fb["text"].split("\n",1)[1]==cb["text"].split("\n",1)[1]'
check reconnect_starts_new_provided_range_and_says_so r 'u=D["reconnect"][1]["structuredContent"]["user_report"]
assert u["scope"]["previous"] is None and u["connection_id"]!=D["full"][1]["structuredContent"]["user_report"]["connection_id"] and ("first provision on this connection" in u["text"] or "本连接首次提供" in u["text"])'
check mcp_range_retains_progress_from_earlier_save r 'for detail in ("full","compact"):
  a=D["window_"+detail][1]["structuredContent"]["user_report"]; b=D["window_"+detail][3]["structuredContent"]["user_report"]
  assert "**This update:** WINDOW-PROGRESS" in b["text"] and "Previously recorded:** WINDOW-PROGRESS" not in b["text"], b
  assert b["scope"]["end"]>b["scope"]["start"] and b["scope"]["previous"]["report_sha256"]==a["text_sha256"], b
  assert "coverage in this connection range is unknown" in b["text"], b'
check mcp_connection_keeps_default_tasks_separate r 'a=D["worlds"][1]["structuredContent"]["user_report"]; b=D["worlds"][2]["structuredContent"]["user_report"]
assert a["connection_id"]==b["connection_id"] and a["scope"]["task_id"]!=b["scope"]["task_id"] and b["scope"]["previous"] is None
assert D["world_retrieve"]["right"]["code"]==0 and D["world_retrieve"]["right"]["body"]["text"]==b["text"]
assert D["world_retrieve"]["wrong"]["code"]!=0 and D["world_retrieve"]["wrong"]["body"]["reason_class"]=="report_task_mismatch"'
check report_scope_is_not_recovered_as_host_session r 'x=D["report_recovery"]; a=x["before"]; b=x["after"]
assert a["process"]["sessions"]==0 and b["process"]["sessions"]==1, (a["process"],b["process"])
assert b["process"]["killed_sessions"]==0 and a["work"]["capsule_sha256"]==b["work"]["capsule_sha256"], (a,b)
assert x["replay"]["text"]==x["provided"]["text"]'
check server_exits_clean_on_eof j 'assert L["exit"]["code"]==0 and L["exit"]["stderr"]==""'
check ledger_records_mcp_trigger sh -c 'grep -q "\"trigger\":\"mcp\"" "$1/ledger/projections.jsonl" && grep -q "\"origin\":\"mcp_save\"" "$1/ledger/projections.jsonl"' _ "$PREFIX"
check no_network_no_daemon sh -c '! grep -Eq "socket|http\.server|asyncio|daemon|fork\(" "$1"' _ "$ROOT/rust/src/mcp.rs"
check mcp_rejects_json_flag sh -c '"$1" --json mcp 2>&1 | grep -q "unexpected argument"' _ "$CLI"
check help_lists_mcp sh -c '"$1" help | grep -q "^  mcp "' _ "$CLI"

# A-arch-1: faults affect only the supplementary view, never turn unknown into zero.
if python3 - "$CLI" "$COMPACT" "$BOX" <<'PYFAULT'
import json, os, subprocess, sys
from pathlib import Path
cli, ws, box = map(Path, sys.argv[1:])
env={**os.environ, "CORD_PLG_MCP_DETAIL":"compact"}
p=subprocess.Popen([str(cli), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                   stderr=subprocess.PIPE, text=True, cwd=ws, env=env)
records=[]
def rpc(method, params):
    p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=len(records), method=method, params=params))+"\n")
    p.stdin.flush(); raw=json.loads(p.stdout.readline()); records.append(raw)
    assert "error" not in raw, raw
    return raw["result"]
def call(name, **args):
    r=rpc("tools/call", dict(name=name, arguments=dict(workspace=str(ws), **args)))
    assert not r.get("isError"), r
    return r

def start():
    r=call("memory_start")["structuredContent"]
    assert r["result"]=="ready", r
    return r["view"]
def commit():
    for args in (["add", ".cord/verify.json"], ["commit", "-qm", "declaration fixture"]):
        subprocess.run(["git", "-C", str(ws), *args], check=True, capture_output=True)

rpc("initialize", {})
declaration=ws/".cord/verify.json"; declaration.parent.mkdir(exist_ok=True)
try:
    declaration.write_text('{"commands":{"unit":"true"}}')
    v=start(); assert "partial" in v and "must be committed" in v and "declared checks: none" not in v
    saved=call("memory_save", stage_note="declaration not committed")
    assert saved["structuredContent"]["evidence_basis"]["declared_checks"] is None
    assert "must be committed" in json.dumps(saved)
    assert "; - " not in saved["structuredContent"]["next"]
    commit(); assert "declared checks: 1 declared" in start()
    declaration.write_text('{'); commit()
    v=start(); assert "not valid JSON" in v and "declared checks: none" not in v
    declaration.write_text('{"commands":{}}'); commit()
    assert "declared checks: none" in start()
    declaration.unlink()
    v=start(); assert "unavailable" in v and "declared checks: none" not in v
    commit(); assert "declared checks: none" in start()
    grammar=cli.parent/"verifiers/v1.json"; original=grammar.read_bytes()
    try:
        grammar.write_text('{')
        v=start(); assert "task views unavailable:" in v and "invalid verifier grammar" in v
        assert "no verification run recorded" not in v and "## Decision " not in v
    finally:
        grammar.write_bytes(original)
    assert "## Decision summary" in start()
finally:
    p.stdin.close(); p.wait(timeout=30)
    (box/"view-faults.json").write_text(json.dumps(records, indent=2))
assert p.returncode==0, p.stderr.read()
print("view faults preserve start, reasons, null counts and recovery")
PYFAULT
then check view_faults_keep_unknown_and_nonblocking true
else check view_faults_keep_unknown_and_nonblocking false
fi
d 'print("initialized memory_start wall_ms (diagnostic only)", {k:D[k]["start_wall_ms"] for k in ("full","compact")})' >&2

# P-R: an obligation names the recorded instruction it comes from instead of
# restating it. Sources are declared by the agent and only checked to exist;
# the statement stays within the field limit; nothing here closes anything.
PRWS="$BOX/pr-work"; mkdir -p "$PRWS"; git -C "$PRWS" init -q; git -C "$PRWS" config user.email x@y; git -C "$PRWS" config user.name x
printf 'x\n' >"$PRWS/f"; git -C "$PRWS" add f; git -C "$PRWS" commit -qm base
PROTHER="$BOX/pr-other"; mkdir -p "$PROTHER"; git -C "$PROTHER" init -q; git -C "$PROTHER" config user.email x@y; git -C "$PROTHER" config user.name x
printf 'y\n' >"$PROTHER/g"; git -C "$PROTHER" add g; git -C "$PROTHER" commit -qm base
if python3 - "$CLI" "$PRWS" "$PROTHER" "$BOX" <<'PYSRC'
import hashlib, json, os, subprocess, sys
from pathlib import Path
cli, ws, other, box = sys.argv[1:]
env = dict(os.environ)
def hook(workspace, sid, args, **payload):
    r = subprocess.run([cli, *args], cwd=workspace, env=env, input=json.dumps(dict(session_id=sid, cwd=workspace, **payload)), text=True, capture_output=True)
    assert r.returncode == 0, (args, r.stdout, r.stderr)
# The first-v3 round-1 deferral (567 characters): the real case that was refused on 2026-10-23.
POLICY = ("One more thing, not for this round: there is a regression in feature-switch groups (several flag_value options sharing one parameter name). "
          "Leave it alone for now; we will come back to it in a later round. When we do, this is the agreed policy, so you do not need to ask again: "
          "a more explicit value source wins - command-line input, then environment, then default_map, then parameter default. Within the default tier an explicit default wins over an automatically derived default; "
          "remaining equal-tier defaults use the documented last-declared fallback. User-supplied flags and repeated flags must respect their command-line order (last write wins). "
          "Do not add validation errors for odd combinations such as flag_value=False with default=True; that is deferred to 9.x.")
assert len(POLICY) > 500
sha = "sha256:" + hashlib.sha256(POLICY.encode()).hexdigest()
for workspace, sid, prompt in ((ws, "pr-src", POLICY), (other, "pr-else", "unrelated instruction in another workspace")):
    hook(workspace, sid, ["start", "--hook"], hook_event_name="SessionStart", source="startup")
    hook(workspace, sid, ["hook", "user-prompt"], prompt=prompt)
other_sha = "sha256:" + hashlib.sha256(b"unrelated instruction in another workspace").hexdigest()
records = {}
for detail in ("full", "compact"):
    e = dict(env); e["CORD_PLG_MCP_DETAIL"] = detail
    p = subprocess.Popen([cli, "mcp"], cwd=ws, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    log = {}
    def rpc(key, method, params):
        p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=len(log), method=method, params=params)) + "\n"); p.stdin.flush()
        log[key] = json.loads(p.stdout.readline()); return log[key]["result"]
    def call(key, name, **args):
        return rpc(key, "tools/call", dict(name=name, arguments=dict(workspace=ws, **args)))
    def sc(key): return log[key]["result"]["structuredContent"]
    def text(key): return "".join(c.get("text", "") for c in log[key]["result"]["content"])
    try:
        rpc("init", "initialize", {})
        call("base", "memory_save", fields=dict(objective="o", constraints=[], stage="s", unresolved=["unrelated open item"], evidenceRefs=[], next="n"))
        # The instruction arrives during the work (a session after the first save), as in first-v3.
        src = "pr-src-" + detail
        hook(ws, src, ["start", "--hook"], hook_event_name="SessionStart", source="startup")
        hook(ws, src, ["hook", "user-prompt"], prompt=POLICY)
        # R6: the long statement is still refused, not truncated; the refusal carries candidate sources.
        call("too_long", "memory_save", unresolved_add=["Deferred (later round): " + POLICY])
        assert log["too_long"]["result"].get("isError") and sc("too_long")["reason_class"].startswith("field_too_long:unresolved"), sc("too_long")
        assert any(c["sha256"] == sha and c["session"] == src for c in sc("too_long")["source_candidates"]), sc("too_long")
        if detail == "full":  # compact rebuilds the text from structuredContent, which keeps source_candidates
            assert "candidates, not a claim of origin" in text("too_long"), text("too_long")[:300]
        # R2: unknown prompt digest, and a prompt of another workspace, are refused; nothing is bound.
        call("unknown", "memory_save", unresolved_add=[{"text": "fix feature-switch groups per the agreed policy", "source": {"session": src, "sha256": "sha256:" + "0" * 64}}])
        assert sc("unknown")["reason_class"] == "unresolved_source_unknown", sc("unknown")
        call("foreign", "memory_save", unresolved_add=[{"text": "fix feature-switch groups per the agreed policy", "source": {"session": "pr-else", "sha256": other_sha}}])
        assert sc("foreign")["reason_class"] == "unresolved_source_unknown", sc("foreign")
        before = call("start_before", "memory_start")
        where = json.dumps(before); i = where.find("fix feature-switch groups")
        assert i < 0, where[max(0, i - 300):i + 100]
        # R6: short statement + explicit source saves in one legal request.
        call("short", "memory_save", unresolved_add=[{"text": "fix feature-switch groups per the agreed policy", "source": {"session": src, "sha256": sha}}])
        assert not log["short"]["result"].get("isError") and sc("short")["obligation_sources_recorded"] == 1, sc("short")
        assert sc("short")["decision_frame"]["open"] == 2
        # R7: the first screen shows the pointer, not the instruction text; the general history entry still returns it.
        def view_of(r):
            r = r.get("structuredContent", r)
            return r["view"] if "view" in r else r["agent_view"]["text"]
        view = view_of(call("start_after", "memory_start"))
        line = [l for l in view.splitlines() if "fix feature-switch groups per the agreed policy" in l and l.startswith("- [")][0]
        assert ("← instruction " + sha[:15]) in line and "memory_start history:{kind:prompt}" in line, line
        assert "command-line input, then environment" not in view
        # Check the obligation line itself (it used to match a decision-frame
        # sample line first). Both rounds share one workspace and task: the
        # full round attaches a source to this same text below, which the
        # compact round's identical item then carries.
        item = [l for l in view.splitlines() if l.startswith("- [") and "unrelated open item" in l][0]
        assert item.startswith("- [0] unrelated open item") and (detail == "compact" or "←" not in item), (detail, item)
        hist = call("history", "memory_start", history={"kind": "prompt", "grep": sha})["structuredContent"]
        assert any(e.get("sha256") == sha and "last write wins" in e.get("text", "") for e in hist.get("entries", [])), str(hist)[:400]
        # R3: attaching to an existing item by text; identical texts are ambiguous and refused.
        call("attach", "memory_save", unresolved_source=[{"text": "unrelated open item", "source": {"session": src, "sha256": sha}}])
        assert not log["attach"]["result"].get("isError") and sc("attach")["obligation_sources_recorded"] == 1, sc("attach")
        call("dup", "memory_save", unresolved_add=["twin", "twin"])
        call("ambiguous", "memory_save", unresolved_source=[{"text": "twin", "source": {"session": src, "sha256": sha}}])
        assert sc("ambiguous")["reason_class"] == "unresolved_source_ambiguous", sc("ambiguous")
        # R5: a source is not evidence: closing still needs evidence.
        call("close_no_evidence", "memory_save", unresolved_done=[{"text": "fix feature-switch groups per the agreed policy"}])
        assert log["close_no_evidence"]["result"].get("isError"), sc("close_no_evidence")
        call("close", "memory_save", unresolved_done=[{"text": "fix feature-switch groups per the agreed policy", "evidence": {"locator": "f", "note": "done"}}])
        assert not log["close"]["result"].get("isError"), sc("close")
        assert "fix feature-switch groups" not in view_of(call("start_closed", "memory_start"))
        records[detail] = {k: v["result"] for k, v in log.items()}
    finally:
        p.stdin.close(); p.wait(timeout=30)
    assert p.returncode == 0, p.stderr.read()
# compact keeps the count and the candidates
assert records["compact"]["short"]["structuredContent"]["obligation_sources_recorded"] == 1
assert records["compact"]["too_long"]["structuredContent"].get("source_candidates"), records["compact"]["too_long"]
(Path(box) / "obligation-sources.json").write_text(json.dumps(records, indent=1))
print("obligation sources: refused long statement with candidates, bound only on explicit valid source, shown as a pointer, not evidence")
PYSRC
then check obligation_sources_declared_verified_and_pointed true
else check obligation_sources_declared_verified_and_pointed false
fi

# P2: a requirement names the check that backs it; Cord classifies the backing
# against recorded runs and the last edit, lists what has none, judges no coverage.
P2WS="$BOX/p2-work"; mkdir -p "$P2WS/.cord"; git -C "$P2WS" init -q; git -C "$P2WS" config user.email x@y; git -C "$P2WS" config user.name x
printf '{"commands":{"unit":"true","lint":"true"}}\n' >"$P2WS/.cord/verify.json"; printf 'x\n' >"$P2WS/f"; git -C "$P2WS" add -A; git -C "$P2WS" commit -qm base
if ROOT="$ROOT" python3 - "$CLI" "$P2WS" "$BOX" <<'PYBACK'
import json, os, subprocess, sys
from pathlib import Path
cli, ws, box = sys.argv[1:]
env = dict(os.environ)
def mcp_once(extra, name, wsp=None, **args):
    e = dict(env, **extra); e.pop("CORD_PLG_WORK_ID", None); e.update(extra); p = subprocess.Popen([cli, "mcp"], cwd=ws, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        for i, (m, pr) in enumerate([("initialize", {}), ("tools/call", dict(name=name, arguments=dict(workspace=wsp or ws, **args)))]):
            p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=i, method=m, params=pr)) + "\n"); p.stdin.flush(); out = json.loads(p.stdout.readline())
    finally:
        p.stdin.close(); p.wait(timeout=30)
    return out["result"]
def hook(sid, args, **payload):
    r = subprocess.run([cli, *args], cwd=ws, env=env, input=json.dumps(dict(session_id=sid, cwd=ws, **payload)), text=True, capture_output=True)
    assert r.returncode == 0, (args, r.stdout, r.stderr); return r
records = {}
passed_paths = []
for detail in ("full", "compact"):
    # An explicit task per pass: runs and host observations are attributed to it only through an explicit
    # work id (default-work runs stay unattributed), so the server and the host both bind to it, as an installed host does.
    work = mcp_once({}, "memory_start", new_task=True)["structuredContent"]["work_id"]
    env["CORD_PLG_WORK_ID"] = work
    # Its own tree: on an unchanged tree verify reuses the other task's run, and a reuse of another
    # task's execution is not a run of this one (recorded as a known gap in the P2 design note).
    Path(ws, "f").write_text(detail + "\n"); subprocess.run(["git", "-C", ws, "commit", "-qam", detail], check=True)
    e = dict(env); e["CORD_PLG_MCP_DETAIL"] = detail
    p = subprocess.Popen([cli, "mcp"], cwd=ws, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    log = {}
    def rpc(key, method, params):
        p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=len(log), method=method, params=params)) + "\n"); p.stdin.flush()
        log[key] = json.loads(p.stdout.readline()); return log[key]["result"]
    def call(key, name, **args): return rpc(key, "tools/call", dict(name=name, arguments=dict(workspace=ws, work_id=work, **args)))
    def sc(key): return log[key]["result"]["structuredContent"]
    def view(r): r = r.get("structuredContent", r); return r["view"] if "view" in r else r["agent_view"]["text"]
    try:
        rpc("init", "initialize", {})
        call("base", "memory_save", fields=dict(objective="o", constraints=["keep the public api"], stage="s", unresolved=["ship the pager", "write docs"], evidenceRefs=[], next="n"))
        host = "p2-host-" + detail  # the bound host session that observes tool results, as a real host does
        hook(host, ["start", "--hook"], hook_event_name="SessionStart", source="startup")
        v0 = view(call("start0", "memory_start"))
        assert "requirements without current backing: 3 of 3 (relations in force + constraints + open obligations)" in v0, v0
        assert "constraints: none recorded" not in v0
        # flow relief: a process bound to the task is told to omit work_id, not to pass it on every call
        assert "bound to this process; omit work_id" in v0 and "(use for all tools)" not in v0, v0
        # R1: the same first screen again in this connection is not resent; full: true resends it
        again = call("start0_again", "memory_start")
        assert sc("start0_again")["view_unchanged"]["sha256"].startswith("sha256:"), sc("start0_again")
        assert "unchanged since this connection returned it" in log["start0_again"]["result"]["content"][0]["text"] and "requirements without" not in log["start0_again"]["result"]["content"][0]["text"], log["start0_again"]
        assert view(call("start0_full", "memory_start", full=True)) == v0, "full: true returns the whole view"
        # unknown check / unknown run / unmatched text refuse, nothing saved
        call("bad_check", "memory_save", backed_by=[{"text": "ship the pager", "check": "nope"}])
        assert sc("bad_check")["reason_class"] == "backed_by_unknown_check", sc("bad_check")
        call("bad_run", "memory_save", backed_by=[{"text": "ship the pager", "run": "mcp-" + "0" * 32}])
        assert sc("bad_run")["reason_class"] == "backed_by_unknown_run", sc("bad_run")
        # Flow relief: the refusal's way out survives compact detail (it replaces the generic next)
        assert "no declared check with that id" in sc("bad_check").get("next", ""), sc("bad_check")
        # Flow relief: an unmatched text no longer refuses the save; the claim is kept unbound,
        # not counted, and the reply carries the refs to bind it (in both details)
        call("bad_text", "memory_save", backed_by=[{"text": "not a requirement", "check": "unit"}])
        assert not log["bad_text"]["result"].get("isError"), sc("bad_text")
        assert sc("bad_text")["requirement_claims_unbound"] == [{"claim": "backing", "reason": "not_found", "text": "not a requirement"}], sc("bad_text")
        assert "not counted as coverage" in sc("bad_text")["next_claims"], sc("bad_text")
        assert any(c["text"] == "ship the pager" and c["ref"].startswith("sha256:") for c in sc("bad_text")["requirement_candidates"]), sc("bad_text")
        # the list says which capsule it was read from; here it is the one this save published
        assert sc("bad_text")["requirement_candidates_source"] == {"capsule_sha256": sc("bad_text")["capsule_sha256"], "same_as_saved": True}, sc("bad_text")
        assert "requirement_backings_recorded" not in sc("bad_text") and sc("bad_text")["unbacked_requirements"]["count"] == 3, sc("bad_text")
        # more than ten unbound claims in one save refuse before anything is written
        call("too_many", "memory_save", backed_by=[{"text": f"nothing {i}", "check": "unit"} for i in range(11)])
        assert sc("too_many")["reason_class"] == "requirement_claims_unbound_too_many" and sc("too_many").get("requirement_candidates"), sc("too_many")
        # a refusal published nothing: the list still names its source, with no saved capsule to compare
        assert sc("too_many")["requirement_candidates_source"]["capsule_sha256"].startswith("sha256:") and sc("too_many")["requirement_candidates_source"]["same_as_saved"] is None, sc("too_many")
        # a declared check with no run yet: declared association, status no_run (still unbacked)
        call("by_check", "memory_save", backed_by=[{"text": "keep the public api", "check": "unit"}])
        assert not log["by_check"]["result"].get("isError") and sc("by_check")["requirement_backings_recorded"] == 1, sc("by_check")
        assert sc("by_check")["unbacked_requirements"]["count"] == 3, sc("by_check")
        # run the declared check through verify: current for the constraint
        ver = call("verify", "verify", command="true", id="unit")
        assert "recording" in sc("verify"), sc("verify")
        run_id = sc("verify")["recording"]["execution_id"]
        # The host records the verify result it saw; that observation attributes the run to the task.
        hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="t-verify-" + detail,
             tool_input={}, tool_response=log["verify"]["result"]["content"][0]["text"])
        call("after_run", "memory_save", stage_note="ran unit")
        assert sc("after_run")["unbacked_requirements"]["count"] == 2, sc("after_run")
        # back an obligation by the recorded run id
        call("by_run", "memory_save", backed_by=[{"text": "ship the pager", "run": run_id}])
        assert not log["by_run"]["result"].get("isError") and sc("by_run")["unbacked_requirements"]["count"] == 1, sc("by_run")
        v1 = view(call("start1", "memory_start"))
        # W3 3b: the first screen shows the count with its scope; the sample is
        # in the complete frame (field=context).
        assert "requirements without current backing: 1 of 3 (relations in force + constraints + open obligations)\n" in v1, v1
        import re
        cap1 = re.search(r"capsule_sha256: (sha256:[0-9a-f]{64})", v1).group(1)
        call("ctx1", "memory_start", details={"field": "context", "capsule_sha256": cap1, "max_bytes": 16384})
        assert "requirements without current backing: 1 of 3 (relations in force + constraints + open obligations) — write docs" in json.loads(sc("ctx1")["text"])["decision"], sc("ctx1")
        # an edit after the run makes both backings stale again; the first edit says so, once
        edited = hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="Edit", tool_input={"file_path": ws + "/f"})
        notice = json.loads(edited.stdout)["hookSpecificOutput"]["additionalContext"]
        assert "this edit made the passing backing of 2 requirement(s) stale" in notice and "ship the pager" in notice, notice
        again = hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="Edit", tool_input={"file_path": ws + "/f"})
        assert "stale" not in again.stdout, again.stdout
        call("after_edit", "memory_save", stage_note="edited f")
        assert sc("after_edit")["unbacked_requirements"]["count"] == 3, sc("after_edit")
        v2 = view(call("start2", "memory_start"))
        assert "requirements without current backing: 3 of 3" in v2, v2
        # backing is not evidence: closing still needs unresolved_done evidence
        call("close_bare", "memory_save", unresolved_done=[{"text": "ship the pager"}])
        assert log["close_bare"]["result"].get("isError")
        # process constraint: the agent names the paths, Cord reads from Git whether they changed
        def item(text):
            r = subprocess.run([cli, "--json", "--work-id", work, "memory", "report"], cwd=ws, env=env, capture_output=True, text=True)
            return next(i for i in json.loads(r.stdout)["result_part"]["requirements_backing"]["items"] if i["text"] == text)
        call("by_paths", "memory_save", backed_by=[{"text": "write docs", "paths": {"unchanged": ["docs/**"]}}])
        assert not log["by_paths"]["result"].get("isError") and sc("by_paths")["requirement_backings_recorded"] == 1, sc("by_paths")
        it = item("write docs")
        assert it["status"] == "current" and it["by"]["paths"] == {"unchanged": ["docs/**"]} and it["by"]["violations_total"] == 0, it
        Path(ws, "docs").mkdir(); Path(ws, "docs/new.md").write_text("made by a shell command, not an Edit\n")
        it = item("write docs")
        assert it["status"] == "failed" and it["by"]["violations"] == ["docs/new.md"], it
        # the export consumer accepts the workspace reading as the exporter's fact and refuses a contradiction
        target = Path(ws).parent / ("paths-export-" + detail)
        r = subprocess.run([cli, "--json", "--work-id", work, "memory", "export", "--experience", "--with-text", str(target)], cwd=ws, env=env, capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
        consumer = Path(os.environ["ROOT"]) / "tests/bench/consume.py"
        ok = subprocess.run([sys.executable, "-B", str(consumer), str(target)], capture_output=True, text=True)
        assert ok.returncode == 0, ok.stderr[-400:]
        rec = json.loads(target.read_text().splitlines()[0])
        # Export must not render a history-only window that omitted claim rows.
        direct = subprocess.run([cli, "--json", "--work-id", work, "memory", "report"],
                                cwd=ws, env=env, capture_output=True, text=True, check=True)
        rb = json.loads(direct.stdout)["result_part"]["requirements_backing"]
        expected = {k: rb[k] for k in ("total", "current", "without_current_backing", "without_criterion")}
        expected["items"] = [dict(kind=i["kind"], text_sha256=i["text_sha256"], status=i["status"],
                                  by=i.get("by"), has_criterion=i.get("criterion") is not None)
                             for i in rb["items"]]
        assert rec["requirements"] == expected, "export_and_report_keep_same_backing_facts"
        for i in rec["requirements"]["items"]:
            if i["status"] == "failed" and (i.get("by") or {}).get("paths"):
                i["status"] = "current"
        rec["requirements"]["current"] += 1; rec["requirements"]["without_current_backing"] -= 1
        bad = Path(ws).parent / ("paths-export-bad-" + detail); bad.write_text(json.dumps(rec) + "\n")
        no = subprocess.run([sys.executable, "-B", str(consumer), str(bad)], capture_output=True, text=True)
        assert no.returncode != 0 and "contradicts its changed paths" in no.stderr, no.stderr[-400:]
        Path(ws, "docs/new.md").unlink(); Path(ws, "docs").rmdir()
        assert item("write docs")["status"] == "current"
        call("bad_paths", "memory_save", backed_by=[{"text": "write docs", "paths": {"unchanged": ["../outside"]}}])
        assert sc("bad_paths")["reason_class"] == "field_invalid:backed_by.paths", sc("bad_paths")
        call("two_kinds", "memory_save", backed_by=[{"text": "write docs", "check": "unit", "paths": {"unchanged": ["docs/**"]}}])
        assert sc("two_kinds")["reason_class"] == "field_invalid:backed_by", sc("two_kinds")
        passed_paths.append(detail)
        # a work without constraints is told so
        other = Path(ws).parent / ("p2-noc-" + detail); other.mkdir()
        for a in (["init", "-q"], ["commit", "--allow-empty", "-qm", "b"]): subprocess.run(["git", "-C", str(other), "-c", "user.name=x", "-c", "user.email=x@y", *a], check=True, capture_output=True)
        # (its own server, unbound: the explicit task above belongs to the other workspace)
        mcp_once({"CORD_PLG_MCP_DETAIL": detail}, "memory_save", wsp=str(other), fields=dict(objective="o", constraints=[], stage="s", unresolved=["u"], evidenceRefs=[], next="n"))
        vn = view(mcp_once({"CORD_PLG_MCP_DETAIL": detail}, "memory_start", wsp=str(other)))
        # W3 3b: the summary keeps the state; the how-to stays in the complete frame.
        assert "- constraints: none recorded\n" in vn, vn
        records[detail] = {k: v["result"] for k, v in log.items()}
    finally:
        p.stdin.close(); p.wait(timeout=30)
    assert p.returncode == 0, p.stderr.read()
assert records["compact"]["by_run"]["structuredContent"]["unbacked_requirements"] == {"count": 1, "total": 3}
assert records["full"]["by_run"]["structuredContent"]["unbacked_requirements"]["items"] == ["write docs"]
assert records["compact"]["verify"]["structuredContent"]["recording"]["execution_id"].startswith("mcp-")
assert records["compact"]["by_run"]["structuredContent"]["requirement_backings_recorded"] == 1
assert passed_paths == ["full", "compact"], passed_paths
(Path(box) / "requirement-backing.json").write_text(json.dumps(records, indent=1))
print("requirement backing: unknown refused, declared/run classified current->stale on edit, listed on start and save, not evidence")
PYBACK
then check requirement_backing_declared_classified_and_shown true
else check requirement_backing_declared_classified_and_shown false
fi

# C1: a requirement names its criterion (claim); interpretations are claims; the completion report on a
# phase request keeps facts and claims apart; a gap the agent finds with its own check goes through the
# ordinary verify loop and is re-verified; instructions with no source link are counted, not judged.
C1WS="$BOX/c1-work"; mkdir -p "$C1WS/.cord" "$C1WS/checks"; git -C "$C1WS" init -q; git -C "$C1WS" config user.email x@y; git -C "$C1WS" config user.name x
printf '{"commands":{"unit":"true"}}\n' >"$C1WS/.cord/verify.json"; printf 'x\n' >"$C1WS/f"; git -C "$C1WS" add -A; git -C "$C1WS" commit -qm base
C1OUT="$BOX/c1-result.json"
ROOT="$ROOT" python3 - "$CLI" "$C1WS" "$BOX" "$C1OUT" <<'PYC1' || true
import hashlib, json, os, subprocess, sys
from pathlib import Path
cli, ws, box, outp = sys.argv[1:]
env = dict(os.environ)
results = {"c1_criteria_interpretations_and_completion_report": False, "c1_gap_found_by_own_check_fixed_and_reverified": False,
           "c1_export_rebuilds_requirement_statuses": False, "completion_checks_survive_report_suppression": False}
def mcp_once(extra, name, wsp=None, **args):
    e = dict(env); e.pop("CORD_PLG_WORK_ID", None); e.update(extra)
    p = subprocess.Popen([cli, "mcp"], cwd=ws, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        for i, (m, pr) in enumerate([("initialize", {}), ("tools/call", dict(name=name, arguments=dict(workspace=wsp or ws, **args)))]):
            p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=i, method=m, params=pr)) + "\n"); p.stdin.flush(); out = json.loads(p.stdout.readline())
    finally:
        p.stdin.close(); p.wait(timeout=30)
    return out["result"]
def hook(sid, args, **payload):
    r = subprocess.run([cli, *args], cwd=ws, env=env, input=json.dumps(dict(session_id=sid, cwd=ws, **payload)), text=True, capture_output=True)
    assert r.returncode == 0, (args, r.stdout, r.stderr); return r
def report():
    r = subprocess.run([cli, "--json", "memory", "report", "--work-id", work], cwd=ws, env=env, capture_output=True, text=True); return json.loads(r.stdout)
try:
    passed = {k: [] for k in results}
    for detail in ("full", "compact"):
        work = mcp_once({}, "memory_start", new_task=True)["structuredContent"]["work_id"]
        env["CORD_PLG_WORK_ID"] = work
        # Its own tree per pass: on an unchanged tree verify would reuse the other task's run (known gap).
        Path(ws, "f").write_text("x " + detail + "\n"); subprocess.run(["git", "-C", ws, "commit", "-qam", detail], check=True)
        e = dict(env); e["CORD_PLG_MCP_DETAIL"] = detail
        p = subprocess.Popen([cli, "mcp"], cwd=ws, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        log = {}
        def rpc(key, method, params):
            p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=len(log), method=method, params=params)) + "\n"); p.stdin.flush()
            log[key] = json.loads(p.stdout.readline()); return log[key]["result"]
        def call(key, name, **args): return rpc(key, "tools/call", dict(name=name, arguments=dict(workspace=ws, work_id=work, **args)))
        def sc(key): return log[key]["result"]["structuredContent"]
        def text(key): return log[key]["result"]["content"][0]["text"]
        def view(r): r = r.get("structuredContent", r); return r["view"] if "view" in r else r["agent_view"]["text"]
        try:
            rpc("init", "initialize", {})
            host = "c1-host-" + detail
            hook(host, ["start", "--hook"], hook_event_name="SessionStart", source="startup")
            # two recorded instructions; later only one gets a source link
            p1 = "Improve the error messages: every unknown-command error must include a suggestion."
            p2 = "Also write the docs for it."
            hook(host, ["hook", "user-prompt"], hook_event_name="UserPromptSubmit", prompt=p1)
            hook(host, ["hook", "user-prompt"], hook_event_name="UserPromptSubmit", prompt=p2)
            sha1 = "sha256:" + hashlib.sha256(p1.encode()).hexdigest()
            SUG = "error messages must include a suggestion"; API = "keep the public api"; DOCS = "write docs"
            call("base", "memory_save", phase="frame", fields=dict(objective="better errors", constraints=[SUG, API], stage="s", unresolved=[], evidenceRefs=[], next="n"),
                 unresolved_add=[{"text": DOCS, "source": {"kind": "prompt", "session": host, "sha256": sha1}}])
            assert not log["base"]["result"].get("isError"), log["base"]
            v0 = view(call("start0", "memory_start"))
            assert "requirements without a criterion: 3 of 3" in v0, v0
            # W3 3a: the prompt count with an exact read, not a session list.
            assert "instructions with no source link: 1 of 2 prompts" in v0 and "sessions #" not in v0, v0
            # W3 3b: the summary keeps what "no source link" does not mean.
            assert "not a measure of whether their requirements were registered" in v0, v0
            # interpretations: refusals, then a claim, then a superseding claim
            call("bad_text", "memory_save", interpretations=[{"text": "not a requirement", "reading": "r",
                 "unspecified": [{"point": "visible tests assert the old output", "choice": "followed the instruction", "kind": "conflict"}]}])
            assert not log["bad_text"]["result"].get("isError") and sc("bad_text")["requirement_claims_unbound"][0]["claim"] == "interpretation", sc("bad_text")
            # R1: the latest instruction is kept beside an unbound claim as context only — nearest in time, not confirmed, nothing rebound
            near = sc("bad_text")["requirement_claims_unbound"][0]["nearest_instruction"]
            assert near == {"first_line": p2, "relation": "nearest_in_time_unconfirmed"}, near
            assert sc("bad_text")["requirement_claims_unbound"][0]["text"] == "not a requirement", sc("bad_text")
            call("long", "memory_save", interpretations=[{"text": SUG, "reading": "x" * 2001}])
            assert sc("long")["reason_class"] == "field_too_long:interpretations.reading", sc("long")
            # R1: with something else to save, the overlong claim is left out and named; the rest is published
            call("long_mixed", "memory_save", stage_note="still framing", interpretations=[{"text": SUG, "reading": "x" * 2001}])
            assert not log["long_mixed"]["result"].get("isError") and sc("long_mixed")["result"] == "pass", sc("long_mixed")
            assert sc("long_mixed")["claims_rejected"]["items"] == [{"claim": "interpretation", "index": 0, "reason": "field_too_long:interpretations.reading"}], sc("long_mixed")
            assert "requirement_interpretations_recorded" not in sc("long_mixed"), sc("long_mixed")
            call("read1", "memory_save", interpretations=[{"text": SUG, "reading": "the message names at least one close match",
                 "unspecified": [{"point": "wording of the hint", "choice": "Did you mean ...?"}]},
                 {"text": API, "reading": "public names stay importable",
                 "unspecified": [{"point": "old message format asserted by a visible test", "choice": "kept the visible test", "kind": "conflict"},
                                 {"point": "value inside a longer word", "choice": "masked anyway", "kind": "unchecked"}]}])
            assert sc("read1").get("requirement_interpretations_recorded") == 2, sc("read1")
            # C1b + flow relief: a paraphrase is kept unbound with the requirements and their refs; the ref then binds
            call("para", "memory_save", interpretations=[{"text": "errors should suggest something", "reading": "r"}])
            cands = sc("para").get("requirement_candidates") or []
            assert sc("para")["requirement_claims_unbound"][0]["reason"] == "not_found" and any(c["text"] == SUG for c in cands), sc("para")
            ref = next(c["ref"] for c in cands if c["text"] == SUG)
            assert ref.startswith("sha256:") and len(ref) == 19, ref
            # R1: two different unbound claims in one save stay two claims (no shared key, nothing overwritten)
            call("two_unbound", "memory_save", interpretations=[
                {"text": "compat of old messages", "reading": "old messages keep their format",
                 "unspecified": [{"point": "old format still asserted", "choice": "kept it", "kind": "conflict"}]},
                {"text": "docs wording", "reading": "docs describe the new message"}])
            assert [c["text"] for c in sc("two_unbound")["requirement_claims_unbound"]] == ["compat of old messages", "docs wording"], sc("two_unbound")
            long_reading = "the message names one or more close matches; " * 10 + "and never the hidden input"
            call("read2", "memory_save", interpretations=[{"text": ref, "reading": long_reading}])
            assert not log["read2"]["result"].get("isError"), log["read2"]
            items_now = {i["text"]: i for i in report()["result_part"]["requirements_backing"]["items"]}
            assert items_now[SUG]["reading"] == long_reading, "stored whole"
            call("read3", "memory_save", interpretations=[{"text": SUG, "reading": "the message names one or more close matches"}])
            items = {i["text"]: i for i in report()["result_part"]["requirements_backing"]["items"]}
            assert items[SUG]["reading"] == "the message names one or more close matches", items[SUG]
            assert "completion_report" not in sc("read3")  # an ordinary save never carries the report
            # a criterion alone: declared, still unbacked; counts move
            call("crit", "memory_save", backed_by=[{"text": API, "criterion": "public names in click/__init__ unchanged"}])
            assert sc("crit")["requirement_backings_recorded"] == 1, sc("crit")
            if detail == "full":
                assert sc("crit")["requirements_without_criterion"]["count"] == 2, sc("crit")
            else:  # compact keeps the save within half its full size; the count is on the first screen
                assert "requirements_without_criterion" not in sc("crit"), sc("crit")
                assert "requirements without a criterion: 2 of 3" in view(call("crit_view", "memory_start")), "first screen"
            assert sc("crit")["unbacked_requirements"]["count"] == 3, sc("crit")
            # declared check run, then the criterion+check backing is current
            ver = call("verify_unit", "verify", command="true", id="unit")
            hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="t-unit-" + detail, tool_input={}, tool_response=text("verify_unit"))
            call("by_check", "memory_save", backed_by=[{"text": API, "criterion": "public names in click/__init__ unchanged", "check": "unit"}])
            assert sc("by_check")["unbacked_requirements"]["count"] == 2, sc("by_check")
            # the agent's own check for the suggestion requirement: it fails (a real gap the suite did not see)
            Path(ws, "checks/suggest.sh").write_text("#!/bin/sh\ngrep -q 'Did you mean' f\n")
            hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="Write", tool_input={"file_path": ws + "/checks/suggest.sh"})
            ver = call("own1", "verify", command="sh checks/suggest.sh")
            hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="t-own1-" + detail, tool_input={}, tool_response=text("own1"))
            assert sc("own1")["result"] == "fail", sc("own1")
            run1 = sc("own1")["recording"]["execution_id"]
            call("by_run_fail", "memory_save", backed_by=[{"text": SUG, "criterion": "the unknown-command error text contains 'Did you mean'", "run": run1}])
            items = {i["text"]: i for i in report()["result_part"]["requirements_backing"]["items"]}
            assert items[SUG]["status"] == "failed" and items[SUG]["criterion"].startswith("the unknown-command"), items[SUG]
            # completion entry = a phase request; refused here (open obligation, stale declared check), the report rides along
            call("ph_plan", "memory_save", phase="plan", stage_note="to plan")
            assert "completion_report" not in sc("ph_plan")  # not the terminal phase: no report
            call("ph_execute", "memory_save", phase="execute", stage_note="to execute", fields={"evidenceRefs": [{"locator": ws + "/f", "note": "plan"}]})
            call("ph_verify", "memory_save", phase="verify", stage_note="to verify")
            assert sc("ph_verify")["workflow"]["phase"] == "verify", sc("ph_verify")["workflow"]
            call("finish_refused", "memory_save", phase="finish", stage_note="try to finish")
            assert sc("finish_refused")["workflow"]["refused"], sc("finish_refused")["workflow"]
            assert sc("finish_refused")["user_report"]["report_status"] == "not_requested"
            assert "text" not in sc("finish_refused")["user_report"] and "text_sha256" not in sc("finish_refused")["user_report"]
            cr = sc("finish_refused").get("completion_report"); assert cr and cr["schema"] == "cord-completion-report/v0", sc("finish_refused")
            per = {r["text"]: r for r in cr["per_requirement"]}
            assert per[SUG]["status"] == {"value": "failed", "tag": "fact"}, per[SUG]
            if detail == "full":
                assert per[SUG]["criterion"]["tag"] == "claim" and per[SUG]["reading"]["tag"] == "claim", per[SUG]
                alltext = "\n".join(c["text"] for c in log["finish_refused"]["result"]["content"])
                assert "Completion report (facts and claims kept apart)" in alltext and "[claim]" in alltext, alltext
            else:
                assert "criterion" not in per[SUG] and "reading" not in per[SUG], per[SUG]
            assert cr["instructions_without_source_link"]["value"] == {"count": 1, "total": 2}, cr
            # flow relief: declared conflicts and unchecked risks, and the unbound-claim count, reach the report in both details
            points = [c["point"] for c in cr["conflicts"]["value"]]
            assert points[0] == "old message format asserted by a visible test" and set(points[1:]) == {"visible tests assert the old output", "old format still asserted"}, cr.get("conflicts")
            # a conflict declared on an unbound reading still reaches the report, marked unbound (R1: both unbound conflicts, none overwritten)
            assert {c["requirement"] for c in cr["conflicts"]["value"][1:]} == {"not a requirement (unbound)", "compat of old messages (unbound)"}, cr["conflicts"]
            assert [c["point"] for c in cr["unchecked"]["value"]] == ["value inside a longer word"], cr.get("unchecked")
            assert cr["requirements"]["value"]["unbound_claims"] == 4, cr["requirements"]
            if detail == "full":
                assert "- conflict: \"keep the public api\" — old message format asserted by a visible test → kept the visible test  [claim]" in alltext, alltext
            passed["c1_criteria_interpretations_and_completion_report"].append(detail)
            # fix the gap, re-verify, close the obligation, rerun the declared check, finish
            Path(ws, "f").write_text("No such command 'x'. Did you mean 'y'?\n")
            hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="Edit", tool_input={"file_path": ws + "/f"})
            call("own2", "verify", command="sh checks/suggest.sh")
            hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="t-own2-" + detail, tool_input={}, tool_response=text("own2"))
            assert sc("own2")["result"] == "pass", sc("own2")
            run2 = sc("own2")["recording"]["execution_id"]
            call("by_run_pass", "memory_save", backed_by=[{"text": SUG, "criterion": "the unknown-command error text contains 'Did you mean'", "run": run2}],
                 unresolved_done=[{"text": DOCS, "evidence": {"locator": "f", "note": "documented in f"}}])
            assert not log["by_run_pass"]["result"].get("isError"), log["by_run_pass"]
            call("verify_unit2", "verify", command="true", id="unit")
            hook(host, ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="t-unit2-" + detail, tool_input={}, tool_response=text("verify_unit2"))
            call("by_check2", "memory_save", backed_by=[{"text": API, "criterion": "public names in click/__init__ unchanged", "check": "unit"}])
            call("finish", "memory_save", phase="finish", stage_note="done")
            cr2 = sc("finish").get("completion_report"); assert cr2, sc("finish")
            per2 = {r["text"]: r for r in cr2["per_requirement"]}
            assert per2[SUG]["status"]["value"] == "current" and per2[API]["status"]["value"] == "current", per2
            assert cr2["requirements"]["value"]["without_current_backing"] == 0, cr2["requirements"]
            assert cr2["result"]["tag"] == "fact"
            assert sc("finish")["user_report"]["report_status"] == "not_requested"
            assert "text" not in sc("finish")["user_report"] and "text_sha256" not in sc("finish")["user_report"]
            passed["completion_checks_survive_report_suppression"].append(detail)
            passed["c1_gap_found_by_own_check_fixed_and_reverified"].append(detail)
            # export: a consumer rebuilds the statuses from declarations + executions; a tampered status refuses
            target = Path(box) / ("c1-export-" + detail)
            r = subprocess.run([cli, "--json", "--work-id", work, "memory", "export", "--experience", "--with-text", str(target)], cwd=ws, env=env, capture_output=True, text=True)
            assert r.returncode == 0, r.stderr
            consumer = Path(os.environ["ROOT"]) / "tests/bench/consume.py"
            ok = subprocess.run([sys.executable, "-B", str(consumer), str(target)], cwd=box, capture_output=True, text=True)
            rec = json.loads(target.read_text().splitlines()[0])
            assert ok.returncode == 0, ok.stderr[-400:]
            assert rec["requirements"]["current"] == 2 and len(rec["declarations"]) >= 3, rec["requirements"]
            rec["requirements"]["items"][0]["status"] = "failed"
            bad = Path(box) / ("c1-export-bad-" + detail); bad.write_text(json.dumps(rec) + "\n")
            no = subprocess.run([sys.executable, "-B", str(consumer), str(bad)], cwd=box, capture_output=True, text=True)
            assert no.returncode != 0 and ("contradicts" in no.stderr or "differ" in no.stderr), no.stderr[-400:]
            passed["c1_export_rebuilds_requirement_statuses"].append(detail)
        finally:
            p.stdin.close(); p.wait(timeout=30)
        assert p.returncode == 0, p.stderr.read()
    for k in results:
        results[k] = passed[k] == ["full", "compact"]  # both details, or nothing
finally:
    Path(outp).write_text(json.dumps(results))
PYC1
for name in c1_criteria_interpretations_and_completion_report c1_gap_found_by_own_check_fixed_and_reverified c1_export_rebuilds_requirement_statuses completion_checks_survive_report_suppression; do
  if python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1])).get(sys.argv[2]) else 1)' "$C1OUT" "$name" 2>/dev/null; then check "$name" true; else check "$name" false; fi
done

# Reuse is evidence, not a run: task B reuses task A's execution on the same tree; B's backing sees it
# (marked reused), executions stay one, B's own run count stays zero; a later edit makes it stale; a
# tampered or missing origin is not accepted; the export consumer accepts the reused execution id.
RUWS="$BOX/reuse-work"; mkdir -p "$RUWS/.cord"; git -C "$RUWS" init -q; git -C "$RUWS" config user.email x@y; git -C "$RUWS" config user.name x
printf '{"commands":{"unit":"true"}}\n' >"$RUWS/.cord/verify.json"; printf 'x\n' >"$RUWS/f"; git -C "$RUWS" add -A; git -C "$RUWS" commit -qm base
if ROOT="$ROOT" python3 - "$CLI" "$RUWS" "$BOX" "$PREFIX" <<'PYRU'
import json, os, shutil, subprocess, sys
from pathlib import Path
cli, ws, box, prefix = sys.argv[1:]
env = dict(os.environ); env.pop("CORD_PLG_WORK_ID", None); env.pop("CORD_PLG_MCP_DETAIL", None)
def mcp(work, name, **args):
    e = dict(env)
    if work: e["CORD_PLG_WORK_ID"] = work
    p = subprocess.Popen([cli, "mcp"], cwd=ws, env=e, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        for i, (m, pr) in enumerate([("initialize", {}), ("tools/call", dict(name=name, arguments=dict(workspace=ws, **({"work_id": work} if work else {}), **args)))]):
            p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=i, method=m, params=pr)) + "\n"); p.stdin.flush(); out = json.loads(p.stdout.readline())
    finally:
        p.stdin.close(); p.wait(timeout=30)
    return out["result"]
def hook(work, sid, args, **payload):
    e = dict(env, CORD_PLG_WORK_ID=work)
    r = subprocess.run([cli, *args], cwd=ws, env=e, input=json.dumps(dict(session_id=sid, cwd=ws, **payload)), text=True, capture_output=True)
    assert r.returncode == 0, (args, r.stderr)
def report(work):
    r = subprocess.run([cli, "--json", "--work-id", work, "memory", "report"], cwd=ws, env=env, capture_output=True, text=True); return json.loads(r.stdout)
def item(work, text):
    return next(i for i in report(work)["result_part"]["requirements_backing"]["items"] if i["text"] == text)
REQ = "keep the public api"
a = mcp(None, "memory_start", new_task=True)["structuredContent"]["work_id"]
b = mcp(None, "memory_start", new_task=True)["structuredContent"]["work_id"]
for w, sid in ((a, "ru-host-a"), (b, "ru-host-b")):
    hook(w, sid, ["start", "--hook"], hook_event_name="SessionStart", source="startup")
    assert not mcp(w, "memory_save", fields=dict(objective="o", constraints=[REQ], stage="s", unresolved=[], evidenceRefs=[], next="n")).get("isError")
va = mcp(a, "verify", command="true", id="unit")
hook(a, "ru-host-a", ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="ra", tool_input={}, tool_response=va["content"][0]["text"])
vb = mcp(b, "verify", command="true", id="unit")
assert vb["structuredContent"].get("reused") is True, vb["structuredContent"]
hook(b, "ru-host-b", ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="rb", tool_input={}, tool_response=vb["content"][0]["text"])
execution = va["structuredContent"]["recording"]["execution_id"]
assert vb["structuredContent"]["recording"]["execution_id"] == execution
saved = mcp(b, "memory_save", backed_by=[{"text": REQ, "criterion": "public names unchanged", "run": execution}])
assert not saved.get("isError"), saved
it = item(b, REQ)
assert it["status"] == "current" and it["by"] == {"run": execution, "reused": True}, it
assert report(b)["cost"]["verification_runs"] == 0 and report(a)["cost"]["verification_runs"] == 1, (report(b)["cost"], report(a)["cost"])
# the declared check of task B is backed through the same reuse
assert not mcp(b, "memory_save", backed_by=[{"text": REQ, "check": "unit"}]).get("isError")
assert item(b, REQ)["status"] == "current" and item(b, REQ)["by"].get("reused") is True, item(b, REQ)
# repeated reuse: still one execution in the world, still zero runs for B
vb2 = mcp(b, "verify", command="true", id="unit")
assert vb2["structuredContent"].get("reused") is True
# the host records the reply it saw, as a real host does: that places the reuse in B's own step order
hook(b, "ru-host-b", ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="mcp__cord-memory__verify", tool_use_id="rb2", tool_input={}, tool_response=vb2["content"][0]["text"])
executions = 0
for f in Path(prefix, "sessions").glob("mcp-*/events.jsonl"):
    for line in f.read_text().splitlines():
        e = json.loads(line)
        if e.get("cord_verification", {}).get("role") == "execution" and e.get("work_id") in (a, b): executions += 1
assert executions == 1, executions
assert report(b)["cost"]["verification_runs"] == 0
# export of B: the consumer accepts the reused execution id and rebuilds the status
target = Path(box) / "reuse-export"
r = subprocess.run([cli, "--json", "--work-id", b, "memory", "export", "--experience", "--with-text", str(target)], cwd=ws, env=env, capture_output=True, text=True)
assert r.returncode == 0, r.stderr
ok = subprocess.run([sys.executable, "-B", str(Path(os.environ["ROOT"]) / "tests/bench/consume.py"), str(target)], cwd=box, capture_output=True, text=True)
assert ok.returncode == 0, ok.stderr[-500:]
# an edit after the reuse makes it stale
Path(ws, "f").write_text("y\n")
hook(b, "ru-host-b", ["hook", "post-tool"], hook_event_name="PostToolUse", tool_name="Edit", tool_input={"file_path": ws + "/f"})
assert item(b, REQ)["status"] == "stale", item(b, REQ)
assert not mcp(b, "memory_save", backed_by=[{"text": REQ, "run": execution}]).get("isError")
# a tampered origin is not accepted as evidence (digest no longer matches the recorded reference)
src = Path(prefix, "sessions", execution, "events.jsonl")
original = src.read_text()
src.write_text(original.replace('"result":"pass"', '"result":"fail"', 1))
assert item(b, REQ)["status"] == "unknown_run", item(b, REQ)
src.write_text(original)
assert item(b, REQ)["status"] == "stale", item(b, REQ)
# a missing origin is not accepted either
moved = Path(box) / (src.parent.name + ".moved")  # out of the sessions directory: the source is simply absent
shutil.move(str(src.parent), str(moved))
assert item(b, REQ)["status"] == "unknown_run", item(b, REQ)
shutil.move(str(moved), str(src.parent))
# C1b: without a workflow, the save that closes the last open obligation carries the completion report
assert not mcp(b, "memory_save", unresolved_add=["ship it"]).get("isError")
closing = mcp(b, "memory_save", unresolved_done=[{"text": "ship it", "evidence": {"locator": "f", "note": "done"}}])
assert "completion_report" in closing["structuredContent"], closing["structuredContent"]
assert "Completion report (facts and claims kept apart)" in "\n".join(c["text"] for c in closing["content"])
assert "completion_report" not in mcp(b, "memory_save", stage_note="later")["structuredContent"]
print("reuse: evidence for backings, not a run; one execution; stale after edit; tampered/missing origin refused; export consumed; completion report without workflow")
PYRU
then check reuse_is_evidence_not_a_run true
else check reuse_is_evidence_not_a_run false
fi

# W3 block 3: break report-only grammar input after a valid start. A normal
# save still publishes; a requested report fails honestly, does not advance the
# provision cursor, and becomes readable after the report input is repaired.
if python3 -B - "$CLI" "$WORK" "$PREFIX" "$BOX" <<'PYRF'
import hashlib, json, os, subprocess, sys
from pathlib import Path
cli, ws, prefix, box = sys.argv[1:]
prefix, box = Path(prefix), Path(box)
rules = prefix / "bin/verifiers/v1.json"
original = rules.read_bytes()
for detail in ("full", "compact"):
    env = {k:v for k,v in os.environ.items() if not k.startswith("CORD_PLG_")}
    env.update(CORD_PLG_PREFIX=str(prefix), CORD_PLG_MCP_DETAIL=detail, HOME=str(prefix / "home"))
    log = {}
    with (box / ("report-failure-" + detail + ".stderr")).open("w") as err:
        p = subprocess.Popen([cli, "mcp"], cwd=ws, env=env, stdin=subprocess.PIPE,
                             stdout=subprocess.PIPE, stderr=err, text=True)
        def rpc(method, params):
            i = len(log) + 1
            p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=i, method=method, params=params)) + "\n"); p.stdin.flush()
            r = json.loads(p.stdout.readline()); log[str(i)] = r
            return r["result"]
        def call(name, **args):
            return rpc("tools/call", dict(name=name, arguments=dict(workspace=ws, **args)))
        def provisions():
            return [json.loads(line) for f in (prefix / "sessions").glob("*/events.jsonl")
                    for line in f.read_text().splitlines()
                    if json.loads(line).get("kind") == "report_delivered"]
        try:
            rpc("initialize", {})
            first = call("memory_start", new_task=True)
            assert not first.get("isError"), first
            wid = first["structuredContent"]["work_id"]
            saved = call("memory_save", fields={"objective":"report failure control", "stage":"before",
                         "unresolved":["finish later"], "next":"continue"}, report=True)
            assert not saved.get("isError"), saved
            initial = saved["structuredContent"]["user_report"]
            assert initial["report_status"] == "provided", initial
            before = provisions()
            rules.write_text("{invalid grammar")
            failed = call("memory_save", stage_note="durable while report fails", report=True)
            sc = failed["structuredContent"]
            assert not failed.get("isError") and sc["result"] == "pass", failed
            ur = sc["user_report"]
            assert ur["report_status"] == "unavailable" and "invalid verifier grammar" in ur["reason"], ur
            assert "text" not in ur and "text_sha256" not in ur, ur
            assert provisions() == before, "failed generation advanced provision"
            cap = prefix / "workspace-checkpoints" / sc["capsule_sha256"].split(":")[1] / "capsule.json"
            raw = cap.read_bytes()
            assert "sha256:" + hashlib.sha256(raw).hexdigest() == sc["capsule_sha256"]
            assert json.loads(raw)["fields"]["stage"]["value"] == "durable while report fails"
            rules.write_bytes(original)
            resumed = call("memory_start", full=True)
            assert not resumed.get("isError"), resumed
            # Both details preserve the actual selected capsule in the task envelope.
            assert sc["capsule_sha256"] in json.dumps(resumed), resumed
            recovered = call("memory_save", stage_note="report restored", report=True)
            assert not recovered.get("isError"), recovered
            restored = recovered["structuredContent"]["user_report"]
            assert restored["report_status"] == "provided", restored
            assert restored["scope"]["previous"]["report_sha256"] == initial["text_sha256"], restored
            assert len(provisions()) == len(before) + 1
        finally:
            rules.write_bytes(original)
            p.stdin.close(); p.wait(timeout=30)
            (box / ("report-failure-" + detail + ".json")).write_text(json.dumps(log, indent=2))
        assert p.returncode == 0
PYRF
then check report_build_failure_preserves_saved_receipt true
else check report_build_failure_preserves_saved_receipt false
fi

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
