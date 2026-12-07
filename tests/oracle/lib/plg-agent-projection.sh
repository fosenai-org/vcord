#!/bin/sh
# Agent-facing projection of the bare `start` result. It is a renderer over
# the public `--json start` contract, not a fourth code path: it derives a
# bounded Markdown view any compatible Agent can read at session start (from a
# Harness hook, an AGENTS-style instruction, or by hand). It launches nothing,
# writes nothing, and owns no Checkpoint or Cord terminal truth.
# shellcheck disable=SC2148

plg_agent_projection_render() {
  # json-file exit-code workspace-hint prefix
  python3 -S - "$@" <<'PY'
import hashlib,json,os,subprocess,sys
json_file,exit_code,hint,prefix=sys.argv[1:]
_store_root=os.path.join(prefix,"workspace-checkpoints")
_store_reader=None
def capsule_physical_path(path,digest):
    global _store_reader
    if _store_reader is None:
        module=os.path.join(prefix,"bin","lib","plg-workspace-selection-store.py")
        _store_reader={"__name__":"cord_plg_projection_store"}
        exec(compile(open(module,"rb").read(),module,"exec"),_store_reader)
    return _store_reader["resolve_capsule_read_path"](_store_root,path,digest)

def capsule_read(path,digest):
    physical=capsule_physical_path(path,digest)
    raw=open(physical,"rb").read()
    if "sha256:"+hashlib.sha256(raw).hexdigest()!=digest: raise ValueError("capsule_digest_mismatch")
    return raw,physical

def capsule_bytes(path,digest):
    return capsule_read(path,digest)[0]

# ── policy pack (E15): what to give, in what order, how much, and what expires
# on what. Data, not code: bin/policies/<id>.json, or the file named by
# CORD_PLG_POLICY (start --policy). An unreadable explicit policy fails closed;
# the bundled default must exist.
VALID_TAGS={"fresh","needs_review","stale","invalid"}
SECTION_KEYS={"continuation","unresolved","objective","constraints","next","evidence","stage","summary","retained","facts"}
OPTIONAL_KEYS={"previous"}   # sections a policy need not list; they keep their natural place
def load_policy():
    explicit=os.environ.get("CORD_PLG_POLICY") or ""
    path=explicit or os.path.join(prefix,"bin","policies","v0.json")
    try:
        pol=json.loads(open(path,"rb").read().decode("utf-8"))
        assert isinstance(pol,dict) and pol.get("kind")=="cord-plg-policy" and isinstance(pol.get("id"),str) and pol["id"]
        assert isinstance(pol.get("budget_bytes"),int) and 1024<=pol["budget_bytes"]<=65536
        assert isinstance(pol.get("order"),list) and set(pol["order"])-OPTIONAL_KEYS==SECTION_KEYS and len(pol["order"])==len(set(pol["order"]))
        assert set(pol.get("never_dropped",[]))<=SECTION_KEYS and "unresolved" in pol.get("never_dropped",[])
        assert set(pol.get("durable_fields",[]))<={"objective","constraints","unresolved"}
        t=pol.get("tiers",{}); assert set(t)=={"unchanged","elsewhere_changed","touched_changed","no_touched_list"} and set(t.values())<=VALID_TAGS
        assert pol.get("next_when_code_changed") in VALID_TAGS and pol.get("closure_without_evidence") in VALID_TAGS and pol.get("evidence_sha_mismatch") in VALID_TAGS
        return pol
    except Exception:
        print(json.dumps({"command":"start","result":"failed","reason_class":"policy_invalid","policy":path,
                          "next":"fix or remove the policy file; the bundled bin/policies/v0.json is the default"}))
        raise SystemExit(2)
POLICY=load_policy()
try:
    o=json.load(open(json_file,encoding="utf-8"))
except Exception:
    o={"command":"start","result":"failed","reason_class":"context_projection_failed","next":"cord-plg doctor"}
ws=o.get("workspace") or hint or os.getcwd()

def git(*args):
    try:
        r=subprocess.run(["git","-C",ws,*args],capture_output=True,text=True,timeout=10)
        return r.stdout.strip() if r.returncode==0 else None
    except Exception:
        return None

# ── fresh facts (read now; never authority). The basis provider answers; the
#    registry (plg-basis.py) picks it the same way the save path does.
# Test oracle: the basis registry lives beside it (CORD_PLG_ORACLE_LIB), the
# product prefix no longer ships it.
_reg=os.path.join(os.environ.get("CORD_PLG_ORACLE_LIB") or os.path.join(prefix,"bin","lib"),"plg-basis.py")
_bns={"__name__":"cord_plg_basis"}
exec(compile(open(_reg,"rb").read(),_reg,"exec"),_bns)
_bns["load_providers"](prefix,{})
_prov=_bns["provider_for"](ws)
basis=_prov["NAME"]
_ff=_prov["fresh"](ws)
branch=_ff.get("branch"); head=_ff.get("head"); head_short=_ff.get("head_short"); dirty=_ff.get("dirty"); up=_ff.get("upstream")

# ── locate the capsule (read-only). Resume: from capsule_locator. Same-scope
#    drift failure: the JSON carries the selected capsule's digest; the store
#    layout is content-addressed under the prefix.
cap=None; cap_source=None
cont=o.get("continuation") if isinstance(o.get("continuation"),dict) else None
loc=(cont or {}).get("capsule_locator","")
if loc.startswith("file://"): cap_path=loc[len("file://"):]
else:
    d=o.get("active_selection_capsule_sha256") or ""
    cap_path=os.path.join(prefix,"workspace-checkpoints",d[7:],"capsule.json") if d.startswith("sha256:") else None
if cap_path:
    try:
        digest=(cont or {}).get("capsule_sha256") or o.get("active_selection_capsule_sha256")
        raw,cap_source=capsule_read(cap_path,digest)
        cap=json.loads(raw.decode("utf-8"))
    except Exception: cap=None

# ── classified expiry (policy v0, Q1). Anchors are objective events only.
fields=(cap or {}).get("fields") if isinstance((cap or {}).get("fields"),dict) else None
ident=(cap or {}).get("workspace_identity") or {}
basis_head=ident.get("head"); basis_dirty=ident.get("dirty_fingerprint")
# The store already compared the checkpoint identity with the live workspace:
# on resume they match; on a same-scope drift failure the JSON names the
# dimensions that moved. The renderer never recomputes fingerprints.
dims=o.get("mismatch_dimensions") if isinstance(o.get("mismatch_dimensions"),list) else []
# M2 ⓪: a resume after the basis moved forward carries continuation.basis_moved
# instead of a failure; it names the same dimensions.
moved=(cont or {}).get("basis_moved") if isinstance((cont or {}).get("basis_moved"),dict) else None
if moved:
    dims=list(dims)+(["branch_ref"] if "current_line" in moved else [])+(["head"] if moved.get("saved_head")!=moved.get("current_head") else [])+["dirty_fingerprint"]
head_moved="head" in dims or bool(basis_head and head and basis_head!=head)
tree_moved="dirty_fingerprint" in dims
code_changed=head_moved or tree_moved

# ── three tiers (policy v0.1). When the capsule records the files this work
# rested on (touched_files, tool-computed at save), expiry asks about *them*
# first:  touched file changed → stale (re-verify);  only other files changed →
# needs_review (carry on, but told);  nothing changed → fresh.  Capsules without
# the list keep the v0 rule (any repo change → stale).
touched=(cap or {}).get("touched_files") if isinstance((cap or {}).get("touched_files"),list) else None
if touched==[]: touched=None   # an empty list carries no information: v0 rule
touched_changed=[]; elsewhere_changed=None
if touched is not None and code_changed:
    for e in touched:
        path=os.path.join(ws,e.get("path",""))
        if os.path.isfile(path) and not os.path.islink(path):
            try: now="sha256:"+hashlib.sha256(open(path,"rb").read()).hexdigest()
            except Exception: now=None
        else: now=None
        if now!=e.get("sha256"): touched_changed.append(e.get("path",""))
    if not touched_changed:
        moved=set()
        if basis_head and head and basis_head!=head:
            moved.update(p for p in (git("diff","--name-only",basis_head,head) or "").splitlines() if p)
        moved.update(p for p in (git("diff","--name-only","HEAD") or "").splitlines() if p)
        moved.update(p for p in (git("ls-files","-o","--exclude-standard") or "").splitlines() if p)
        elsewhere_changed=sorted(moved-{e.get("path") for e in touched})
tier=POLICY["tiers"]["unchanged"]
if code_changed:
    if touched is None: tier=POLICY["tiers"]["no_touched_list"]
    elif touched_changed: tier=POLICY["tiers"]["touched_changed"]
    else: tier=POLICY["tiers"]["elsewhere_changed"]

# ── obligation closure needs evidence (rail against "declared done"). If this
# capsule emptied an obligation list its parent still carried and brought no
# evidence with it, the list is shown needs_review: the reader should check
# what closed them before trusting "nothing left". Dropping *some* items is a
# person's explicit decision (memory revoke) and is not questioned; the ledger
# still labels every closure for E16. Save is never blocked.
closed_without_evidence=[]
lin=(cap or {}).get("lineage") or {}
psha=lin.get("parent_capsule_sha256") or ""
if fields and psha.startswith("sha256:"):
    try:
        parent=json.loads(capsule_bytes(os.path.join(_store_root,psha[7:],"capsule.json"),psha).decode("utf-8"))
        def items(c):
            v=((c.get("fields") or {}).get("unresolved") or {})
            return [str(x) for x in v["value"]] if v.get("state")=="known" and isinstance(v.get("value"),list) else []
        gone=[x for x in items(parent) if x not in items(cap)]
        ev=fields.get("evidenceRefs",{}); pev=(parent.get("fields") or {}).get("evidenceRefs",{})
        n_ev=len(ev["value"]) if ev.get("state")=="known" and isinstance(ev.get("value"),list) else 0
        n_pev=len(pev["value"]) if pev.get("state")=="known" and isinstance(pev.get("value"),list) else 0
        if gone and not items(cap) and n_ev==0 and n_ev<=n_pev: closed_without_evidence=gone
    except Exception: closed_without_evidence=[]

# ── workflow (v0): phase, what is next, and what still blocks leaving. The
# adjudicator module is the same code the save path runs; nothing is judged twice
# differently. Absent workflow key → no lines.
wf=(cap or {}).get("workflow") if isinstance((cap or {}).get("workflow"),dict) else None
wf_lines=[]
if wf and fields:
    try:
        wf_mod=os.path.join(prefix,"bin","lib","plg-workflow.py")
        exec(compile(open(wf_mod,"rb").read(),wf_mod,"exec"),globals())
        spec=load_workflow_spec(prefix,wf.get("spec"))
        names=[p["name"] for p in spec["phases"]] if spec else []
        ph=wf.get("phase"); i=names.index(ph) if ph in names else -1
        nxt=names[i+1] if 0<=i<len(names)-1 else None
        term=bool(spec and next(p for p in spec["phases"] if p["name"]==ph).get("terminal")) if i>=0 else False
        line="- workflow: "+str(wf.get("spec"))+" · phase "+str(ph)+(" (entered at "+str(wf.get("entered_head") or "?")[:7]+")")
        if term:
            carried=len(fields.get("unresolved",{}).get("value") or []) if fields.get("unresolved",{}).get("state")=="known" else 0
            line+=" · finished"+(" · %d obligation(s) carried over → start with them or memory_start fresh=true"%carried if carried else "")
        elif nxt: line+=" · next: "+nxt
        wf_lines.append(line)
        if spec and not term and nxt:
            pf=None
            try: pf=json.loads(capsule_bytes(os.path.join(_store_root,psha[7:],"capsule.json"),psha).decode("utf-8")).get("fields") if psha.startswith("sha256:") else None
            except Exception: pf=None
            baseline=lambda since: workflow_baseline_fields(prefix,wf,since,pf)
            blocking=workflow_blocking(spec,ph,"exit",fields,pf,touched or [],bool(wf.get("carry_over")),baseline)
            blocking+=workflow_blocking(spec,nxt,"enter",fields,pf,touched or [],bool(wf.get("carry_over")),baseline)
            if blocking: wf_lines.append("- to leave "+ph+": "+", ".join(blocking))
    except Exception:
        wf_lines=["- workflow: "+str(wf.get("spec"))+" · phase "+str(wf.get("phase"))+" (spec unavailable)"]

def validity(name):
    """Q1: durable fields answer only to people; stage/evidence/next answer to code. Anchors from POLICY."""
    if name=="unresolved": return POLICY["closure_without_evidence"] if closed_without_evidence else "fresh"
    if name in POLICY["durable_fields"]: return "fresh"
    if name=="stage": return tier
    if name=="next": return POLICY["next_when_code_changed"] if tier!="fresh" else "fresh"
    if name=="evidenceRefs": return tier
    return "fresh"

def _evidence_validity(ref):
    l=ref.get("locator",""); path=l[len("file://"):] if l.startswith("file://") else (l if os.path.isabs(l) else os.path.join(ws,l))
    if ref.get("sha256") and path.startswith(_store_root+os.sep):
        try: path=capsule_physical_path(path,ref["sha256"])
        except Exception: return "unknown"
    if ref.get("sha256") and os.path.isfile(path):
        try:
            if "sha256:"+hashlib.sha256(open(path,"rb").read()).hexdigest()!=ref["sha256"]: return POLICY["evidence_sha_mismatch"]
        except Exception: return "unknown"
    return tier

evidence_tags={}
def evidence_validity(ref):
    # The displayed label and its diagnostic observation must be the same
    # read, even if an external writer changes a file during rendering.
    key=id(ref)
    if key not in evidence_tags:
        evidence_tags[key]=_evidence_validity(ref)
    return evidence_tags[key]

def show(v,fmt):
    if v.get("state")=="unknown": return "unknown ("+str(v.get("reason",""))+")"
    return fmt(v.get("value"))

lines=["# Cord PLG handoff projection","", "- result: "+str(o.get("result",""))]
ready=o.get("result")=="ready"
if ready:
    lines+=["- mode: "+str(o.get("mode","")),"- workspace: "+ws]
else:
    lines+=["- reason: "+str(o.get("reason_class") or o.get("reason") or "unknown")]
    if o.get("human_action_required"): lines.append("- human_action_required: true")
    if o.get("next"): lines.append("- next: "+str(o["next"]))
    dims=o.get("mismatch_dimensions")
    if isinstance(dims,list) and dims: lines.append("- mismatch_dimensions: "+", ".join(map(str,dims)))

# Q2 order: 1 identity, 2 unresolved, 3 objective, 4 constraints, 5 next,
# 6 evidence, 7 stage, 8 summary, 9 fresh facts. Sections are built separately so
# the budget can drop them from the tail (9 → 3); 1–2 are never dropped.
BUDGET=POLICY["budget_bytes"]
sections=[]   # (key, droppable, lines)
basis_lines=[]  # changing observations stay after policy sections, never dropped
def add(key,droppable,body): sections.append((key,key not in POLICY["never_dropped"] and droppable,body))

if cap:
    hdr=["","## Continuation (verified navigation, not authority)",""]
    if cont:
        for k in ("capsule_locator","capsule_sha256","call_id"):
            if cont.get(k): hdr.append("- "+k+": "+str(cont[k]))
    else:
        hdr.append("- capsule: "+cap_source+" (selected checkpoint; this workspace has drifted from it — the durable half below still applies, the code-bound half needs re-verification)")
    basis_lines.append("- basis: "+(cap.get("basis_provider") or "git")+" "+str(basis_head or "?")[:12]+(" → now "+head[:12]+" (moved)" if head_moved else " (same)")+("; state changed since checkpoint" if tree_moved else ""))
    hdr.extend(wf_lines)
    if closed_without_evidence:
        hdr.append("- %d obligation(s) closed since the previous checkpoint with no evidence recorded — unresolved needs_review: check what closed them"%len(closed_without_evidence))
    if code_changed and touched is not None:
        if touched_changed: basis_lines.append("- touched files changed: "+", ".join(touched_changed[:8])+(" … +%d"%(len(touched_changed)-8) if len(touched_changed)>8 else "")+" — code-bound half is stale, re-verify")
        else: basis_lines.append("- %d file(s) changed elsewhere, none of the %d this work touched — code-bound half needs_review, not stale"%(len(elsewhere_changed or []),len(touched)))
    add("continuation",False,hdr)
    if fields:
        prov=cap.get("provenance") if isinstance(cap.get("provenance"),dict) else {}
        def sect(key,title,name,render,droppable=True):
            v=fields.get(name,{}); tag=validity(name)
            # provenance words: nothing for declared (the default), "tool saw" for derived, "inherited" for carried
            who={"derived":" (tool saw)","inherited":" (inherited)"}.get(prov.get(name),"")
            body=["","### "+title+who+" — "+tag]
            # nothing declared: say so, not as a list item an agent could take for an obligation
            if v.get("state")=="unknown": body.append("(not recorded yet)" if v.get("reason") in ("auto_save_no_agent_summary","not_provided") else "- unknown ("+str(v.get("reason",""))+")")
            else: render(v["value"],body)
            add(key,droppable,body)
        sect("unresolved","Unresolved obligations (never dropped)","unresolved",lambda xs,b:b.extend("- [%d] %s"%(i,x) for i,x in enumerate(xs)),droppable=False)
        sect("objective","Objective","objective",lambda x,b:b.append("- "+x))
        sect("constraints","Constraints","constraints",lambda xs,b:b.extend("- "+x for x in xs))
        def render_next(x,b):
            b.append("- ["+x.get("kind","instruction")+"] "+x.get("text",""))
            if code_changed: b.append("- note: code changed since this was written; re-check stage and evidence before following it")
        sect("next","Next","next",render_next)
        def render_ev(xs,b):
            for r in xs:
                tag=evidence_validity(r); extra=(" — "+r["note"]) if r.get("note") else ""
                if r.get("metric") is not None: extra=" = "+str(r["metric"])+extra
                b.append("- "+tag+": "+r.get("locator","")+extra)
            if code_changed: b.append("- note: evidence was recorded at basis head; stale means re-run before trusting")
        sect("evidence","Evidence (locators only; read on demand)","evidenceRefs",render_ev)
        sect("stage","Stage","stage",lambda x,b:b.append("- "+x))
    if cap.get("summary"):
        add("summary",True,["","### Summary (free text, untrusted navigation)","","- summary: "+str(cap["summary"]).replace("\n"," ")])
elif cont:
    body=["","## Continuation (verified navigation, not authority)",""]
    for k in ("capsule_locator","capsule_sha256","request_locator","call_id"):
        if cont.get(k): body.append("- "+k+": "+str(cont[k]))
    if cont.get("summary"): body.append("- summary: "+str(cont["summary"]).replace("\n"," "))
    add("continuation",False,body)
prev=o.get("previous")
if isinstance(prev,dict):
    body=["","## Previous work here is finished (nothing inherited)","",
          "- closed at: "+str(prev.get("closed_head","?"))[:7],"- objective was: "+str(prev.get("objective",""))]
    if prev.get("carried_over"): body+=["- carried over — put these in your first save:"]+["  - "+str(x) for x in prev["carried_over"]]
    body.append("- retained: "+str(prev.get("capsule_locator","")))
    add("previous",False,body)
ret=o.get("retained_checkpoint")
if isinstance(ret,dict) and not isinstance(prev,dict):
    body=["","## Retained checkpoint (not selected for this work)",""]
    for k in ("capsule_locator","capsule_sha256"):
        if ret.get(k): body.append("- "+k+": "+str(ret[k]))
    add("retained",True,body)
if head:
    if basis!="git":
        add("facts",True,["","## Fresh "+basis+" facts (read now; not authority)","",
            "- basis: "+basis,"- line: "+str(branch),"- version: "+str(head_short),"- files_diverged_from_manifest: "+str(dirty)])
    else:
        add("facts",True,["","## Fresh workspace facts (read now; not authority)","",
            "- branch: "+str(branch),"- head: "+str(head_short),"- dirty_files: "+str(dirty),
            "- unpushed_commits: "+(up if up is not None else "unknown (no upstream)")])
tail=(["","## Current basis observation (read now; not authority)",""]+basis_lines) if basis_lines else []
tail += ["","## Instruction",""]
if ready:
    tail.append("- "+str(o.get("instruction") or "Continue the user's coding work in this verified workspace. Do not automatically execute or claim a protected Cord action."))
else:
    tail.append("- This workspace is not verified. Do not claim a Cord continuation; surface `next` to the user before coding.")
tail.append("- Re-run `cord-plg start --agent` after any Checkpoint change; this view is a snapshot.")

def assemble(secs):
    out=list(lines)
    for _,_,body in secs: out.extend(body)
    out.extend(tail)
    return "\n".join(out)+"\n"

# Budget: drop droppable sections from the tail until it fits; each dropped
# section leaves one line so the reader knows what to fetch and where.
where=(cap_source or (cont or {}).get("capsule_locator") or "the selected capsule")
omitted=[]
# Q2 order comes from the policy; sections keep their content, only their place moves.
_rank={k:i for i,k in enumerate(POLICY["order"])}
_rank.setdefault("previous",_rank.get("continuation",0)+0.5)   # right after the identity block unless a policy places it
cur=sorted(sections,key=lambda sec:_rank.get(sec[0],len(_rank)))
def with_omitted(c):
    # the "omitted" line costs bytes too; count it while deciding what to drop,
    # otherwise the core step below trims obligations that a droppable section
    # should have paid for
    return c+([("omitted",False,["","## Omitted (over budget)","","- "+", ".join(omitted)+" — read "+where])] if omitted else [])
while len(assemble(with_omitted(cur)).encode())>BUDGET:
    idx=None
    for i in range(len(cur)-1,-1,-1):
        if cur[i][1]: idx=i; break
    if idx is None: break
    omitted.insert(0,cur[idx][0]); cur=cur[:idx]+cur[idx+1:]
cur=with_omitted(cur)
# If the undroppable core still exceeds the budget, keep obligations visible by count.
if len(assemble(cur).encode())>BUDGET:
    for i,(k,d,body) in enumerate(cur):
        if k!="unresolved": continue
        items=[l for l in body if l.startswith("- ")]; head_lines=[l for l in body if not l.startswith("- ")]
        kept=[]
        for it in items:
            trial=cur[:i]+[(k,d,head_lines+kept+[it,"- … and %d more obligations — read %s"%(len(items)-len(kept)-1,where)])]+cur[i+1:]
            if len(assemble(trial).encode())>BUDGET: break
            kept.append(it)
        if len(kept)<len(items):
            cur=cur[:i]+[(k,d,head_lines+kept+["- … and %d more obligations — read %s"%(len(items)-len(kept),where)])]+cur[i+1:]
        break
out=assemble(cur)
if len(out.encode())>BUDGET: raise SystemExit(1)
# Ledger line (tags and pointers only, no field text) on fd 3 when the caller opened it.
try:
    # Observed labels, not avoided test executions. Count all refs in the
    # known field, including refs omitted by the display budget. Missing/unknown
    # fields stay unmeasured; an empty known list is a measured zero.
    evidence_counts=None
    ev_field=fields.get("evidenceRefs",{}) if fields else {}
    if ready and o.get("mode")=="resume" and ev_field.get("state")=="known" and isinstance(ev_field.get("value"),list):
        evidence_counts={}
        for ref in ev_field["value"]:
            tag=evidence_validity(ref)
            evidence_counts[tag]=evidence_counts.get(tag,0)+1
    rec={"kind":"projection","trigger":os.environ.get("CORD_PLG_PROJECTION_TRIGGER","agent"),"policy":POLICY["id"],
         "result":o.get("result"),"mode":o.get("mode"),"reason_class":o.get("reason_class"),
         "workspace":ws,"head":(head_short or None),"capsule_sha256":(cont or {}).get("capsule_sha256") or o.get("active_selection_capsule_sha256"),
         "capsule_schema":(cap or {}).get("schema_version"),"basis":basis,"code_changed":bool(code_changed),
         "validity":({k:validity(k) for k in ("objective","constraints","unresolved","stage","evidenceRefs","next")} if fields else None),
         "evidence_validity_counts":evidence_counts,
         "workflow":({"spec":wf.get("spec"),"phase":wf.get("phase")} if wf else None),
         "unknown_fields":([k for k in fields if fields[k].get("state")=="unknown"] if fields else None),
         "sections_given":[k for k,_,_ in cur if k!="omitted"],"sections_omitted":omitted,
         "bytes":len(out.encode()),"budget":BUDGET}
    os.write(3,(json.dumps(rec,separators=(",",":"),ensure_ascii=False)+"\n").encode("utf-8"))
except Exception:
    pass
sys.stdout.write(out)
PY
}

