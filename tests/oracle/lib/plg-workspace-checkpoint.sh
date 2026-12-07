#!/bin/sh
# Prefix-local, content-addressed continuation for ordinary coding work.
# It owns navigation only: never Binding, CallId, Ledger, Receipt, or effects.
# shellcheck disable=SC2148

plg_workspace_checkpoint_op() {
  python3 -S - "$@" <<'PY'
import hashlib,json,os,re,stat,subprocess,sys,tempfile

SCHEMA_V1="cord-plg-workspace-checkpoint/v1"
SCHEMA_V2="cord-plg-workspace-checkpoint/v2"
SCHEMA_V3="cord-plg-workspace-checkpoint/v3"
POINTER_SCHEMA="cord-plg-workspace-checkpoint-pointer/v1"

def fail(reason):
    print(reason,file=sys.stderr); raise SystemExit(2)

def no_dup(pairs):
    out={}
    for k,v in pairs:
        if k in out: fail("duplicate_json_key")
        out[k]=v
    return out

def sha(raw): return "sha256:"+hashlib.sha256(raw).hexdigest()

def sha_file(path):
    h=hashlib.sha256()
    with open(path,"rb") as f:
        for chunk in iter(lambda:f.read(1024*1024),b""): h.update(chunk)
    return h.hexdigest()

def strict_dir(path, mode=None):
    try: st=os.lstat(path)
    except OSError: fail("directory_unavailable")
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode): fail("directory_untrusted")
    if mode is not None and stat.S_IMODE(st.st_mode)!=mode: fail("directory_mode")
    return os.path.realpath(path)

def strict_file(path, mode=None):
    try: st=os.lstat(path)
    except OSError: fail("file_unavailable")
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode): fail("file_untrusted")
    if mode is not None and stat.S_IMODE(st.st_mode)!=mode: fail("file_mode")
    if os.path.realpath(path)!=os.path.abspath(path): fail("file_not_canonical")
    return st

def git(workspace,*args):
    try: return subprocess.check_output(["git","-C",workspace,*args],stderr=subprocess.DEVNULL)
    except (OSError,subprocess.CalledProcessError): fail("git_unavailable")

# ── basis providers ─────────────────────────────────────────────────────────
# A basis is what a continuation's code-bound half answers to. Every provider
# fills the same seven identity keys so scope, lineage, drift and expiry stay
# provider-agnostic:
#   repository_common_dir / repository_fingerprint / workspace / worktree_git_dir
#       = stable scope (what this memory belongs to)
#   branch_ref = the line inside that scope   head = the committed version
#   dirty_fingerprint = the uncommitted state
# Which provider answers is decided by the registry (plg-basis.py); the providers
# live in bin/lib/providers/<name>.py. This file only keeps the names its callers
# use and the memo: one runtime process serves one command, so identity facts are
# computed once per workspace.
_FACTS_MEMO={}
_GIT_PATHS={}
_BASIS_HELPERS=None
def _basis():
    global _BASIS_HELPERS
    if _BASIS_HELPERS is None:
        reg=os.path.join(os.path.realpath(prefix),"bin","lib","plg-basis.py")
        strict_file(reg)
        ns={"__name__":"cord_plg_basis"}
        exec(compile(open(reg,"rb").read(),reg,"exec"),ns)
        ns["load_providers"](prefix,{"fail":fail,"sha":sha,"sha_file":sha_file,"strict_dir":strict_dir,"strict_file":strict_file,
                                                  "git":git,"git_optional":git_optional,"no_dup":no_dup,"_GIT_PATHS":_GIT_PATHS})
        _BASIS_HELPERS=ns
    return _BASIS_HELPERS

def basis_provider(workspace):
    return _basis()["provider_for"](workspace)["NAME"]

def basis_provider_names():
    return _basis()["provider_names"]()

def facts(workspace):
    workspace=strict_dir(workspace)
    key=os.path.realpath(workspace)
    if key in _FACTS_MEMO: return dict(_FACTS_MEMO[key])
    f=_basis()["provider_for"](workspace)["facts"](workspace)
    _FACTS_MEMO[key]=dict(f)
    return f

def git_optional(workspace,*args):
    try: return subprocess.check_output(["git","-C",workspace,*args],stderr=subprocess.DEVNULL).decode().strip()
    except subprocess.CalledProcessError: return None

# ── touched files: the code this continuation actually rests on ──────────────
# Computed by the tool, never declared by the agent; the provider decides how.
def touched_files(workspace, parent_head):
    return _basis()["provider_for"](workspace)["touched"](workspace, parent_head)

PROVENANCE_VALUES=("derived","declared","inherited")
def valid_provenance(v):
    # provenance: {field: derived|declared|inherited} over the five fields only
    return isinstance(v,dict) and v and set(v)<=set(FIELD_NAMES) and all(x in PROVENANCE_VALUES for x in v.values())

def valid_closed(v):
    # closed: the work this capsule describes is finished. {"head": <basis head at close>, "carry_over": bool}
    return isinstance(v,dict) and set(v)=={"head","carry_over"} and isinstance(v["head"],str) and isinstance(v["carry_over"],bool)

def valid_touched_files(v):
    if not isinstance(v,list) or len(v)>4096: return False
    seen=set()
    for e in v:
        if not isinstance(e,dict) or set(e)!={"path","sha256"}: return False
        if not isinstance(e["path"],str) or not e["path"] or e["path"].startswith("/") or ".." in e["path"].split("/") or e["path"] in seen: return False
        if e["sha256"] is not None and not valid_digest(e["sha256"]): return False
        seen.add(e["path"])
    return True

def ensure_private_dir(path):
    try: os.mkdir(path,0o700)
    except FileExistsError: pass
    strict_dir(path,0o700)

def write_exclusive(path,raw,mode=0o600):
    flags=os.O_WRONLY|os.O_CREAT|os.O_EXCL
    if hasattr(os,"O_NOFOLLOW"): flags|=os.O_NOFOLLOW
    fd=os.open(path,flags,mode)
    try:
        view=memoryview(raw); sent=0
        while sent<len(view):
            n=os.write(fd,view[sent:])
            if n<=0: fail("partial_write")
            sent+=n
        os.fsync(fd)
    finally: os.close(fd)

