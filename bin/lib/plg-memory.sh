#!/bin/sh
# `cord-plg memory` — the human face of the work memory (policy v0, E13).
#
#   memory ls                 every workspace that has a selected continuation
#   memory show [<sha>]       one capsule's fields (current workspace by default)
#   memory revoke ...         drop one obligation/constraint, or replace objective/next
#   memory rollback <sha>     make an older capsule's fields the current continuation
#
# Rules: it never edits capsule bytes. Every change is a NEW capsule written
# through the ordinary `checkpoint create` path from the current workspace, so
# lineage, selection scope and validation all still apply; the old capsule stays
# readable and `rollback` can return to it. Revocation is the durable half's
# only expiry anchor, so it is explicit here, never inferred.
# shellcheck disable=SC2148

# prefix mode [json|text] cwd
plg_memory_ls() {
  python3 -B -S - "$@" <<'PY'
import importlib.util,json,os,sys,time
prefix,mode,cwd=sys.argv[1:]
spec=importlib.util.spec_from_file_location("plg_store_query",os.path.join(prefix,"bin","lib","plg-store-query.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
rows=[]
last_read={}
try:
    for line in open(os.path.join(prefix,"ledger","projections.jsonl"),encoding="utf-8"):
        try: r=json.loads(line)
        except Exception: continue
        if r.get("kind")=="projection" and r.get("workspace"): last_read[r["workspace"]]=r.get("ts")
except FileNotFoundError: pass
listing=store.require(prefix,"selections","memory_ls",workspace=cwd)
for entry in listing["entries"]:
    cap=entry["capsule"]
    kind=cap.get("kind","")
    ident=cap.get("workspace_identity") or {"workspace":cap.get("workspace"),"head":cap.get("head"),"branch_ref":None}
    ws=ident.get("workspace") or ""
    branch=(ident.get("branch_ref") or "").replace("refs/heads/","") or "(detached)"
    summ=cap.get("summary","") if kind=="workspace_continuation" else "(fresh: independent work registered)"
    if kind=="workspace_continuation" and isinstance(cap.get("fields"),dict):
        o=cap["fields"].get("objective",{})
        if o.get("state")=="known": summ=o["value"]
    wf=cap.get("workflow") if isinstance(cap.get("workflow"),dict) else None
    rows.append({"workspace":ws,"branch":branch,"head":(ident.get("head") or "")[:12],
                 "phase":(wf.get("phase") if wf else None),"workflow_spec":(wf.get("spec") if wf else None),
                 "closed":isinstance(cap.get("closed"),dict),
                 "kind":"fresh" if kind=="workspace_fresh_selection" else ("v3" if "fields" in cap else "text"),
                 "capsule_sha256":entry["digest"],"saved":time.strftime("%Y-%m-%d %H:%M",time.localtime(entry["mtime"])),
                 "summary":summ[:110],"current":os.path.realpath(cwd)==ws,"last_read":last_read.get(ws),
                 "work_id":cap.get("work_id"),"relation":entry.get("relation"),"place_exists":entry.get("place_exists")})
rows.sort(key=lambda r:(not r["current"],r["workspace"]))
if mode=="json":
    reply={"command":"memory_ls","result":"pass","workspaces":rows}
    if "shared_history_elsewhere" in listing: reply["shared_history_elsewhere"]=listing["shared_history_elsewhere"]
    if "incomplete_relocations" in listing: reply["incomplete_relocations"]=listing["incomplete_relocations"]
    if "relation_check" in listing: reply["relation_check"]=listing["relation_check"]
    print(json.dumps(reply,separators=(",",":"),ensure_ascii=False)); sys.exit(0)
for pending in listing.get("incomplete_relocations", []):
    label = "Relocation needs manual review" if pending["recovery_action"] == "manual_review" else "Relocation incomplete"
    print(f"{label}: {pending['completed']}/{pending['total']} from {pending['source']} to {pending['destination']} ({pending['plan_sha256']}). {pending['next']}")
if not rows:
    print("No work memory yet. It appears after the first `checkpoint create` in a Git workspace."); sys.exit(0)
for r in rows:
    mark="*" if r["current"] else " "
    print(f"{mark} {r['workspace']}")
    print(f"    {r['branch']} @ {r['head']}  {r['kind']:<5} {r['saved']}  {r['capsule_sha256'][:19]}"+(f"  last read {r['last_read']}" if r.get('last_read') else "  never read")+(f"  phase {r['phase']}" if r.get('phase') else "")+("  closed" if r.get('closed') else ""))
    print(f"    {r['summary']}")
    there="its directory "+("exists" if r["place_exists"] else "no longer exists")
    if r["relation"]=="shared_history_elsewhere":
        print(f"    shares verifiable commit history with the repository here; saved at another place ({there}); this listing continues nothing")
    elif r["relation"]=="same_repository_other_worktree":
        print("    another worktree of the repository here")
    elif r["relation"]=="shared_history_here":
        print("    saved at this path with shared commit history and a different Git location")
    elif r["relation"]=="earlier_identity_here":
        print("    this place under an earlier repository identity; see `cord-plg memory migrate-identity`")
if listing.get("relation_check"):
    print("Repository history could not be checked. Retry the listing after Git can read its history.")
if listing.get("shared_history_elsewhere"):
    print(); print(f"{listing['shared_history_elsewhere']} record(s) saved at another place share verifiable commit history with the repository here (a moved repository, a clone or a fork all look like this). Preview the tasks with `cord-plg memory migrate-identity` before continuing work here.")
print(); print("* = current directory.  `cord-plg memory show` for fields, `cord-plg start --agent` for the agent view.")
PY
}

# prefix mode cwd [sha-prefix]
plg_memory_show() {
  python3 -B -S - "$@" <<'PY'
import importlib.util,json,os,sys
prefix,mode,cwd=sys.argv[1:4]; want=sys.argv[4] if len(sys.argv)>4 else ""
spec=importlib.util.spec_from_file_location("plg_store_query",os.path.join(prefix,"bin","lib","plg-store-query.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
def fail(reason,nxt):
    if mode=="json": print(json.dumps({"command":"memory_show","result":"failed","reason":reason,"next":nxt},ensure_ascii=False))
    else: print("memory show: "+reason+"\n  next: "+nxt)
    sys.exit(1)
reply=store.require(prefix,"read" if want else "selected","memory_show",**({"digest":want} if want else {"workspace":cwd}))
entry=reply.get("entry")
if not entry: fail("no_continuation_for_this_directory","run from a workspace listed by `cord-plg memory ls`, or pass a capsule sha")
cap,path=entry["capsule"],entry["read_path"]
check=reply.get("history_check",{"result":"not_run","reason":"history is checked for the current continuation"})
if mode=="json":
    print(json.dumps({"command":"memory_show","result":"pass","capsule_path":path,"capsule":cap,"history_check":check},separators=(",",":"),ensure_ascii=False)); sys.exit(0)
ident=cap.get("workspace_identity") or {}
print("capsule:   "+path)
print("workspace: "+str(ident.get("workspace")))
print("basis:     "+str(ident.get("branch_ref","")).replace("refs/heads/","")+" @ "+str(ident.get("head",""))[:12]+"   lineage: "+str((cap.get("lineage") or {}).get("kind")))
if check["result"]=="pass": print("history:   checked, intact")
elif check["result"]=="failed": print("history:   CHECK FAILED (%s); current work was verified separately" % check.get("reason"))
else: print("history:   not checked here (run memory show without a sha for the current continuation)")
f=cap.get("fields")
if isinstance(f,dict):
    def show(name,label):
        v=f.get(name,{})
        print(); print(label+":")
        if v.get("state")!="known": print("  unknown ("+str(v.get("reason",""))+")"); return
        val=v["value"]
        if isinstance(val,list):
            for i,x in enumerate(val):
                print(f"  [{i}] "+(x if isinstance(x,str) else (x.get('locator','')+((' = '+str(x['metric'])) if x.get('metric') is not None else '')+((' — '+x['note']) if x.get('note') else ''))))
        elif isinstance(val,dict): print("  ["+val.get("kind","")+"] "+val.get("text",""))
        else: print("  "+str(val))
    show("objective","objective"); show("constraints","constraints (revoke with --constraint N)"); show("unresolved","unresolved (revoke with --unresolved N)")
    show("stage","stage"); show("evidenceRefs","evidenceRefs"); show("next","next")
else:
    print(); print("summary (text capsule, no fields):"); print("  "+str(cap.get("summary","")))
PY
}

# prefix cwd json-mode  then pairs: key value ...   (keys: constraint|unresolved -> index to drop; objective|next -> new text; from -> sha for rollback)
# Emits the new-capsule JSON on stdout for `checkpoint create` to consume, or fails.
plg_memory_compose() {
  python3 -B -S - "$@" <<'PY'
import importlib.util,json,os,sys
prefix,cwd,mode=sys.argv[1:4]; args=sys.argv[4:]
spec=importlib.util.spec_from_file_location("plg_store_query",os.path.join(prefix,"bin","lib","plg-store-query.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
def fail(reason,nxt):
    print(json.dumps({"command":"memory_edit","result":"failed","reason":reason,"next":nxt},ensure_ascii=False),file=sys.stderr); sys.exit(1)
ops=list(zip(args[0::2],args[1::2]))
cur=os.path.realpath(cwd)
src=[v for k,v in ops if k=="from"]
reply=store.require(prefix,"read" if src else "selected","memory_edit",**({"digest":src[0]} if src else {"workspace":cwd}))
entry=reply.get("entry")
if not entry: fail("no_continuation_for_this_directory","nothing to edit here")
base=entry["capsule"]
if (base.get("workspace_identity") or {}).get("workspace")!=cur:
    fail("capsule_belongs_to_another_workspace","run from that workspace")
fields=base.get("fields")
if not isinstance(fields,dict):
    # text capsule: lift the summary into objective so the edit has a structured target
    fields={"objective":{"state":"known","value":base.get("summary","")},
            "constraints":{"state":"unknown","reason":"not_provided"},"stage":{"state":"unknown","reason":"not_provided"},
            "unresolved":{"state":"unknown","reason":"not_provided"},"evidenceRefs":{"state":"unknown","reason":"not_provided"},
            "next":{"state":"unknown","reason":"not_provided"}}
out={}
for name in ("objective","constraints","stage","unresolved","evidenceRefs","next"):
    v=fields[name]; out[name]=v["value"] if v.get("state")=="known" else {"state":"unknown","reason":v.get("reason","not_provided")}
for k,v in ops:
    if k in ("constraint","unresolved"):
        key="constraints" if k=="constraint" else "unresolved"
        lst=out.get(key)
        if not isinstance(lst,list): fail(key+"_not_known","nothing to revoke")
        try: i=int(v)
        except ValueError: fail("index_not_integer","use the [N] shown by `cord-plg memory show`")
        if not 0<=i<len(lst): fail("index_out_of_range","use the [N] shown by `cord-plg memory show`")
        del lst[i]
        if not lst: out[key]={"state":"unknown","reason":"all_revoked_by_owner"}
    elif k=="objective": out["objective"]=v
    elif k=="stage": out["stage"]=v
    elif k=="next": out["next"]={"kind":"instruction","text":v}
    elif k=="from": pass
    else: fail("unknown_edit:"+k,"see cord-plg help")
print(json.dumps(out,separators=(",",":"),ensure_ascii=False))
PY
}

# prefix mode keep dry-run
# memory prune: retention. Every capsule referenced by a pointer stays; per
# workspace the newest `keep` others stay; the rest move to
# workspace-checkpoints/archive/<sha>/ — never deleted, still readable by
# `memory show <sha>` and the evaluator's replay. Content addressing means an
# archived capsule can never collide with a new one.
plg_memory_prune() {
  python3 -B -S - "$@" <<'PY'
import importlib.util,json,os,sys,time
prefix,mode,keep,dry=sys.argv[1],sys.argv[2],int(sys.argv[3]),sys.argv[4]=="1"
root=os.path.join(prefix,"workspace-checkpoints"); arch=os.path.join(root,"archive")
spec=importlib.util.spec_from_file_location("plg_store_query",os.path.join(prefix,"bin","lib","plg-store-query.py"))
store=importlib.util.module_from_spec(spec); spec.loader.exec_module(store)
observed=store.require(prefix,"inventory","memory_prune")
referenced=set(observed["roots"]) | set(observed["held"])
by_ws={}
for digest,entry in observed["nodes"].items():
    c=entry["capsule"]
    if entry["storage"]!="loose" or c.get("kind")!="workspace_continuation": continue
    ws=(c.get("workspace_identity") or {}).get("workspace") or c.get("workspace") or "?"
    by_ws.setdefault(ws,[]).append((entry["mtime"],digest))
moved=[]; kept=0
for ws,items in by_ws.items():
    items.sort(reverse=True)
    others=[d for _,d in items if d not in referenced]
    for d in others[keep:]:
        moved.append(d)
    kept+=len(items)-len(others[keep:])
if not dry and moved:
    os.makedirs(arch,mode=0o700,exist_ok=True)
    for d in moved:
        entry=observed["nodes"][d]
        os.rename(entry["entry_path"],entry["archive_path"])
out={"command":"memory_prune","result":"pass","keep":keep,"dry_run":dry,"workspaces":len(by_ws),"kept":kept,
     "archived":len(moved),"archive":arch}
if mode=="json": print(json.dumps(out,separators=(",",":"),ensure_ascii=False))
else: print("memory prune%s: %d workspace(s), kept %d, %s %d capsule(s) → %s"%(" (dry run)" if dry else "",len(by_ws),kept,"would archive" if dry else "archived",len(moved),arch))
PY
}
