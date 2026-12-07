#!/bin/sh
# Frozen checkpoint ledger oracle; never shipped.
# prefix capsule-path  -> compute the checkpoint line and append it, one process
plg_ledger_record_checkpoint() {
  CORD_PLG_LEDGER_APPEND_TO="$1/ledger" plg_ledger_checkpoint_line "$1" "$2" >/dev/null
}

# prefix capsule-path  -> json line describing the checkpoint and its delta vs parent
# (with CORD_PLG_LEDGER_APPEND_TO set, the line is appended there instead of returned)
plg_ledger_checkpoint_line() {
  python3 -B -S - "$1" "$2" "${CORD_PLG_LEDGER_ORIGIN:-checkpoint_create}" <<'PY' 2>/dev/null || printf '{}'
import hashlib,importlib.util,json,os,sys
prefix,cap_path,origin=sys.argv[1:]
root=os.path.join(prefix,"workspace-checkpoints")
spec=importlib.util.spec_from_file_location("plg_selection_store",os.path.join(prefix,"bin","lib","plg-workspace-selection-store.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
cap=json.load(open(cap_path,encoding="utf-8"))
sha="sha256:"+hashlib.sha256(open(cap_path,"rb").read()).hexdigest()
lin=cap.get("lineage") or {}
wf=cap.get("workflow") if isinstance(cap.get("workflow"),dict) else None
refused=os.environ.get("CORD_PLG_LEDGER_PHASE_REFUSED") or None
rec={"kind":"checkpoint","save_outcome_version":1,"origin":origin,"capsule_sha256":sha,"schema":cap.get("schema_version"),
     "workflow":({"spec":wf.get("spec"),"phase":wf.get("phase"),"refused":refused} if (wf or refused) else None),
     "workspace":(cap.get("workspace_identity") or {}).get("workspace"),
     "head":((cap.get("workspace_identity") or {}).get("head") or "")[:12],
     "lineage":lin.get("kind"),"parent_capsule_sha256":lin.get("parent_capsule_sha256")}
def counts(c):
    f=c.get("fields") if isinstance(c.get("fields"),dict) else None
    if not f: return None
    def n(name):
        v=f.get(name,{}); return len(v["value"]) if v.get("state")=="known" and isinstance(v.get("value"),list) else None
    return {"unresolved":n("unresolved"),"constraints":n("constraints"),"evidence":n("evidenceRefs"),
            "stage":hashlib.sha256(json.dumps(f.get("stage"),sort_keys=True).encode()).hexdigest()[:12],
            "objective":hashlib.sha256(json.dumps(f.get("objective"),sort_keys=True).encode()).hexdigest()[:12],
            "known":sum(1 for k in ("objective","constraints","stage","unresolved","evidenceRefs","next") if f.get(k,{}).get("state")=="known")}
now=counts(cap); rec["fields"]=now
psha=lin.get("parent_capsule_sha256")
if psha and psha.startswith("sha256:"):
    pp=os.path.join(root,psha[7:],"capsule.json")
    try:
        physical=store.resolve_capsule_read_path(root,pp,psha)
        with open(physical,"rb") as handle: parent_raw=handle.read()
        if "sha256:"+hashlib.sha256(parent_raw).hexdigest()!=psha: raise ValueError("capsule_digest_mismatch")
        parent=json.loads(parent_raw); before=counts(parent)
        if now and before:
            # Obligation closure is the outcome label E16 trains and scores on:
            # which obligations disappeared since the parent, and whether any
            # evidence arrived with them. Counts and a flag only — no text.
            def items(c,name):
                v=(c.get("fields") or {}).get(name,{})
                return set(map(str,v["value"])) if v.get("state")=="known" and isinstance(v.get("value"),list) else set()
            closed=items(parent,"unresolved")-items(cap,"unresolved")
            evidence_added=(now["evidence"] or 0)-(before["evidence"] or 0)
            pwf=parent.get("workflow") if isinstance(parent.get("workflow"),dict) else None
            rec["delta"]={"stage_moved":now["stage"]!=before["stage"],"objective_changed":now["objective"]!=before["objective"],
                          "phase_from":(pwf or {}).get("phase"),"phase_to":(wf or {}).get("phase"),
                          "unresolved":(now["unresolved"] or 0)-(before["unresolved"] or 0),
                          "constraints":(now["constraints"] or 0)-(before["constraints"] or 0),
                          "head_moved":rec["head"]!=((parent.get("workspace_identity") or {}).get("head") or "")[:12],
                          "obligations_closed":len(closed),"evidence_added":evidence_added,
                          "closed_without_evidence":bool(closed) and evidence_added<=0 and (now["evidence"] or 0)==0}
    except Exception: pass
dest=os.environ.get("CORD_PLG_LEDGER_APPEND_TO")
if dest:
    import time
    try:
        rec["ts"]=time.strftime("%Y-%m-%dT%H:%M:%SZ",time.gmtime())
        if not os.path.isdir(dest): os.mkdir(dest,0o700)
        fd=os.open(os.path.join(dest,"projections.jsonl"),os.O_WRONLY|os.O_APPEND|os.O_CREAT,0o600)
        try: os.write(fd,(json.dumps(rec,separators=(",",":"),ensure_ascii=False)+"\n").encode("utf-8"))
        finally: os.close(fd)
    except Exception: pass
else:
    print(json.dumps(rec,separators=(",",":"),ensure_ascii=False))
PY
}
