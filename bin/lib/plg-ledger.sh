#!/bin/sh
# Projection ledger (E14): the product's own record of what it gave and what
# followed. Append-only JSONL under <prefix>/ledger/. It stores pointers and
# tags, never field text: capsule digests, which sections were given or
# omitted, validity per field, budget use, and — on each checkpoint — the
# delta against the parent capsule (stage moved? obligations fewer?). That is
# the implicit outcome signal no one has to type.
#
# Rules: a ledger write never changes a command's result or exit code; if the
# directory is unwritable (a host sandbox, a read-only prefix) the append is
# skipped silently. Nothing here is authority.
# shellcheck disable=SC2148

PLG_LEDGER_REL=ledger/projections.jsonl

# prefix json-line
plg_ledger_append() {
  python3 -S - "$1" "$2" <<'PY' 2>/dev/null || true
import json,os,stat,sys,time
prefix,line=sys.argv[1:]
try:
    rec=json.loads(line)
    rec["ts"]=time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime())
    d=os.path.join(prefix,"ledger")
    if not os.path.isdir(d): os.mkdir(d,0o700)
    p=os.path.join(d,"projections.jsonl")
    fd=os.open(p,os.O_WRONLY|os.O_APPEND|os.O_CREAT,0o600)
    try: os.write(fd,(json.dumps(rec,separators=(",",":"),ensure_ascii=False)+"\n").encode("utf-8"))
    finally: os.close(fd)
except Exception:
    pass
PY
}

# prefix  -> json object {workspace: last_read_ts}
plg_ledger_last_reads() {
  python3 -S - "$1" <<'PY' 2>/dev/null || printf '{}'
import json,os,sys
p=os.path.join(sys.argv[1],"ledger","projections.jsonl"); out={}
try:
    for line in open(p,encoding="utf-8"):
        try: r=json.loads(line)
        except Exception: continue
        if r.get("kind")=="projection" and r.get("workspace"): out[r["workspace"]]=r.get("ts")
except FileNotFoundError: pass
print(json.dumps(out))
PY
}