def load_exact(path):
    strict_file(path,0o600)
    raw=open(path,"rb").read()
    try: obj=json.loads(raw.decode("utf-8"),object_pairs_hook=no_dup)
    except (UnicodeDecodeError,json.JSONDecodeError): fail("json_invalid")
    if not isinstance(obj,dict): fail("json_invalid")
    return obj,raw

def create(prefix,workspace,summary_path,out_path):
    prefix=os.path.realpath(prefix); strict_dir(prefix)
    current=facts(workspace)
    try: summary_raw=open(summary_path,"rb").read()
    except OSError: fail("summary_unavailable")
    # Cord-composed requests (merge, close, auto-save) carry the inherited state and
    # are bounded by the per-field limits; only agent input is held to 8192 bytes.
    if len(summary_raw)>(262144 if os.environ.get("CORD_PLG_COMPOSED_SAVE")=="1" else 8192): fail("summary_too_large")
    try: text=summary_raw.decode("utf-8")
    except UnicodeDecodeError: fail("summary_invalid_utf8")
    fields=None
    stripped=text.strip()
    if stripped.startswith("{"):
        # Structured continuation (v3): five bounded fields, each known/unknown.
        try: fobj=json.loads(stripped,object_pairs_hook=no_dup)
        except json.JSONDecodeError: fail("fields_json_invalid")
        fields,summary=parse_fields(fobj)
    else:
        summary=" ".join(text.split())
    if not summary: summary="Continue the user's coding work from the verified workspace and Git state."
    lineage={"kind":"independent","parent_capsule_sha256":None,"parent_head":None}
    active=os.path.join(prefix,"workspace-checkpoints","active.json")
    if os.path.isfile(active):
        parent,praw=load_exact(active)
        if set(parent)!={"schema_version","capsule_path","capsule_sha256"} or parent.get("schema_version")!=POINTER_SCHEMA: fail("pointer_invalid")
        pobj,raw=load_exact(parent.get("capsule_path", ""))
        if sha(raw)!=parent.get("capsule_sha256"): fail("capsule_digest_mismatch")
        if pobj.get("schema_version")=="cord-plg-workspace-fresh-selection/v1":
            advance_fresh_selection_for_checkpoint(pobj,os.path.join(prefix,"workspace-checkpoints"),current)
            pobj=None
        if pobj is None:
            pass
        else:
            validate_capsule(pobj,os.path.join(prefix,"workspace-checkpoints"))
            parent_identity=legacy_identity(pobj) if pobj.get("schema_version")==SCHEMA_V1 else pobj["workspace_identity"]
            same_parent=(parent_identity["workspace"]==current["workspace"] if pobj.get("schema_version")==SCHEMA_V1 else stable_identity(parent_identity)==stable_identity(current))
            if same_parent:
                lineage={"kind":"resume","parent_capsule_sha256":parent["capsule_sha256"],"parent_head":parent_identity["head"]}
            else: fail("checkpoint_lineage_ambiguous")
    capsule={"schema_version":SCHEMA_V2,"kind":"workspace_continuation","workspace_identity":identity_fields(current),"lineage":lineage,"summary":summary,"instruction_trust":"untrusted_navigation","binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run"}
    if fields is not None:
        capsule["schema_version"]=SCHEMA_V3; capsule["fields"]=fields; capsule["basis_provider"]=basis_provider(current["workspace"])
    raw=(json.dumps(capsule,sort_keys=True,separators=(",",":"),ensure_ascii=False)+"\n").encode()
    digest=sha(raw)
    root=os.path.join(prefix,"workspace-checkpoints"); ensure_private_dir(root)
    entry=os.path.join(root,digest[7:]); ensure_private_dir(entry)
    cap=os.path.join(entry,"capsule.json")
    if os.path.lexists(cap):
        _,existing=load_exact(cap)
        if existing!=raw: fail("capsule_conflict")
    else: write_exclusive(cap,raw)
    pointer={"schema_version":POINTER_SCHEMA,"capsule_path":cap,"capsule_sha256":digest}
    pointer_raw=(json.dumps(pointer,sort_keys=True,separators=(",",":"))+"\n").encode()
    active=os.path.join(root,"active.json")
    fd,tmp=tempfile.mkstemp(prefix=".active.",dir=root); os.close(fd)
    os.unlink(tmp); write_exclusive(tmp,pointer_raw)
    os.replace(tmp,active); os.chmod(active,0o600)
    dfd=os.open(root,os.O_RDONLY); os.fsync(dfd); os.close(dfd)
    result={"capsule_path":cap,"capsule_sha256":digest,"workspace":current["workspace"],"summary":summary}
    open(out_path,"w",encoding="utf-8").write(json.dumps(result,separators=(",",":"),ensure_ascii=False)+"\n")

FIELD_NAMES=("objective","constraints","stage","unresolved","evidenceRefs","next")
LIST_FIELDS={"constraints","unresolved"}
DIGEST=re.compile(r"^sha256:[a-f0-9]{64}$")

def bounded(name,value):
    """Normalise one field to {state:known,value} | {state:unknown,reason}. Never invents a value."""
    if value is None: return {"state":"unknown","reason":"not_provided"}
    if isinstance(value,dict) and value.get("state")=="unknown":
        r=value.get("reason")
        if not isinstance(r,str) or not r.strip(): fail("field_unknown_needs_reason:"+name)
        return {"state":"unknown","reason":" ".join(r.split())[:200]}
    if isinstance(value,dict) and value.get("state")=="known": value=value.get("value")
    if name in LIST_FIELDS:
        if not isinstance(value,list) or not all(isinstance(x,str) and x.strip() for x in value): fail("field_invalid:"+name)
        return {"state":"known","value":[" ".join(x.split())[:500] for x in value][:32]}
    if name in ("objective","stage"):
        if not isinstance(value,str) or not value.strip(): fail("field_invalid:"+name)
        return {"state":"known","value":" ".join(value.split())[:1000]}
    if name=="evidenceRefs":
        if not isinstance(value,list): fail("field_invalid:"+name)
        out=[]
        for ref in value[:32]:
            if not isinstance(ref,dict) or not isinstance(ref.get("locator"),str) or not ref["locator"].strip(): fail("field_invalid:evidenceRefs")
            item={"locator":ref["locator"].strip()[:500]}
            if ref.get("sha256") is not None:
                if not isinstance(ref["sha256"],str) or not DIGEST.match(ref["sha256"]): fail("field_invalid:evidenceRefs.sha256")
                item["sha256"]=ref["sha256"]
            if isinstance(ref.get("note"),str) and ref["note"].strip(): item["note"]=" ".join(ref["note"].split())[:300]
            if ref.get("metric") is not None:
                # Loop v0: a score is evidence with a number. Finite numbers only; bool is not a number.
                m=ref["metric"]
                if isinstance(m,bool) or not isinstance(m,(int,float)) or m!=m or m in (float("inf"),float("-inf")): fail("field_invalid:evidenceRefs.metric")
                item["metric"]=m
            out.append(item)
        return {"state":"known","value":out}
    if name=="next":
        if isinstance(value,str): value={"kind":"instruction","text":value}
        if not isinstance(value,dict) or value.get("kind") not in ("instruction","human_action") or not isinstance(value.get("text"),str) or not value["text"].strip(): fail("field_invalid:next")
        return {"state":"known","value":{"kind":value["kind"],"text":" ".join(value["text"].split())[:1000]}}
    fail("field_invalid:"+name)