cmd_start_agent() {
  # Read-only: only the bare start form is projected. --fresh and explicit
  # protected handoffs stay human/JSON decisions so a Harness hook can never
  # register or replace a selection by accident.
  _tmp=$(mktemp -d "${TMPDIR:-/tmp}/plg-start-agent.XXXXXX") || die failed "failed to prepare start"
  if [ "${HOOK_SEEN:-0}" -eq 1 ] && [ ! -t 0 ] && [ -r "$SCRIPT_DIR/lib/plg-hooks.py" ]; then
    # Hook mode: the host's SessionStart payload is on stdin. It opens the session
    # object and notices earlier sessions here that never ended. Never fatal.
    CORD_PLG_HOOK_CLI="$SCRIPT_DIR/cord-plg" CORD_PLG_PREFIX="$PREFIX" python3 -S "$SCRIPT_DIR/lib/plg-hooks.py" session-start >/dev/null 2>&1 || true
  fi
  set +e
  CORD_PLG_PREFIX="$PREFIX" "$SCRIPT_DIR/cord-plg" --json start >"$_tmp/start.json" 2>"$_tmp/start.err"
  _ec=$?
  if [ "${HOOK_SEEN:-0}" -eq 1 ] && [ "$_ec" -ne 0 ]; then
    # Hook mode: outside a Git workspace there is nothing to hand over; stay silent
    # so a host-wide SessionStart hook does not nag in every unrelated directory.
    _reason=$(python3 -S -c 'import json,sys
try: print(json.load(open(sys.argv[1])).get("reason_class",""))
except Exception: print("")' "$_tmp/start.json" 2>/dev/null)
    case "$_reason" in
      workspace_not_git|git_unavailable)
        # Not a workspace. If continuations exist in workspaces *under* this
        # directory (a project container), list them once; otherwise stay silent.
        python3 -S - "$PREFIX" "$PWD" <<'PY'
import glob,hashlib,json,os,sys
prefix,cwd=sys.argv[1:]; cur=os.path.realpath(cwd).rstrip("/")+"/"
# a home directory or / is not a project container; never list from there
if cur in (os.path.realpath(os.path.expanduser("~")).rstrip("/")+"/","/"): sys.exit(0)
root=os.path.join(prefix,"workspace-checkpoints"); rows=[]
reader={"__name__":"cord_plg_container_store"}
module=os.path.join(prefix,"bin","lib","plg-workspace-selection-store.py")
exec(compile(open(module,"rb").read(),module,"exec"),reader)
for ptr in glob.glob(os.path.join(root,"selections","*","*","active.json")):
    try:
        p=json.load(open(ptr))
        physical=reader["resolve_capsule_read_path"](root,p["capsule_path"],p["capsule_sha256"])
        raw=open(physical,"rb").read()
        if "sha256:"+hashlib.sha256(raw).hexdigest()!=p["capsule_sha256"]: continue
        c=json.loads(raw.decode("utf-8"))
    except Exception: continue
    ws=(c.get("workspace_identity") or {}).get("workspace") or ""
    if not ws.startswith(cur) or c.get("kind")!="workspace_continuation": continue
    if ws[len(cur):].count("/")>3: continue   # only nearby worktrees, not the whole disk
    o=(c.get("fields") or {}).get("objective",{}); summ=o.get("value") if o.get("state")=="known" else c.get("summary","")
    rows.append((ws,(c["workspace_identity"].get("branch_ref") or "").replace("refs/heads/",""),str(summ)[:90]))
if rows:
    print("# Cord PLG: this directory is not a Git workspace, but work memory exists below it")
    print()
    for ws,br,summ in sorted(rows): print("- "+ws+"  ("+br+")\n  "+summ)
    print()
    print("Open the session in one of those directories to continue that work. Nothing was loaded.")
PY
        rm -rf "$_tmp"; trap - EXIT; exit 0 ;;
    esac
  fi
  if [ "${HOOK_SEEN:-0}" -eq 1 ] && [ "$_ec" -eq 0 ] && python3 -S -c 'import json,sys
o=json.load(open(sys.argv[1])); sys.exit(0 if o.get("mode")=="fresh" and "continuation" not in o and "retained_checkpoint" not in o else 1)' "$_tmp/start.json" 2>/dev/null; then
    # Hook mode, nothing saved for this workspace: nothing to hand over, stay silent.
    rm -rf "$_tmp"; trap - EXIT; exit 0
  fi
  CORD_PLG_PROJECTION_TRIGGER="${CORD_PLG_PROJECTION_TRIGGER:-$([ "${HOOK_SEEN:-0}" -eq 1 ] && echo hook || echo agent)}" \
    plg_agent_projection_render "$_tmp/start.json" "$_ec" "$PWD" "$PREFIX" 3>"$_tmp/ledger.line"
  _rc=$?
  set -e
  if [ -s "$_tmp/ledger.line" ] && [ -r "$SCRIPT_DIR/lib/plg-ledger.sh" ]; then
    # shellcheck disable=SC1091
    . "$SCRIPT_DIR/lib/plg-ledger.sh"
    plg_ledger_append "$PREFIX" "$(cat "$_tmp/ledger.line")"
  fi
  # rc 2: the renderer already emitted its own failure (e.g. policy_invalid) — terminal.
  # rc 1: the renderer could not produce a view; fall back to the raw start JSON.
  if [ "$_rc" -eq 2 ]; then rm -rf "$_tmp"; trap - EXIT; exit 2; fi
  if [ "$_rc" -ne 0 ]; then cat "$_tmp/start.json"; fi
  rm -rf "$_tmp"
  trap - EXIT
  exit "$_ec"
}