# prefix out-path  -> anonymised, single-file export a user can hand to the developers.
# Workspace paths become sha256 prefixes (stable per path, not reversible); everything
# else in the ledger is already pointers and tags. Adds memory ls rows in the same form.
plg_ledger_export() {
  python3 -B -S - "$1" "$2" <<'PY'
import hashlib,importlib.util,json,os,platform,sys,time
prefix,out=sys.argv[1:]
spec=importlib.util.spec_from_file_location("plg_store_query",os.path.join(prefix,"bin","lib","plg-store-query.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
def anon(path): return "ws:"+hashlib.sha256(path.encode("utf-8")).hexdigest()[:16] if isinstance(path,str) and path else path
records=[]
try:
    for line in open(os.path.join(prefix,"ledger","projections.jsonl"),encoding="utf-8"):
        try: r=json.loads(line)
        except Exception: continue
        # Replay inputs (paths, observations) stay local: the export is for sharing.
        r.pop("inputs",None); r["workspace"]=anon(r.get("workspace")); records.append(r)
except FileNotFoundError: pass
rows=[]
for entry in store.require(prefix,"selections","ledger_export")["entries"]:
    c=entry["capsule"]
    ident=c.get("workspace_identity") or {}
    f=c.get("fields") if isinstance(c.get("fields"),dict) else None
    rows.append({"workspace":anon(ident.get("workspace")),"kind":c.get("kind"),"schema":c.get("schema_version"),
                 "capsule_sha256":entry["digest"],"lineage":(c.get("lineage") or {}).get("kind"),
                 "known_fields":(sum(1 for k in f if f[k].get("state")=="known") if f else None)})
doc={"kind":"cord-plg-ledger-export","exported":time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime()),
     "platform":platform.system(),"anonymisation":"workspace paths replaced by sha256[:16]; no field text was ever in the ledger",
     "records":records,"selections":rows}
fd=os.open(out,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
with os.fdopen(fd,"w",encoding="utf-8") as fh: json.dump(doc,fh,indent=1,ensure_ascii=False); fh.write("\n")
print(json.dumps({"command":"ledger_export","result":"pass","path":out,"records":len(records),"selections":len(rows)},separators=(",",":")))
PY
}

# prefix mode(text|json) [days]
# memory stats: what this machine's ledger says about real use — the online
# half of E16. Counts and rates only; QC reads capsule lineage. Optional
# window in days (default all).
plg_ledger_stats() {
  python3 -B - "$1" "$2" "${3:-0}" <<'PY'
import hashlib,importlib.util,json,os,select,subprocess,sys,time
prefix,mode,days=sys.argv[1],sys.argv[2],int(sys.argv[3])
path=os.path.join(prefix,"ledger","projections.jsonl")
recs=[]
cutoff=None
try:
    for line in open(path,encoding="utf-8"):
        try: recs.append(json.loads(line))
        except Exception: pass
except FileNotFoundError: pass
if days>0:
    cutoff=time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime(time.time()-days*86400))
    recs=[r for r in recs if str(r.get("ts",""))>=cutoff]
proj=[r for r in recs if r.get("kind")=="projection"]
saves=[r for r in recs if r.get("kind")=="checkpoint"]
def rate(n,d): return round(n/d,4) if d else None
ready=[p for p in proj if p.get("result")=="ready"]
resumes=[p for p in ready if p.get("mode")=="resume"]
by_trigger={}
for p in proj: by_trigger[p.get("trigger") or "?"]=by_trigger.get(p.get("trigger") or "?",0)+1
val=[p.get("validity") or {} for p in proj if p.get("validity")]
def vcount(field,tag): return sum(1 for v in val if v.get(field)==tag)
bytes_given=[p.get("bytes") for p in proj if isinstance(p.get("bytes"),int)]
omitted=sum(1 for p in proj if p.get("sections_omitted"))
drift=[p for p in proj if p.get("result")=="failed" and str(p.get("reason_class","")).endswith("_drift")]
deltas=[s.get("delta") or {} for s in saves if s.get("delta")]
closed=sum(int(d.get("obligations_closed") or 0) for d in deltas)
closed_noev=sum(1 for d in deltas if d.get("closed_without_evidence"))
phases=[s.get("workflow") or {} for s in saves if s.get("workflow")]
refusals=sum(1 for w in phases if w.get("refused"))
out={"command":"memory_stats","result":"pass","window_days":days or None,"records":len(recs),
 "sessions":{"projections":len(proj),"by_trigger":by_trigger,"ready":len(ready),"resumed":len(resumes),
             "fresh_starts":len(ready)-len(resumes),"drift_failures":len(drift),
             "resume_rate":rate(len(resumes),len(ready))},
 "first_screen":{"bytes_avg":round(sum(bytes_given)/len(bytes_given)) if bytes_given else None,
                 "bytes_max":max(bytes_given) if bytes_given else None,"over_budget_trimmed":omitted,
                 "budget":8192},
 "validity_on_read":{"stage_stale":vcount("stage","stale"),"stage_needs_review":vcount("stage","needs_review"),
                     "stage_fresh":vcount("stage","fresh"),"unresolved_needs_review":vcount("unresolved","needs_review"),
                     "reads_with_fields":len(val),
                     "needs_review_rate":rate(vcount("stage","needs_review")+vcount("unresolved","needs_review"),len(val)) },
 "saves":{"total":len(saves),"by_origin":{},"obligations_closed":closed,"saves_closing_without_evidence":closed_noev,
          "closed_without_evidence_rate":rate(closed_noev,len(deltas)),"with_workflow":len(phases),"phase_refusals":refusals,
          "phases":{}},
 "not_measured":["model tier needed for the same acceptance (needs task runs: tests/eval/two-arm.sh)"]}
for s in saves: out["saves"]["by_origin"][s.get("origin") or "?"]=out["saves"]["by_origin"].get(s.get("origin") or "?",0)+1

# Same observed population on both sides; legacy successes lack refusal coverage.
SAVE_ORIGINS={"memory_save","memory_save_merge","mcp_save","mcp_save_merge","checkpoint_create","agent"}
observed=[r for r in recs if r.get("save_outcome_version")==1 and r.get("origin") in SAVE_ORIGINS]
accepted=sum(r.get("kind")=="checkpoint" for r in observed)
denied=[r for r in observed if r.get("kind")=="refusal"]
out["saves"]["refusals"]=len(denied)
out["saves"]["refusal_rate"]=rate(len(denied),accepted+len(denied))
out["saves"]["refusal_observation"]={
    "population":"explicit_save", "coverage":"best_effort", "version":1,
    "successes":accepted, "attempts":accepted+len(denied),
    "indeterminate_errors_excluded":sum(r.get("kind")=="save_error" for r in observed),
    "legacy_successes_excluded":sum(s.get("origin") in SAVE_ORIGINS and s.get("save_outcome_version")!=1 for s in saves),
    "by_reason":{r:sum(d.get("reason")==r for d in denied) for r in sorted({d.get("reason","other") for d in denied})}}
out["not_measured"].append("unrecorded save outcomes (pre-handler failures, crashes, unavailable ledger); historical refusal rate")
# Hook failures are recorded, not only printed to a stderr the host drops.
hook_errors=[r for r in recs if r.get("kind")=="hook_error"]
out["hooks"]={"failed_calls":len(hook_errors),
    "by_stage":{st:sum(st in (r.get("stages") or []) for r in hook_errors) for st in sorted({x for r in hook_errors for x in (r.get("stages") or [])})},
    "last_failure":max((r.get("ts") or "" for r in hook_errors),default=None) or None}

# ── production QC (S4): three numbers computed from the product itself —
#    capsule lineage + provenance, session events, projection ledger. No judge.
#    A "resume pair" = a projection of capsule C0 in workspace W (mode resume),
#    followed by the first agent-declared save in W whose lineage descends from C0.
AGENT_ORIGINS={"memory_save","mcp_save","memory_save_merge","mcp_save_merge","checkpoint_create","ui_close","ui_revoke","ui_phase","memory_revoke","memory_close","mcp_revoke"}
spec=importlib.util.spec_from_file_location("plg_store_query",os.path.join(prefix,"bin","lib","plg-store-query.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
capsules=store.require(prefix,"inventory","memory_stats",scope="capsules")["nodes"]
def load_cap(sha):
    entry=capsules.get(sha)
    return entry["capsule"] if entry else None
def known_items(cap,name):
    v=((cap or {}).get("fields") or {}).get(name) or {}
    if v.get("state")!="known": return []
    x=v.get("value")
    if isinstance(x,list): return [str(i) for i in x]
    if isinstance(x,dict): return [json.dumps(x,sort_keys=True,ensure_ascii=False)]
    return [str(x)]
def descends(cap,root_sha,limit=64):
    cur=cap; n=0
    while cur and n<limit:
        lin=cur.get("lineage") or {}
        pp=lin.get("parent_capsule_sha256")
        if pp==root_sha: return True
        if not pp or lin.get("kind")=="independent": return False
        cur=load_cap(pp); n+=1
    return False
def ts_of(x):
    try: return time.mktime(time.strptime(x,"%Y-%m-%dT%H:%M:%SZ"))
    except Exception: return None
sess_root=os.path.join(prefix,"sessions"); sessions=[]; session_inventory_errors=0
try:
    for name in os.listdir(sess_root):
        try:
            with open(os.path.join(sess_root,name,"meta.json"),encoding="utf-8") as f: m=json.load(f)
            if not isinstance(m,dict) or not isinstance(m.get("workspace"),str): raise ValueError("invalid session metadata")
            m["_dir"]=os.path.join(sess_root,name); sessions.append(m)
        except Exception: session_inventory_errors+=1
except FileNotFoundError: pass
except OSError: session_inventory_errors+=1
def calls_to_first_action(m):
    n=0
    try:
        for line in open(os.path.join(m["_dir"],"events.jsonl"),encoding="utf-8"):
            try: ev=json.loads(line)
            except Exception: continue
            if ev.get("kind")!="tool": continue
            if ev.get("files") or (ev.get("command") and any(k in ev["command"] for k in ("test","pytest","cargo","npm","make"))): return n
            n+=1
    except OSError: return None
    return None
# This single ledger's append order determines what followed a projection.
# Wall-clock timestamps may repeat or move backwards; they are not causal order.
def qc_for(ws_filter):
    pairs=[]
    for i,p in enumerate(recs):
        if p.get("kind")!="projection" or p.get("result")!="ready" or p.get("mode")!="resume": continue
        if ws_filter and p.get("workspace")!=ws_filter: continue
        c0=p.get("capsule_sha256"); ws=p.get("workspace")
        if not c0: continue
        for q in recs[i+1:]:
            if q.get("kind")!="checkpoint" or q.get("workspace")!=ws: continue
            if q.get("origin") not in AGENT_ORIGINS: continue
            cap=load_cap(q.get("capsule_sha256"))
            if cap and descends(cap,c0): pairs.append((p,q,load_cap(c0),cap)); break
            if cap: break   # the next agent save here did not descend from C0 (new work): no pair
    drift_lost=0; drift_total=0; surv_kept=0; surv_total=0; noev=0
    for p,q,c0,c1 in pairs:
        if not c0 or not c1: continue
        ev0=len(known_items(c0,"evidenceRefs")); ev1=len(known_items(c1,"evidenceRefs"))
        for name in ("constraints","unresolved"):
            before=known_items(c0,name); after=set(known_items(c1,name))
            drift_total+=len(before); surv_total+=len(before)
            for it in before:
                if it in after: surv_kept+=1
                else:
                    # an obligation may leave with evidence (closed); a constraint may leave by revoke — anything else is drift
                    if name=="unresolved" and ev1>ev0: continue
                    if q.get("origin") in ("memory_revoke","ui_revoke","mcp_revoke"): continue
                    drift_lost+=1
                    if name=="unresolved": noev+=1
        o0=known_items(c0,"objective"); o1=known_items(c1,"objective")
        if o0:
            drift_total+=1; surv_total+=1
            if o0==o1: surv_kept+=1
            elif not c1.get("closed") and (c1.get("lineage") or {}).get("kind")!="independent": drift_lost+=1
    # resume cost: first-screen bytes of the resume projection + tool calls before the first productive action
    # in the session that started with it (nearest session of the workspace started within 120 s)
    rbytes=[]; rcalls=[]
    for p in (r for r in proj if r.get("result")=="ready" and r.get("mode")=="resume" and (not ws_filter or r.get("workspace")==ws_filter)):
        if isinstance(p.get("bytes"),int): rbytes.append(p["bytes"])
        t=ts_of(str(p.get("ts","")))
        best=None
        for m in sessions:
            if m.get("workspace")!=p.get("workspace"): continue
            tm=ts_of(str(m.get("started","")))
            if t is None or tm is None or abs(tm-t)>120: continue
            if best is None or abs(tm-t)<abs(ts_of(str(best.get("started","")))-t): best=m
        if best:
            c=calls_to_first_action(best)
            if c is not None: rcalls.append(c)
    return {"resume_pairs":len(pairs),
     "drift_rate":rate(drift_lost,drift_total),"drift_items_lost":drift_lost,"declared_items":drift_total,"obligations_dropped_without_evidence":noev,
     "survival":rate(surv_kept,surv_total),
     "resume_bytes_avg":round(sum(rbytes)/len(rbytes)) if rbytes else None,
     "resume_calls_to_first_action_avg":round(sum(rcalls)/len(rcalls),1) if rcalls else None,"resume_sessions_matched":len(rcalls)}
DEF="drift_rate = declared items (constraints, unresolved, objective) lost or changed without evidence between a resume and the next agent save that descends from it, over all such items; survival = the same items still present; resume cost = first-screen bytes + tool calls before the first edit/verification in the session that started with the resume"
here=os.path.realpath(os.environ.get("CORD_PLG_STATS_CWD") or os.getcwd())
out["qc"]=dict(qc_for(None),definition=DEF)
out["qc_here"]=dict(qc_for(here),workspace=here)
# Task 0: diagnostics describe observed reports and read-time labels, never
# business correctness or saved executions. Reclassify stored events with the
# CURRENT report grammar and publish its digest so comparisons are explicit.
report_rules=False
report_rules_sha=None
classifier=None
classification_error=None
def classifier_reply(request=b""):
    # One bounded exchange, including writes and partial lines. Text readline
    # after select would still block forever if a child stopped mid-response.
    deadline=time.monotonic()+10
    output=b""
    while True:
        remaining=deadline-time.monotonic()
        if remaining<=0: raise OSError("native report classification timed out")
        readable,writable,_=select.select([classifier.stdout],
            [classifier.stdin] if request else [],[],remaining)
        if writable:
            request=request[os.write(classifier.stdin.fileno(),request[:65536]):]
        if readable:
            chunk=os.read(classifier.stdout.fileno(),4096)
            if not chunk: raise ValueError("incomplete native classification reply")
            output+=chunk
            if len(output)>4096: raise ValueError("oversized native classification reply")
            if b"\n" in output:
                if request or not output.endswith(b"\n") or output.count(b"\n")!=1:
                    raise ValueError("unexpected native classification output")
                reply=json.loads(output)
                if not isinstance(reply,dict): raise ValueError("invalid native classification reply")
                return reply
try:
    # The installed bootstrap owns binary authentication, as on other native
    # entries. Never import a test oracle or fall back to a second classifier.
    bootstrap=os.path.join(prefix,"bin","cord-plg-bootstrap")
    if (not os.path.isfile(bootstrap) or os.path.islink(bootstrap)
        or not os.access(bootstrap,os.X_OK) or not os.path.isfile(bootstrap+".sha256")
        or os.path.islink(bootstrap+".sha256")):
        raise OSError("native bootstrap is missing or invalid")
    classifier=subprocess.Popen([bootstrap,"memory_stats","1","0",prefix,"--",
        "--prefix",prefix,"--mode","json","classify-reports"],
        stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,bufsize=0)
    os.set_blocking(classifier.stdin.fileno(),False)
    os.set_blocking(classifier.stdout.fileno(),False)
    header=classifier_reply()
    if type(header.get("rules_available")) is not bool:
        raise ValueError("native report classifier unavailable")
    report_rules=header["rules_available"]
    report_rules_sha=header.get("rules_sha256")
    if report_rules_sha is not None and (not isinstance(report_rules_sha,str)
        or len(report_rules_sha)!=71 or not report_rules_sha.startswith("sha256:")
        or any(c not in "0123456789abcdef" for c in report_rules_sha[7:])):
        raise ValueError("invalid report grammar digest")
    if report_rules and report_rules_sha is None:
        raise ValueError("missing report grammar digest")
except (OSError,ValueError) as error:
    classification_error=str(error)
    report_rules=False

report_observations=[]
for m in sessions:
    bash=recognized=read_errors=0
    try:
        with open(os.path.join(m["_dir"],"events.jsonl"),encoding="utf-8") as f:
            for line in f:
                try:
                    ev=json.loads(line)
                    if not isinstance(ev,dict): raise ValueError("event is not an object")
                except (ValueError,TypeError):
                    read_errors+=1
                    continue
                if cutoff and str(ev.get("ts",""))<cutoff: continue
                if ev.get("kind")!="tool" or ev.get("name")!="Bash": continue
                bash+=1
                try:
                    if report_rules:
                        request=(json.dumps(ev,ensure_ascii=False,separators=(",",":"))+"\n").encode("utf-8")
                        if len(request)>4*1024*1024:
                            read_errors+=1
                            continue
                        reply=classifier_reply(request)
                        if type(reply.get("recognized")) is not bool:
                            raise ValueError("invalid native recognition result")
                        if "error" in reply:
                            if reply["recognized"] or not isinstance(reply["error"],str) or not reply["error"]:
                                raise ValueError("invalid native classification error")
                            read_errors+=1
                        elif reply["recognized"]: recognized+=1
                except (OSError,ValueError) as error:
                    # A broken transport is unknown for the whole response,
                    # including counts seen before the failure, never zero.
                    classification_error=str(error)
                    report_rules=False
    except (OSError,UnicodeError):
        read_errors+=1
    report_observations.append((m.get("workspace"),bash,recognized,read_errors))

if classifier is not None:
    try:
        tail,_=classifier.communicate(timeout=2)
        if tail or classifier.returncode!=0:
            classification_error=classification_error or "native report classifier failed"
    except (OSError,subprocess.TimeoutExpired) as error:
        classifier.kill()
        classifier.wait()
        classification_error=classification_error or "native report classifier did not finish"
    finally:
        classifier.stdout.close()
if classification_error:
    report_rules=False
    report_rules_sha=None

def diagnostics_for(ws_filter):
    # One event-read pass supplies both views; concurrent appends cannot make
    # the local count larger than the global count within this stats response.
    observations=[r for r in report_observations if not ws_filter or r[0]==ws_filter]
    bash=sum(r[1] for r in observations)
    recognized=sum(r[2] for r in observations)
    read_errors=sum(r[3] for r in observations)+session_inventory_errors
    reads=[p for p in resumes if not ws_filter or p.get("workspace")==ws_filter]
    counts=[p["evidence_validity_counts"] for p in reads
            if isinstance(p.get("evidence_validity_counts"),dict)
            and all(isinstance(v,int) and not isinstance(v,bool) and v>=0 for v in p["evidence_validity_counts"].values())]
    return {"bash_calls":bash,
            "report_recognized_bash_calls":recognized if report_rules else None,
            "report_recognition_rate":rate(recognized,bash) if report_rules and not read_errors else None,
            "report_rules_sha256":report_rules_sha,
            "report_classification_error":classification_error,
            "session_read_errors":read_errors,
            "session_inventory_errors":session_inventory_errors,
            "session_observations_complete":not bool(read_errors),
            "projection_reads_measured":len(counts),
            "projection_reads_unmeasured":len(reads)-len(counts),
            "fresh_evidence_ref_observations":sum(c.get("fresh",0) for c in counts) if counts else None,
            "definition":"report_recognition_rate = recorded Bash tool events with exit code and a matching report / all recorded Bash tool events, using current verifier rules (pass and fail both count); event timestamps select the window. Counts are observed only; incomplete session reads or inventory suppress the rate, and unknown-workspace inventory errors affect both views. Both views share one event-read pass, not an atomic cross-session snapshot. fresh_evidence_ref_observations = sum of fresh labels for all refs at measured resume projections (before display trimming), not unique refs or avoided executions; historical rows without counts are unmeasured."}
out["diagnostics"]=diagnostics_for(None)
out["diagnostics_here"]=dict(diagnostics_for(here),workspace=here)
out["not_measured"].extend(["task correctness / semantic verification coverage","executions actually avoided by fresh evidence"])
if mode=="json":
    print(json.dumps(out,separators=(",",":"),ensure_ascii=False)); sys.exit(0)
s=out
print("memory stats"+(" (last %d days)"%days if days else "")+": %d records"%s["records"])
print("  sessions   : %d projections (%s); resumed %d, fresh %d, drift failures %d"%(s["sessions"]["projections"],
      ", ".join("%s %d"%kv for kv in by_trigger.items()) or "none",s["sessions"]["resumed"],s["sessions"]["fresh_starts"],s["sessions"]["drift_failures"]))
fs=s["first_screen"]
print("  first screen: avg %s B, max %s B of 8192; trimmed %d time(s)"%(fs["bytes_avg"],fs["bytes_max"],fs["over_budget_trimmed"]))
v=s["validity_on_read"]
print("  on read    : stage fresh %d / needs_review %d / stale %d; obligations needs_review %d"%(v["stage_fresh"],v["stage_needs_review"],v["stage_stale"],v["unresolved_needs_review"]))
sv=s["saves"]
ro=sv["refusal_observation"]
print("  save refusals: %d / %d observed determinate outcomes; rate %s (best-effort; %d legacy successes, %d indeterminate errors excluded)"%(sv["refusals"],ro["attempts"],sv["refusal_rate"] if sv["refusal_rate"] is not None else "n/a",ro["legacy_successes_excluded"],ro["indeterminate_errors_excluded"]))
hk=s["hooks"]
if hk["failed_calls"]: print("  hook failures: %d call(s) (%s); last %s — these calls were not recorded"%(hk["failed_calls"],", ".join("%s %d"%kv for kv in hk["by_stage"].items()),hk["last_failure"]))
print("  saves      : %d (%s); obligations closed %d, closed without evidence in %d save(s)"%(sv["total"],", ".join("%s %d"%kv for kv in sv["by_origin"].items()) or "none",sv["obligations_closed"],sv["saves_closing_without_evidence"]))
if sv["with_workflow"]: print("  workflow   : %d save(s) with a phase (%s); %d refused"%(sv["with_workflow"],", ".join("%s %d"%kv for kv in sv["phases"].items()),sv["phase_refusals"]))
q=s["qc_here"] if s["qc_here"]["resume_pairs"] else s["qc"]
print("  QC%s: %d resume pair(s); drift %s (%d of %d declared items lost, %d obligations dropped without evidence); survival %s"%(
      " (here)   " if s["qc_here"]["resume_pairs"] else "         ",q["resume_pairs"],q["drift_rate"] if q["drift_rate"] is not None else "n/a",q["drift_items_lost"],q["declared_items"],q["obligations_dropped_without_evidence"],
      q["survival"] if q["survival"] is not None else "n/a"))
print("  resume cost: first screen avg %s B; %s tool call(s) before the first edit/verification (%d session(s) matched)"%(
      q["resume_bytes_avg"] if q["resume_bytes_avg"] is not None else "n/a",q["resume_calls_to_first_action_avg"] if q["resume_calls_to_first_action_avg"] is not None else "n/a",q["resume_sessions_matched"]))
print("  not measured: "+"; ".join(s["not_measured"]))
d=s["diagnostics_here"]
print("  reports (here): %s / %d recorded Bash calls; recognition %s; read errors %d"%(
      d["report_recognized_bash_calls"] if d["report_recognized_bash_calls"] is not None else "n/a",d["bash_calls"],
      d["report_recognition_rate"] if d["report_recognition_rate"] is not None else "n/a",d["session_read_errors"]))
print("  evidence (here): %s fresh ref observations; %d measured / %d unmeasured resume reads (not avoided executions)"%(
      d["fresh_evidence_ref_observations"] if d["fresh_evidence_ref_observations"] is not None else "n/a",
      d["projection_reads_measured"],d["projection_reads_unmeasured"]))
PY
}