def parse_fields(obj):
    if not isinstance(obj,dict): fail("fields_json_invalid")
    unknown_keys=set(obj)-set(FIELD_NAMES)-{"summary","phase","carry_over","closed","workflow_spec","provenance"}
    if unknown_keys: fail("fields_unknown_key:"+",".join(sorted(unknown_keys)))
    fields={name:bounded(name,obj.get(name)) for name in FIELD_NAMES}
    summary=obj.get("summary")
    if summary is not None and not isinstance(summary,str): fail("fields_json_invalid")
    summary=" ".join(summary.split()) if summary else ""
    if not summary:
        parts=[]
        if fields["objective"]["state"]=="known": parts.append("Objective: "+fields["objective"]["value"])
        if fields["next"]["state"]=="known": parts.append("Next: "+fields["next"]["value"]["text"])
        summary=" ".join(parts) or "Structured continuation; see fields."
    return fields,summary[:2048]

def valid_fields(fields):
    if not isinstance(fields,dict) or set(fields)!=set(FIELD_NAMES): return False
    try:
        for name in FIELD_NAMES:
            v=fields[name]
            if not isinstance(v,dict) or v.get("state") not in ("known","unknown"): return False
            if v["state"]=="unknown":
                if set(v)!={"state","reason"} or not isinstance(v["reason"],str): return False
            else:
                if set(v)!={"state","value"}: return False
                bounded(name,v["value"])
    except SystemExit: return False
    return True

def identity_fields(f):
    return {k:f[k] for k in ("repository_common_dir","repository_fingerprint","workspace","worktree_git_dir","branch_ref","head","dirty_fingerprint")}

def legacy_identity(obj):
    return {"workspace":obj.get("workspace"),"head":obj.get("head"),"dirty_fingerprint":obj.get("dirty_fingerprint")}

def stable_identity(identity):
    return {k:identity[k] for k in ("repository_common_dir","repository_fingerprint","workspace","worktree_git_dir")}

def valid_digest(value):
    return isinstance(value,str) and len(value)==71 and value.startswith("sha256:") and all(c in "0123456789abcdef" for c in value[7:])

def capsule_read_path(root, authority_path, digest, invalid_reason="capsule_locator_invalid"):
    try:
        return resolve_capsule_read_path(root,authority_path,digest,invalid_reason)
    except CapsuleReadError as error:
        fail(error.reason)

def pointer_target_read_path(root, authority_path, digest):
    if isinstance(authority_path,str) and authority_path.startswith(root+os.sep) and authority_path.endswith(os.sep+"selection.json"):
        try:
            _capsule_read_contained_file(root,authority_path)
            return authority_path
        except CapsuleReadError as error:
            fail(error.reason)
    return capsule_read_path(root,authority_path,digest,"pointer_invalid")

def valid_identity(identity, legacy=False):
    keys={"workspace","head","dirty_fingerprint"} if legacy else {"repository_common_dir","repository_fingerprint","workspace","worktree_git_dir","branch_ref","head","dirty_fingerprint"}
    if set(identity)!=keys: return False
    if not all(isinstance(identity[k],str) and identity[k] for k in keys-{"branch_ref","dirty_fingerprint"}): return False
    if not valid_digest(identity["dirty_fingerprint"]): return False
    if not legacy and not valid_digest(identity["repository_fingerprint"]): return False
    if not legacy and not (identity["branch_ref"] is None or isinstance(identity["branch_ref"],str)): return False
    return len(identity["head"])==40 and all(c in "0123456789abcdef" for c in identity["head"])

def valid_lineage(lineage):
    if not isinstance(lineage,dict) or set(lineage)!={"kind","parent_capsule_sha256","parent_head"}: return False
    if lineage["kind"]=="independent": return lineage["parent_capsule_sha256"] is None and lineage["parent_head"] is None
    return lineage["kind"]=="resume" and valid_digest(lineage["parent_capsule_sha256"]) and isinstance(lineage["parent_head"],str) and len(lineage["parent_head"])==40 and all(c in "0123456789abcdef" for c in lineage["parent_head"])

def validate_lineage_parent(root, lineage):
    if lineage["kind"]=="independent": return
    cap=os.path.join(root,lineage["parent_capsule_sha256"][7:],"capsule.json")
    physical=capsule_read_path(root,cap,lineage["parent_capsule_sha256"])
    pobj,raw=load_exact(physical)
    if sha(raw)!=lineage["parent_capsule_sha256"]: fail("parent_capsule_digest_mismatch")
    # The parent's own shape, not its ancestors: current work depends on this
    # edge. Older history is not assumed intact; its state is unknown until
    # `memory show` walks it. Walking every ancestor here made each save
    # O(history) and recursed past Python's limit on long histories.
    identity=validate_capsule(pobj)
    if identity["head"]!=lineage["parent_head"]: fail("parent_head_mismatch")

def validate_capsule(obj, root=None):
    v1={"schema_version","kind","workspace","head","dirty_fingerprint","summary","instruction_trust","binding","call_id","receipt","native_effect"}
    v2={"schema_version","kind","workspace_identity","lineage","summary","instruction_trust","binding","call_id","receipt","native_effect"}
    v3=v2|{"fields"}; v3b=v3|{"basis_provider"}; v3c=v3b|{"touched_files"}
    v3w=(v3b|{"workflow"}); v3cw=v3c|{"workflow"}
    v3all={frozenset(k) for k in (v3,v3b,v3c,v3w,v3cw)}; v3all|={k|{"closed"} for k in list(v3all)}
    # v3.1 (S2): optional provenance — who said each field. Absent = everything declared (older capsules).
    v3all|={k|{"provenance"} for k in list(v3all)}
    sv=obj.get("schema_version")
    if obj.get("kind")!="workspace_continuation" or sv not in (SCHEMA_V1,SCHEMA_V2,SCHEMA_V3) or (sv==SCHEMA_V1 and set(obj)!=v1) or (sv==SCHEMA_V2 and set(obj)!=v2) or (sv==SCHEMA_V3 and frozenset(obj) not in v3all): fail("capsule_schema")
    if sv==SCHEMA_V3 and "closed" in obj and not valid_closed(obj["closed"]): fail("capsule_schema")
    if sv==SCHEMA_V3 and "provenance" in obj and not valid_provenance(obj["provenance"]): fail("capsule_schema")
    if sv==SCHEMA_V3 and "touched_files" in obj and not valid_touched_files(obj["touched_files"]): fail("capsule_schema")
    if sv==SCHEMA_V3 and "workflow" in obj and not valid_workflow(obj["workflow"]): fail("capsule_schema")
    if sv==SCHEMA_V3 and not valid_fields(obj.get("fields")): fail("capsule_fields_invalid")
    if sv==SCHEMA_V3 and "basis_provider" in obj and obj["basis_provider"] not in basis_provider_names(): fail("capsule_basis_invalid")
    if any(obj.get(k)!="not_run" for k in ("binding","call_id","receipt","native_effect")): fail("capsule_claims_core_truth")
    identity=legacy_identity(obj) if obj.get("schema_version")==SCHEMA_V1 else obj.get("workspace_identity")
    if not isinstance(identity,dict) or not valid_identity(identity,obj.get("schema_version")==SCHEMA_V1): fail("capsule_identity_invalid")
    if obj.get("schema_version") in (SCHEMA_V2,SCHEMA_V3):
        if not valid_lineage(obj.get("lineage")): fail("capsule_lineage_invalid")
        if root is not None: validate_lineage_parent(root,obj["lineage"])
    return identity

def read_active(root):
    pointer,_=load_exact(os.path.join(root,"active.json"))
    if set(pointer)!={"schema_version","capsule_path","capsule_sha256"} or pointer.get("schema_version")!=POINTER_SCHEMA: fail("pointer_invalid")
    cap=pointer.get("capsule_path"); digest=pointer.get("capsule_sha256")
    if not isinstance(cap,str) or not cap.startswith(root+os.sep) or not valid_digest(digest): fail("pointer_invalid")
    physical=pointer_target_read_path(root,cap,digest)
    obj,raw=load_exact(physical)
    if sha(raw)!=digest: fail("capsule_digest_mismatch")
    return pointer,obj

def validate_fresh_selection(obj, root):
    keys={"schema_version","kind","workspace_identity","retained_checkpoint","selection_trust","binding","call_id","receipt","native_effect"}
    if set(obj)!=keys or obj.get("schema_version")!="cord-plg-workspace-fresh-selection/v1" or obj.get("kind")!="workspace_fresh_selection" or obj.get("selection_trust")!="explicit_cli_flag": fail("fresh_selection_schema")
    if any(obj.get(k)!="not_run" for k in ("binding","call_id","receipt","native_effect")): fail("fresh_selection_claims_core_truth")
    identity=obj.get("workspace_identity"); retained=obj.get("retained_checkpoint")
    if not valid_identity(identity): fail("fresh_selection_workspace_drift")
    if not isinstance(retained,dict) or set(retained)!={"capsule_path","capsule_sha256"} or not isinstance(retained.get("capsule_path"),str) or not retained["capsule_path"].startswith(root+os.sep) or not valid_digest(retained.get("capsule_sha256")): fail("fresh_selection_schema")
    physical=capsule_read_path(root,retained["capsule_path"],retained["capsule_sha256"],"fresh_selection_schema")
    retained_obj,raw=load_exact(physical)
    if sha(raw)!=retained["capsule_sha256"]: fail("retained_checkpoint_digest_mismatch")
    validate_capsule(retained_obj,root)
    return identity,_verified_read_locator(retained,physical)

def validate_saved_fresh_selection(obj, root):
    identity,retained=validate_fresh_selection(obj,root)
    workspace=identity["workspace"]
    if os.path.realpath(workspace)!=os.path.abspath(workspace) or not os.path.isdir(workspace): fail("fresh_selection_workspace_drift")
    if identity!=identity_fields(facts(workspace)): fail("fresh_selection_workspace_drift")
    return identity,retained

def fresh_selection(obj, root, current):
    identity,retained=validate_fresh_selection(obj,root)
    if identity!=identity_fields(current): fail("fresh_selection_workspace_drift")
    return retained

def basis_is_ancestor(workspace, ancestor, descendant):
    """Provider-aware 'has the basis only moved forward?'."""
    return _basis()["provider_for"](workspace)["is_ancestor"](workspace, ancestor, descendant)

def basis_lost(expected, actual):
    """H1, the one law behind the drift gate: the world must be the same, and
    nothing the saved basis contained may be missing from the current one. A
    ref name never decides; the provider says whether the content is still
    there (git: ancestor or every blob the saved line left; dataset: equality)."""
    if stable_identity(expected)!=stable_identity(actual): return "workspace_identity_drift"
    if expected["head"]!=actual["head"] and not basis_is_ancestor(actual["workspace"],expected["head"],actual["head"]): return "workspace_head_drift"
    return None

def basis_moved(expected, actual):
    """What moved when nothing was lost — descriptive only; None when identical."""
    if all(expected.get(k)==actual.get(k) for k in ("head","dirty_fingerprint","branch_ref")): return None
    reason="workspace_head_drift" if expected["head"]!=actual["head"] else "workspace_dirty_drift" if expected["dirty_fingerprint"]!=actual["dirty_fingerprint"] else "workspace_branch_drift"
    m={"reason":reason,"saved_head":str(expected.get("head",""))[:12],"current_head":str(actual.get("head",""))[:12],"forward":True}
    if expected.get("branch_ref")!=actual.get("branch_ref"): m["saved_line"]=expected.get("branch_ref"); m["current_line"]=actual.get("branch_ref")
    return m

def advance_fresh_selection_for_checkpoint(obj, root, current):
    identity,retained=validate_fresh_selection(obj,root)
    if basis_lost(identity,current): fail("fresh_selection_workspace_drift")
    return retained

def publish_fresh_selection(root, current, retained):
    selection={"schema_version":"cord-plg-workspace-fresh-selection/v1","kind":"workspace_fresh_selection","workspace_identity":identity_fields(current),"retained_checkpoint":retained,"selection_trust":"explicit_cli_flag","binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run"}
    raw=(json.dumps(selection,sort_keys=True,separators=(",",":"),ensure_ascii=False)+"\n").encode(); digest=sha(raw); entry=os.path.join(root,digest[7:]); ensure_private_dir(entry); path=os.path.join(entry,"selection.json")
    if os.path.lexists(path):
        _,old=load_exact(path)
        if old!=raw: fail("fresh_selection_conflict")
    else: write_exclusive(path,raw)
    pointer_raw=(json.dumps({"schema_version":POINTER_SCHEMA,"capsule_path":path,"capsule_sha256":digest},sort_keys=True,separators=(",",":"))+"\n").encode()
    fd,tmp=tempfile.mkstemp(prefix=".active.",dir=root); os.close(fd); os.unlink(tmp); write_exclusive(tmp,pointer_raw); os.replace(tmp,os.path.join(root,"active.json")); os.chmod(os.path.join(root,"active.json"),0o600); fd=os.open(root,os.O_RDONLY); os.fsync(fd); os.close(fd)
    return selection

def fresh_publish(prefix, workspace, out_path):
    prefix=os.path.realpath(prefix); strict_dir(prefix); root=os.path.join(prefix,"workspace-checkpoints")
    strict_dir(root,0o700); current=facts(workspace); pointer,obj=read_active(root)
    if obj.get("schema_version")=="cord-plg-workspace-fresh-selection/v1":
        identity,retained=validate_saved_fresh_selection(obj,root)
        if identity!=identity_fields(current): publish_fresh_selection(root,current,retained)
    else:
        validate_capsule(obj,root)
        retained={"capsule_path":pointer["capsule_path"],"capsule_sha256":pointer["capsule_sha256"]}
        publish_fresh_selection(root,current,retained)
    result={"workspace":current["workspace"],"retained_checkpoint":retained}
    open(out_path,"w",encoding="utf-8").write(json.dumps(result,separators=(",",":"))+"\n")

def fresh_inspect(prefix, workspace, out_path):
    prefix=os.path.realpath(prefix); strict_dir(prefix); root=os.path.join(prefix,"workspace-checkpoints"); strict_dir(root,0o700)
    current=facts(workspace); _,obj=read_active(root); retained=fresh_selection(obj,root,current)
    open(out_path,"w",encoding="utf-8").write(json.dumps({"workspace":current["workspace"],"retained_checkpoint":retained},separators=(",",":"))+"\n")

def fresh_active(prefix):
    prefix=os.path.realpath(prefix); strict_dir(prefix); root=os.path.join(prefix,"workspace-checkpoints"); strict_dir(root,0o700)
    _,obj=read_active(root)
    if obj.get("schema_version")!="cord-plg-workspace-fresh-selection/v1": raise SystemExit(1)

def identity_drift_reason(expected, actual):
    if stable_identity(expected)!=stable_identity(actual): return "workspace_identity_drift"
    if expected["branch_ref"]!=actual["branch_ref"]: return "workspace_branch_drift"
    if expected["head"]!=actual["head"]: return "workspace_head_drift"
    if expected["dirty_fingerprint"]!=actual["dirty_fingerprint"]: return "workspace_dirty_drift"
    return None

def inspect(prefix,current_workspace,out_path):
    prefix=os.path.realpath(prefix); strict_dir(prefix)
    root=os.path.join(prefix,"workspace-checkpoints")
    if not os.path.exists(root): fail("workspace_active_absent")
    strict_dir(root,0o700)
    active=os.path.join(root,"active.json")
    if not os.path.exists(active): fail("workspace_active_absent")
    pointer,_=load_exact(active)
    if set(pointer)!={"schema_version","capsule_path","capsule_sha256"} or pointer.get("schema_version")!=POINTER_SCHEMA: fail("pointer_invalid")
    cap=pointer.get("capsule_path"); digest=pointer.get("capsule_sha256")
    if not isinstance(cap,str) or not cap.startswith(root+os.sep): fail("pointer_path")
    physical=pointer_target_read_path(root,cap,digest)
    obj,raw=load_exact(physical)
    if sha(raw)!=digest: fail("capsule_digest_mismatch")
    identity=validate_capsule(obj,root)
    saved_workspace=identity.get("workspace")
    if not os.path.isdir(saved_workspace or ""): fail("checkpoint_workspace_missing")
    saved=facts(saved_workspace)
    if obj.get("schema_version")==SCHEMA_V1:
        if identity!=legacy_identity(saved): fail("workspace_drift")
        current=facts(current_workspace)
        if current["workspace"]!=saved["workspace"]: fail("legacy_checkpoint_requires_explicit_fresh")
        assurance="legacy_path_bound"
    else:
        reason=basis_lost(identity,saved)
        if reason: fail(reason)
        current=facts(current_workspace)
        if stable_identity(current)!=stable_identity(identity): fail("checkpoint_workspace_mismatch")
        reason=basis_lost(identity,current)
        if reason: fail(reason)
        assurance="verified_git_identity"
    result=dict(obj); result.update({"capsule_path":cap,"capsule_sha256":digest,"workspace":current["workspace"],"identity_assurance":assurance})
    open(out_path,"w",encoding="utf-8").write(json.dumps(result,separators=(",",":"),ensure_ascii=False)+"\n")

def pointer(prefix):
    prefix=os.path.realpath(prefix); strict_dir(prefix)
    root=os.path.join(prefix,"workspace-checkpoints")
    if not os.path.exists(root): fail("workspace_active_absent")
    strict_dir(root,0o700)
    active=os.path.join(root,"active.json")
    if not os.path.exists(active): fail("workspace_active_absent")
    obj,_=load_exact(active)
    if set(obj)!={"schema_version","capsule_path","capsule_sha256"} or obj.get("schema_version")!=POINTER_SCHEMA: fail("pointer_invalid")
    cap=obj.get("capsule_path"); digest=obj.get("capsule_sha256")
    if not isinstance(cap,str) or not cap.startswith(root+os.sep): fail("pointer_path")
    if not isinstance(digest,str) or len(digest)!=71 or not digest.startswith("sha256:"): fail("pointer_digest")
    physical=pointer_target_read_path(root,cap,digest)
    _,raw=load_exact(physical)
    if sha(raw)!=digest: fail("capsule_digest_mismatch")
    print(json.dumps(obj,separators=(",",":")))

try:
    mode,prefix=sys.argv[1:3]
    store_runtime=os.path.join(os.path.realpath(prefix),"bin","lib","plg-workspace-selection-store.py")
    strict_file(store_runtime)
    with open(store_runtime,"rb") as store_handle:
        exec(compile(store_handle.read(),store_runtime,"exec"),globals())
    scope_runtime=os.path.join(os.path.realpath(prefix),"bin","lib","plg-workspace-selection-scope.py")
    strict_file(scope_runtime)
    with open(scope_runtime,"rb") as scope_handle:
        exec(compile(scope_handle.read(),scope_runtime,"exec"),globals())
    workflow_runtime=os.path.join(os.path.realpath(prefix),"bin","lib","plg-workflow.py")
    strict_file(workflow_runtime)
    with open(workflow_runtime,"rb") as workflow_handle:
        exec(compile(workflow_handle.read(),workflow_runtime,"exec"),globals())
    if mode=="resolve" and len(sys.argv)==5:
        # start: the four read-side questions in one process (one facts()).
        # Each op keeps its own exit code, stderr reason and output file, exactly
        # as if it had run alone; the shell reads the bundle instead of spawning.
        import contextlib,io
        workspace,outdir=sys.argv[3],sys.argv[4]
        bundle={}
        def run(name,fn,*a):
            err=io.StringIO(); out=io.StringIO(); rc=0
            try:
                with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out): fn(*a)
            except SystemExit as e: rc=int(e.code or 0) if isinstance(e.code,int) else 1
            except Exception as e: rc=1; err.write("workspace_checkpoint_invalid\n")
            bundle[name]={"rc":rc,"reason":err.getvalue().strip().splitlines()[-1] if err.getvalue().strip() else "","stdout":out.getvalue()}
        root=os.path.join(os.path.realpath(prefix),"workspace-checkpoints")
        if not os.path.exists(root):
            for n in ("pointer","fresh_inspect","fresh_active","inspect"): bundle[n]={"rc":1,"reason":"workspace_active_absent","stdout":""}
        else:
            run("pointer",pointer,prefix,workspace)
            run("fresh_inspect",fresh_inspect,prefix,workspace,os.path.join(outdir,"fresh.json"))
            run("fresh_active",fresh_active,prefix,workspace)
            run("inspect",inspect,prefix,workspace,os.path.join(outdir,"context.json"))
        # one small file per answer so the shell can replay without another interpreter
        for n,r in bundle.items():
            with open(os.path.join(outdir,"resolve."+n),"w",encoding="utf-8") as h:
                h.write(str(r["rc"])+"\n"+r["reason"]+"\n"+r["stdout"])
        with open(os.path.join(outdir,"resolve.json"),"w",encoding="utf-8") as h: json.dump(bundle,h,separators=(",",":"),ensure_ascii=False)
    elif mode=="create" and len(sys.argv)==6: create(prefix,sys.argv[3],sys.argv[4],sys.argv[5])
    elif mode=="inspect" and len(sys.argv)==5: inspect(prefix,sys.argv[3],sys.argv[4])
    elif mode=="pointer" and len(sys.argv) in (3,4): pointer(prefix,sys.argv[3] if len(sys.argv)==4 else os.getcwd())
    elif mode=="fresh_publish" and len(sys.argv)==5: fresh_publish(prefix,sys.argv[3],sys.argv[4])
    elif mode=="fresh_inspect" and len(sys.argv)==5: fresh_inspect(prefix,sys.argv[3],sys.argv[4])
    elif mode=="fresh_active" and len(sys.argv) in (3,4): fresh_active(prefix,sys.argv[3] if len(sys.argv)==4 else os.getcwd())
    else: fail("usage")
except SystemExit:
    raise
except PermissionError:
    fail("checkpoint_storage_permission_denied")
except OSError:
    fail("checkpoint_storage_unavailable")
except Exception:
    fail("workspace_checkpoint_invalid")
PY
}

plg_workspace_checkpoint_create() {
  [ "$#" -eq 4 ] || return 2
  plg_workspace_owned_prefix "$1" || return 1
  plg_workspace_checkpoint_op create "$1" "$2" "$3" "$4"
}

# prefix workspace outdir — one process answers pointer / fresh_inspect /
# fresh_active / inspect for `start`; results land in outdir/resolve.json and
# the per-op output files. Afterwards the wrappers below replay from the
# bundle when CORD_PLG_RESOLVED points at that directory.
plg_workspace_start_resolve() {
  [ "$#" -eq 3 ] || return 2
  plg_workspace_owned_prefix "$1" || return 1
  plg_workspace_checkpoint_op resolve "$1" "$2" "$3"
}

# op name — replay one op from the bundle (line 1 rc, line 2 reason, rest stdout); pure shell
plg_workspace_resolved_replay() {
  _f=$CORD_PLG_RESOLVED/resolve.$1
  [ -f "$_f" ] || return 1
  _rc=$(sed -n '1p' "$_f"); _reason=$(sed -n '2p' "$_f")
  sed '1,2d' "$_f"
  [ -z "$_reason" ] || printf '%s\n' "$_reason" >&2
  return "$_rc"
}

plg_workspace_checkpoint_inspect() {
  [ "$#" -eq 3 ] || return 2
  if [ -n "${CORD_PLG_RESOLVED:-}" ] && [ -f "$CORD_PLG_RESOLVED/resolve.json" ]; then
    [ "$3" = "$CORD_PLG_RESOLVED/context.json" ] || { [ -f "$CORD_PLG_RESOLVED/context.json" ] && cp "$CORD_PLG_RESOLVED/context.json" "$3"; }
    plg_workspace_resolved_replay inspect; return $?
  fi
  if [ ! -e "$1/workspace-checkpoints" ]; then
    printf '%s\n' workspace_active_absent >&2
    return 1
  fi
  plg_workspace_owned_prefix "$1" || return 1
  plg_workspace_checkpoint_op inspect "$1" "$2" "$3"
}

plg_workspace_checkpoint_pointer() {
  [ "$#" -ge 1 ] && [ "$#" -le 2 ] || return 2
  if [ -n "${CORD_PLG_RESOLVED:-}" ] && [ -f "$CORD_PLG_RESOLVED/resolve.json" ]; then
    plg_workspace_resolved_replay pointer; return $?
  fi
  if [ ! -e "$1/workspace-checkpoints" ]; then
    printf '%s\n' workspace_active_absent >&2
    return 1
  fi
  plg_workspace_owned_prefix "$1" || return 1
  plg_workspace_checkpoint_op pointer "$1" "${2:-$PWD}"
}

plg_workspace_emit_create_json() {
  # $4 (optional): a JSON object describing the workflow adjudication for this save
  python3 -S -c 'import json,sys
obj={"command":"checkpoint_create","result":"pass","checkpoint_kind":"workspace_continuation",
     "capsule_locator":sys.argv[1],"capsule_sha256":sys.argv[2],"workspace":sys.argv[3],
     "binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run",
     "next":"cord-plg --json start","human_action_required":False}
if len(sys.argv)>4 and sys.argv[4] not in ("","null"):
    try: obj["workflow"]=json.loads(sys.argv[4])
    except Exception: pass
json.dump(obj,sys.stdout,separators=(",",":"),ensure_ascii=False); print()' "$@"
}

plg_workspace_emit_create_failure_json() {
  python3 -S -c 'import json,sys
obj={"command":"checkpoint_create","result":"failed","checkpoint_kind":"workspace_continuation",
     "capsule_locator":"","capsule_sha256":"","reason":sys.argv[1],"next":sys.argv[2],
     "human_action_required":True}
if len(sys.argv) >= 4 and sys.argv[3]:
    obj.update({"checkpoint_store_scope":sys.argv[3],
                "checkpoint_store_probe_reason":sys.argv[1],
                "host_sandbox_permission_required":"not_available"})
if len(sys.argv) < 5 or sys.argv[4] == "true":
    obj.update({"binding":"not_run","call_id":"not_run","receipt":"not_run","native_effect":"not_run"})
json.dump(obj,sys.stdout,separators=(",",":"),ensure_ascii=False); print()' "$@"
}

plg_workspace_checkpoint_store_preflight() {
  _plg_ck_prefix=$1
  _plg_ck_store=${_plg_ck_prefix}/workspace-checkpoints
  [ -e "$_plg_ck_store" ] || return 0
  _plg_ck_probe=$(plg_checkpoint_store_probe "$_plg_ck_prefix") || return 1
  case "$_plg_ck_probe" in
    *'"checkpoint_store_write_ready": "pass"'*|*'"checkpoint_store_write_ready":"pass"'*) return 0 ;;
    *) printf '%s\n' "$_plg_ck_probe"; return 1 ;;
  esac
}

cmd_workspace_checkpoint_create() {
  work=$(mktemp -d "${TMPDIR:-/tmp}/plg-workspace-checkpoint.XXXXXX") || die failed "failed to prepare workspace checkpoint"
  if ! plg_no_core_state "$PREFIX"; then
    rm -rf "$work"
    die failed "legacy_core_state_requires_explicit_migration"
  fi
  summary=$work/summary.txt
  if [ -t 0 ]; then
    : >"$summary"
  else
    # One byte past the limit, so an oversized request is refused below rather
    # than silently cut (dd count=1 also stopped at the first short pipe read).
    _read_limit=8192
    [ "${CORD_PLG_COMPOSED_SAVE:-}" = 1 ] && _read_limit=262144
    head -c "$((_read_limit + 1))" >"$summary" 2>/dev/null || { rm -rf "$work"; die failed "failed to read checkpoint summary"; }
  fi
  # --phase / --carry-over: fold the workflow request into the fields JSON so the
  # runtime sees one object; plain-text summaries cannot carry a phase.
  if [ -n "${PHASE_ARG:-}" ] || [ "${CARRY_OVER_SEEN:-0}" -eq 1 ]; then
    if ! python3 -S - "$summary" "${PHASE_ARG:-}" "${CARRY_OVER_SEEN:-0}" <<'PY'
import json,sys
path,phase,carry=sys.argv[1:]
raw=open(path,"rb").read().decode("utf-8","replace").strip()
if not raw.startswith("{"): sys.exit(3)
obj=json.loads(raw)
if phase: obj["phase"]=phase
if carry=="1": obj["carry_over"]=True
open(path,"w",encoding="utf-8").write(json.dumps(obj,ensure_ascii=False))
PY
    then
      plg_record_save_refusal workflow_phase_needs_fields
      rm -rf "$work"
      if [ "$JSON_MODE" -eq 1 ]; then trap - EXIT; plg_workspace_emit_create_failure_json workflow_phase_needs_fields "pass the five fields as a JSON object on stdin when using --phase"; else plg2b_print_fail "--phase needs the five fields as JSON on stdin" "pass the five fields as a JSON object on stdin when using --phase"; fi
      plg2b_finish 1
    fi
  fi
  _summary_limit=8192
  [ "${CORD_PLG_COMPOSED_SAVE:-}" = 1 ] && _summary_limit=262144
  if [ "$(wc -c <"$summary" | tr -d ' ')" -gt "$_summary_limit" ]; then
    plg_record_save_refusal summary_too_large
    rm -rf "$work"
    if [ "$JSON_MODE" -eq 1 ]; then
      trap - EXIT
      plg_workspace_emit_create_failure_json summary_too_large "provide a bounded summary of at most 8192 UTF-8 bytes"
    else
      plg2b_print_fail "The continuation summary is too large" "provide a bounded summary of at most 8192 UTF-8 bytes"
    fi
    plg2b_finish 1
  fi
  if ! preflight=$(plg_workspace_checkpoint_store_preflight "$PREFIX"); then
    probe_reason=$(python3 -S - "$preflight" <<'PY'
import json,sys
obj=json.loads(sys.argv[1])
print(obj.get("checkpoint_store_probe_reason", "checkpoint_storage_unavailable_or_invalid"))
PY
)
    probe_scope=$(python3 -S - "$preflight" <<'PY'
import json,sys
obj=json.loads(sys.argv[1])
print(obj.get("checkpoint_store_scope", ""))
PY
)
    plg_record_save_refusal "$probe_reason"
    rm -rf "$work"
    case "$probe_reason" in
      checkpoint_storage_permission_denied)
        next="check filesystem permissions and host access for checkpoint_store_scope; authorize only that store if needed, then retry cord-plg --json checkpoint create"
        ;;
      checkpoint_store_unix_permission_denied)
        next="restore owner write/search access to $probe_scope, then retry cord-plg --json checkpoint create"
        ;;
      *)
        next="restore access to the installer-owned Cord PLG checkpoint store $probe_scope, then retry cord-plg --json checkpoint create"
        ;;
    esac
    if [ "$JSON_MODE" -eq 1 ]; then
      trap - EXIT
      plg_workspace_emit_create_failure_json "$probe_reason" "$next" "$probe_scope"
    else
      plg2b_print_fail "$probe_reason" "$next"
    fi
    plg2b_finish 1
  fi
  set +e
  plg_workspace_checkpoint_create "$PREFIX" "$PWD" "$summary" "$work/result.json" 2>"$work/stderr"
  ec=$?
  set -e
  if [ "$ec" -ne 0 ]; then
    reason=$(cat "$work/stderr" 2>/dev/null || true)
    plg_record_save_refusal "${reason:-workspace_checkpoint_invalid}"
    rm -rf "$work"
    case "$reason" in
      checkpoint_storage_permission_denied)
        next="grant this host access only to the installer-owned Cord PLG checkpoint store $PREFIX/workspace-checkpoints, then retry cord-plg --json checkpoint create"
        ;;
      checkpoint_storage_unavailable)
        next="restore access to the installer-owned Cord PLG checkpoint store $PREFIX/workspace-checkpoints, then retry cord-plg --json checkpoint create"
        ;;
      fresh_selection_*|retained_checkpoint_*)
        next="preserve the active selection; run checkpoint from its selected workspace and unchanged branch, or ask the Owner to inspect it"
        ;;
      *)
        next="$(human_cli_path) doctor"
        ;;
    esac
    if [ "$JSON_MODE" -eq 1 ]; then
      trap - EXIT
      plg_workspace_emit_create_failure_json "${reason:-workspace_checkpoint_invalid}" "$next"
    else
      plg2b_print_fail "${reason:-The current workspace could not be verified}" "$next"
    fi
    plg2b_finish 1
  fi
  # one interpreter reads the result for all four values (paths/digests are shell-safe)
  # The publisher succeeded; forward only the coverage adapter's narrow
  # warning, not arbitrary captured stderr, before removing its workdir.
  if grep -Fxq 'cord-plg: checkpoint saved; session coverage not confirmed' "$work/stderr" 2>/dev/null; then
    printf '%s\n' 'cord-plg: checkpoint saved; session coverage not confirmed' >&2
  fi
  eval "$(python3 -S -c 'import json,shlex,sys; o=json.load(open(sys.argv[1])); w=o.get("workflow")
print("cap=%s digest=%s workspace=%s wf=%s"%(shlex.quote(o["capsule_path"]),shlex.quote(o["capsule_sha256"]),shlex.quote(o["workspace"]),shlex.quote(json.dumps(w,separators=(",",":")) if w else "")))' "$work/result.json")"
  # Ledger: record the checkpoint and its delta vs the parent (implicit outcome). Never affects the result.
  if [ -r "$SCRIPT_DIR/lib/plg-ledger-checkpoint.sh" ]; then
    # shellcheck disable=SC1091
    . "$SCRIPT_DIR/lib/plg-ledger-checkpoint.sh"
    case "$wf" in *'"refused":"'*) CORD_PLG_LEDGER_PHASE_REFUSED=${wf#*\"refused\":\"}; CORD_PLG_LEDGER_PHASE_REFUSED=${CORD_PLG_LEDGER_PHASE_REFUSED%%\"*} ;; *) CORD_PLG_LEDGER_PHASE_REFUSED= ;; esac
    export CORD_PLG_LEDGER_PHASE_REFUSED
    plg_ledger_record_checkpoint "$PREFIX" "$cap"
    unset CORD_PLG_LEDGER_PHASE_REFUSED
  fi
  locator=$(plg2b_file_uri "$cap")
  rm -rf "$work"
  if [ "$JSON_MODE" -eq 1 ]; then
    trap - EXIT
    plg_workspace_emit_create_json "$locator" "$digest" "$workspace" "$wf"
  else
    if [ -n "$wf" ]; then
      printf '%s\n' "$wf" | python3 -S -c 'import json,sys; w=json.load(sys.stdin)
if w.get("refused"): print("workflow: stays in "+str(w.get("phase"))+"; "+w["refused"]+" — "+", ".join(w.get("blocking",[])))
else: print("workflow: "+str(w.get("spec"))+" · phase "+str(w.get("phase"))+(" · next: "+w["can_advance_to"][0] if w.get("can_advance_to") else " · terminal"))'
    fi
    if [ "$LANG_CODE" = zh ]; then
      printf '%s\n%s\n%s\n' '✓ 已保存当前编码续做点' '没有创建 Binding、CallId、Receipt，也没有执行受保护操作。' '下一步：在另一个兼容 Agent 中说“继续使用 Cord PLG”'
    else
      printf '%s\n%s\n%s\n' '✓ Coding continuation saved' 'No Binding, CallId, Receipt, or protected action was created.' 'Next: tell another compatible Agent to “continue with Cord PLG”'
    fi
  fi
  plg2b_finish 0
}
