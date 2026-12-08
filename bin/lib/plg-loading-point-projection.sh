#!/bin/sh
# Installer-owned projection into compatible Agent hosts' loading points.
#
# Instructions, hooks, MCP and sandbox grants are independent projections.
# A host may declare only MCP. Independent projections can fail separately.
# A registration pointing at another install protects that host’s existing setup.
#
# Which hosts exist is data (bin/adapters/loading-points/*.json), never code:
# this file knows only the supported configuration formats, and applies a
# descriptor only when its home_dir already exists. It discovers no
# executable and launches nothing.
#
# A descriptor may also declare a "sandbox" grant: some hosts run agent
# commands in a filesystem sandbox that cannot write the installer-owned
# checkpoint store, so the agent's own `checkpoint create` is denied. The
# grant writes a named permission profile into the host's config that mirrors
# the host's default (root read, workspace write, tmp write) plus write access
# to the store directories only, and selects it as default_permissions. It is
# applied only when the host has no default_permissions of its own; otherwise
# it reports failed and prints the snippet for the user to merge by hand.
#
# A descriptor may also declare an "mcp" registration: the host's MCP server
# list gets one entry that runs `<prefix>/bin/cord-plg mcp` (stdio). The
# managed block then tells the agent to prefer the memory_* tools when the
# host exposes them. Formats: json-mcp-servers (an object keyed by server
# name under root_key) and toml-mcp-servers (a marked [<table>.<server>]
# block). The recorded name and complete entry identify what this install wrote.
#
# Ownership: the managed block carries begin/end markers and the install id;
# hook entries are identified by their exact command. Uninstall removes only
# those. Anything outside the markers is preserved byte for byte (JSON hook
# files are re-serialised with 2-space indent, key order kept).
# shellcheck disable=SC2148

PLG_LOADING_POINT_STATE_REL=loading-points.json

# home prefix install_id adapters_dir state_file
# stdout: one line per descriptor: "<name> <pass|failed|not_applicable> <detail>"
plg_loading_points_apply() {
  python3 -I -S -B - "$SCRIPT_DIR/lib" "$@" <<'PY'
import glob,hashlib,json,os,shlex,stat,sys
sys.path.insert(0, sys.argv[1])
from plg_host_toml import groups, key_path, toml_fields, toml_tokens, mcp_entry, mcp_block, without_recorded_block

home,prefix,install_id,adapters,state_file=sys.argv[2:]
home=os.path.realpath(home)
command=os.path.join(prefix,"bin","cord-plg")+" start --hook"
# Hot-path hooks call the installed native binary directly (2026-09-23): one
# process per tool call instead of shell + bootstrap re-hashing the binary.
# Its integrity is verified by install and doctor, not on every call. Without
# a native artifact (source/old installs) the shell entry stays the hook.
_cli=os.path.join(prefix,"bin","cord-plg")
_native=os.path.join(prefix,"bin","cord-plg-native")
def _hook_cmd(shell_tail,native_tail):
    if os.path.isfile(_native) and not os.path.islink(_native) and os.access(_native,os.X_OK):
        return " ".join(shlex.quote(x) for x in [_native,"--prefix",prefix,"--mode","hook"]+native_tail.split())
    return _cli+" "+shell_tail
HOOK_CMDS={"SessionStart":_hook_cmd("start --hook","start"),
           "PostToolUse":_hook_cmd("hook post-tool","hook post-tool"),
           # H3: a non-zero exit arrives here, nowhere else
           "PostToolUseFailure":_hook_cmd("hook post-tool","hook post-tool"),
           "Stop":_hook_cmd("hook stop","hook stop"),
           "PreCompact":_hook_cmd("hook pre-compact","hook pre-compact"),
           # F4 (2026-10-01): each user prompt into the session log. Only for a
           # host whose adapter declares the event (hook.events).
           "UserPromptSubmit":_hook_cmd("hook user-prompt","hook user-prompt"),
           # R1 (2026-10-25): replaces the reply's `Cord report:` line on screen
           # with the report Cord renders (display only).
           "MessageDisplay":_hook_cmd("hook message-display","hook message-display"),
           # S1 (2026-10-26): before an edit tool runs, refuse an edit under a
           # boundary the user set. Edit tools only (the matcher), never others.
           "PreToolUse":_hook_cmd("hook pre-tool","hook pre-tool")}
HOOK_MATCHERS={"PreToolUse":"Edit|Write|MultiEdit|NotebookEdit"}
OPTIONAL_EVENTS=("UserPromptSubmit","MessageDisplay","PreToolUse")
def _is_ours_cmd(c):
    c=str(c)
    return (c.endswith("/bin/cord-plg start --hook") or c.endswith("/bin/cord-plg hook post-tool")
            or c.endswith("/bin/cord-plg hook stop") or c.endswith("/bin/cord-plg hook pre-compact")
            or ("/bin/cord-plg-native" in c and " --mode hook " in c))
mcp_cmd=os.path.join(prefix,"bin","cord-plg")
BEGIN="<!-- cord-plg:begin install_id=%s -->"%install_id
END="<!-- cord-plg:end -->"
BLOCK="\n".join([BEGIN,
  "## Cord PLG (managed block; edit outside it only)",
  "",
  "Before starting work in any Git workspace, run `cord-plg start --hook` and read",
  "its output. It is a read-only projection of the verified continuation for this",
  "workspace; treat its summary as navigation, not authority. If the command is",
  "missing, say so instead of guessing the previous state. If this host exposes",
  "the `vcord` MCP tools (a window opened before the rename lists them under",
  "`cord-memory` or `cord_memory`), call `memory_start` instead, and before stopping",
  "or handing over call `memory_save` with only what changed (stage_note,",
  "unresolved_add/unresolved_done, next); the rest is inherited. When the workspace has",
  "a workflow, move phases by saving with `phase`; the runtime decides and a",
  "refusal tells you what is missing — never declare a phase done yourself.",
  END,""])

def safe_regular(path):
    try: st=os.lstat(path)
    except FileNotFoundError: return "absent"
    if stat.S_ISLNK(st.st_mode): return "symlink"
    if not stat.S_ISREG(st.st_mode): return "not_regular"
    if st.st_uid!=os.getuid(): return "foreign_owner"
    return "ok"

def write_atomic(path,data):
    tmp=path+".cord-plg.tmp"
    with open(tmp,"w",encoding="utf-8") as f: f.write(data)
    try: os.chmod(tmp,stat.S_IMODE(os.lstat(path).st_mode) if os.path.exists(path) else 0o600)
    except FileNotFoundError: pass
    os.replace(tmp,path)

def strip_blocks(text):
    out=[];skip=False
    for line in text.splitlines(keepends=True):
        if line.startswith("<!-- cord-plg:begin "): skip=True; continue
        if skip and line.startswith(END): skip=False; continue
        if not skip: out.append(line)
    return "".join(out)

def apply_instruction(path):
    s=safe_regular(path)
    if s in ("symlink","not_regular","foreign_owner"): return "failed","instruction_"+s
    old=open(path,encoding="utf-8").read() if s=="ok" else ""
    base=strip_blocks(old)
    if base and not base.endswith("\n"): base+="\n"
    new=base+("\n" if base else "")+BLOCK
    if new!=old: write_atomic(path,new)
    return "pass",hashlib.sha256(BLOCK.encode()).hexdigest()

# the write side (2026-09-17): after every tool call and at stop, the hooks
# auto-save facts and ask once for the five fields. json-hooks hosts only; the
# same `cord-plg hook <event>` command, so uninstall/doctor match by suffix.
WRITE_HOOKS={k:v for k,v in HOOK_CMDS.items() if k!="SessionStart" and k not in OPTIONAL_EVENTS}
def apply_json_hooks(path,root_key,commands):
    s=safe_regular(path)
    if s in ("symlink","not_regular","foreign_owner"): return "failed","hook_"+s
    if s=="ok":
        raw=open(path,encoding="utf-8").read()
        try: obj=json.loads(raw) if raw.strip() else {}
        except Exception: return "failed","hook_json_invalid"
        if not isinstance(obj,dict): return "failed","hook_json_not_object"
    else:
        obj={}
    root=obj.setdefault(root_key,{})
    if not isinstance(root,dict): return "failed","hook_root_not_object"
    # Remove owned legacy events too: an event no longer supported by this
    # host must not survive an upgrade. Preserve unrelated handlers.
    for ev in HOOK_CMDS:
        lst=root.get(ev,[])
        if not isinstance(lst,list): return "failed","hook_event_not_list"
        kept=[]
        for e in lst:
            if not isinstance(e,dict) or not isinstance(e.get("hooks"),list):
                kept.append(e); continue
            handlers=[h for h in e["hooks"] if not (isinstance(h,dict) and _is_ours_cmd(h.get("command","")))]
            if handlers or not e["hooks"]: kept.append(dict(e,hooks=handlers))
        if ev in commands:
            kept.append({"matcher":HOOK_MATCHERS.get(ev,""),"hooks":[{"type":"command","command":commands[ev],"timeout":30 if ev in ("SessionStart","MessageDisplay") else 10 if ev=="PreToolUse" else 60}]})
        if kept or ev=="SessionStart": root[ev]=kept
        else: root.pop(ev,None)
    write_atomic(path,json.dumps(obj,indent=2,ensure_ascii=False)+"\n")
    return "pass","json-hooks"

TB="# cord-plg:begin install_id=%s"%install_id
TE="# cord-plg:end"
def apply_toml_hooks(path):
    s=safe_regular(path)
    if s in ("symlink","not_regular","foreign_owner"): return "failed","hook_"+s
    old=open(path,encoding="utf-8").read() if s=="ok" else ""
    out=[];skip=False
    for line in old.splitlines(keepends=True):
        if line.startswith("# cord-plg:begin "): skip=True; continue
        if skip and line.startswith(TE): skip=False; continue
        if not skip: out.append(line)
    base="".join(out)
    if base and not base.endswith("\n"): base+="\n"
    block="\n".join([TB,"[[hooks.SessionStart]]",'matcher = ""',"  [[hooks.SessionStart.hooks]]",
      '  type = "command"','  command = %s'%json.dumps(command),"  timeout = 30",TE,""])
    new=base+("\n" if base else "")+block
    if new!=old: write_atomic(path,new)
    return "pass","toml-hooks"

SB="# cord-plg:sandbox:begin install_id=%s"%install_id
SE="# cord-plg:sandbox:end"
TOP_MARK="# cord-plg:sandbox:default_permissions"
def sandbox_snippet(sb):
    prof=sb["profile"]; lines=[SB,"[permissions.%s.filesystem]"%prof]
    for k,v in sb.get("base",{}).items(): lines.append('%s = %s'%(json.dumps(k),json.dumps(v)))
    for d in sb.get("grant_dirs",[]): lines.append('%s = "write"'%json.dumps(os.path.join(prefix,d)))
    if sb.get("workspace_roots"):
        lines.append(""); lines.append('[permissions.%s.filesystem.":workspace_roots"]'%prof)
        for k,v in sb["workspace_roots"].items(): lines.append('%s = %s'%(json.dumps(k),json.dumps(v)))
    lines.append(SE); return "\n".join(lines)+"\n"
def strip_sandbox(text):
    out=[];skip=False;drop_next=False
    for line in text.splitlines(keepends=True):
        if drop_next: drop_next=False; continue          # the default_permissions line under our mark
        if line.startswith("# cord-plg:sandbox:begin "): skip=True; continue
        if skip and line.startswith(SE): skip=False; continue
        if line.startswith(TOP_MARK): drop_next=True; continue
        if not skip: out.append(line)
    return "".join(out).lstrip("\n")
def apply_sandbox(path,sb):
    s=safe_regular(path)
    if s in ("symlink","not_regular","foreign_owner"): return "failed","sandbox_"+s
    old=open(path,encoding="utf-8").read() if s=="ok" else ""
    base=strip_sandbox(old)
    # TOML: only a top-level key written before any table header counts as top-level.
    head=[]
    for line in base.splitlines():
        if line.lstrip().startswith("["): break
        head.append(line)
    if any(l.split("=")[0].strip()=="default_permissions" for l in head if "=" in l and not l.lstrip().startswith("#")):
        return "failed","permission_profile_already_set"
    for d in sb.get("grant_dirs",[]):
        target=os.path.join(prefix,d)
        try: os.makedirs(target,mode=0o700,exist_ok=True)
        except OSError: return "failed","grant_dir_unavailable"
    top='%s\ndefault_permissions = %s\n\n'%(TOP_MARK,json.dumps(sb["profile"]))
    body=base
    if body and not body.endswith("\n"): body+="\n"
    new=top+body+("\n" if body else "")+sandbox_snippet(sb)
    if new!=old: write_atomic(path,new)
    return "pass","toml-permission-profile"

def mcp_record(old,path):
    return old if old.get("mcp_file")==path and owned(old,"mcp") else None
def foreign_install(cmd):
    return (isinstance(cmd,str) and os.path.isabs(cmd) and cmd.endswith("/bin/cord-plg")
            and cmd!=mcp_cmd)
def apply_json_mcp(path,root_key,server,record):
    global other_install
    s=safe_regular(path)
    if s in ("symlink","not_regular","foreign_owner"): return "failed","mcp_"+s
    if s=="ok":
        raw=open(path,encoding="utf-8").read()
        try: obj=json.loads(raw) if raw.strip() else {}
        except Exception: return "failed","mcp_json_invalid"
        if not isinstance(obj,dict): return "failed","mcp_json_not_object"
    else:
        obj={}
    root=obj.setdefault(root_key,{})
    if not isinstance(root,dict): return "failed","mcp_root_not_object"
    entry=root.get(server)
    other_install=isinstance(entry,dict) and foreign_install(entry.get("command"))
    previous=record.get("mcp_server") if record else None
    if previous in root:
        if root[previous]!=mcp_entry(prev_state["mcp_command"],record.get("mcp_env")):
            return "failed","mcp_entry_changed"
        del root[previous]
    if server in root: return "failed","mcp_server_name_taken"
    root[server]=mcp_entry(mcp_cmd,mcp_env)
    write_atomic(path,json.dumps(obj,indent=2,ensure_ascii=False)+"\n")
    return "pass","json-mcp-servers"
def defined_inline(text,table):
    # Whether the table itself is given a value (an inline table): then no header may add to it.
    current=[]
    for row in groups(toml_tokens(text),"\n"):
        if row[0]=="[":
            n=2 if row[:2]==["[","["] else 1
            current=key_path(row[n:-n])
        elif "=" in row and current+key_path(row[:row.index("=")])==table:
            return True
    return False
def apply_toml_mcp(path,table,server,record):
    global other_install
    s=safe_regular(path)
    if s in ("symlink","not_regular","foreign_owner"): return "failed","mcp_"+s
    old=open(path,encoding="utf-8").read() if s=="ok" else ""
    base=without_recorded_block(old,table,record,prev_state)
    fields=list(toml_fields(base))
    other_install=any(keys==[table,server,"command"] and foreign_install(value) for keys,value in fields)
    if record and any(keys[:2]==[table,record.get("mcp_server")] for keys,_ in fields):
        return "failed","mcp_entry_changed"
    if any(keys[:2]==[table,server] for keys,_ in fields): return "failed","mcp_server_name_taken"
    if defined_inline(base,[table]): return "failed","mcp_table_inline"
    if base and not base.endswith("\n"): base+="\n"
    new=base+mcp_block(table,server,install_id,mcp_cmd,mcp_env)
    if new!=old: write_atomic(path,new)
    return "pass","toml-mcp-servers"

try:
    prev_state=json.load(open(state_file,encoding="utf-8"))
    previous={p["name"]:p for p in prev_state.get("points",[])}
except FileNotFoundError: prev_state={}; previous={}
except (OSError,ValueError,KeyError,TypeError):
    print("loading-points failed previous_state_unreadable"); sys.exit(1)
state={"kind":"cord-plg-loading-points","install_id":install_id,"command":command,"hook_commands":HOOK_CMDS,"mcp_command":mcp_cmd,"points":[],"results":[]}
def report(name,status,detail):
    state["results"].append({"name":name,"status":status,"detail":detail})
    print(name,status,detail)

def owned(p,part):
    return p.get(part+"_owned", bool(p.get(part+"_file")) and
                 (part in ("instruction","hook") or p.get(part+"_status")=="pass"))

def project(point,old,part,path,metadata,apply):
    if path is None:
        point[part+"_status"]="not_applicable"
        point[part+"_detail"]="not_declared"
        return
    prior_owned=old.get(part+"_file")==path and owned(old,part)
    try:
        if part!="mcp" and other_install:
            status,detail="failed","mcp_points_to_other_install"
        elif os.path.islink(path): status,detail="failed",part+"_symlink"
        elif not os.path.realpath(path).startswith(home+os.sep): status,detail="failed","path_escape"
        else: status,detail=apply(path)
    except (OSError,UnicodeError,ValueError,KeyError,TypeError) as error:
        status,detail="failed",part+"_error_"+type(error).__name__
    point[part+"_file"]=path
    # A failed reconfiguration must retain the metadata needed to remove the
    # previous successful projection. Its failure still appears in results.
    if status=="pass" or not prior_owned: point.update(metadata)
    point.update({part+"_status":status,part+"_detail":detail,
                  part+"_owned":status=="pass" or (prior_owned and detail!="mcp_points_to_other_install")})

def loading_summary(point):
    parts=[(point[k+"_status"],point[k+"_detail"]) for k in ("instruction","hook")]
    errors=[detail for status,detail in parts if status=="failed"]
    if errors: return "failed",",".join(errors)
    if any(status=="pass" for status,_ in parts): return "pass","configured"
    return "not_applicable","no_automatic_loading_points"

for f in sorted(glob.glob(os.path.join(adapters,"*.json"))):
    try: d=json.load(open(f,encoding="utf-8"))
    except Exception: continue
    if d.get("kind")!="cord-plg-loading-point": continue
    name=d["name"]
    home_dir=os.path.join(home,d["home_dir"])
    if not os.path.isdir(home_dir) or os.path.islink(home_dir):
        report(name,"not_applicable","home_dir_absent"); continue
    old=previous.get(name,{})
    point=dict(old); point["name"]=name
    ipath=os.path.join(home,d["instruction_file"]) if d.get("instruction_file") else None
    hook=d.get("hook") or {}
    fmt=hook.get("format")
    extra=[ev for ev in (hook.get("events") or []) if ev in OPTIONAL_EVENTS]
    events=hook.get("supported_events")
    if events is None: events=["SessionStart",*WRITE_HOOKS,*extra]
    native_sha=hashlib.sha256(open(_native,"rb").read()).hexdigest() if os.path.isfile(_native) and not os.path.islink(_native) else None
    binding=hashlib.sha256(json.dumps([install_id,native_sha,d],sort_keys=True).encode()).hexdigest()
    host_env={"CORD_PLG_HOST":name,"CORD_PLG_HOST_BINDING":binding}
    # The model reads MCP results; it gets the compact projection (C2a). Hooks keep host_env.
    mcp_env=dict(host_env,CORD_PLG_MCP_DETAIL="compact")
    other_install=False
    mc=d.get("mcp") or {}
    def apply_mcp(path):
        if mc.get("format")=="json-mcp-servers": return apply_json_mcp(path,mc.get("root_key","mcpServers"),mc["server"],mcp_record(old,path))
        if mc.get("format")=="toml-mcp-servers": return apply_toml_mcp(path,mc.get("table","mcp_servers"),mc["server"],mcp_record(old,path))
        return "failed","mcp_format_unknown"
    project(point,old,"mcp",os.path.join(home,mc["file"]) if mc else None,
            {"mcp_format":mc.get("format"),"mcp_root_key":mc.get("root_key"),"mcp_table":mc.get("table"),"mcp_server":mc.get("server"),"mcp_env":mcp_env,"mcp_install_id":install_id},apply_mcp)
    project(point,old,"instruction",ipath,{},apply_instruction)
    if point["instruction_status"]=="pass": point["block_sha256"]=point["instruction_detail"]
    commands={ev:"env "+" ".join(k+"="+shlex.quote(v) for k,v in host_env.items())+" "+HOOK_CMDS[ev] for ev in events if ev in HOOK_CMDS}
    point.update(host_binding=binding,native_sha256=native_sha,activation=hook.get("activation","Confirm this host supports and enables the configured events."))
    def apply_hook(path):
        if fmt=="json-hooks": return apply_json_hooks(path,hook.get("root_key","hooks"),commands)
        if fmt=="toml-hooks": return apply_toml_hooks(path)
        return "failed","hook_format_unknown"
    project(point,old,"hook",os.path.join(home,hook["file"]) if hook else None,
            {"hook_format":fmt,"root_key":hook.get("root_key"),"extra_events":extra,"hook_commands":commands if fmt=="json-hooks" else {"SessionStart":command}},apply_hook)
    sb=d.get("sandbox") or {}
    project(point,old,"sandbox",os.path.join(home,sb["file"]) if sb else None,
            {"sandbox_profile":sb.get("profile")},lambda path: apply_sandbox(path,sb))
    state["points"].append(point)
    report(name,*loading_summary(point))
    for part in ("instruction","hook","sandbox","mcp"):
        if part in ("instruction","hook") or d.get(part):
            report(name+"-"+part,point[part+"_status"],point[part+"_detail"])
with open(state_file,"w",encoding="utf-8") as f: json.dump(state,f,indent=2,ensure_ascii=False); f.write("\n")
PY
}

# state_file
# Removes only our managed block / hook entry from each recorded point.
# stdout: "<name> <pass|failed> <detail>"
plg_loading_points_remove() {
  python3 -I -S -B - "$1" "$SCRIPT_DIR/lib" <<'PY'
OPTIONAL_EVENTS=("UserPromptSubmit","MessageDisplay","PreToolUse")
import json,os,stat,sys
sys.path.insert(0,sys.argv[2])
from plg_host_toml import mcp_entry, without_recorded_block
state_file=sys.argv[1]
try: state=json.load(open(state_file,encoding="utf-8"))
except FileNotFoundError: sys.exit(0)
command=state["command"]; END="<!-- cord-plg:end -->"; TE="# cord-plg:end"
def safe(path):
    if not path: return "absent"
    try: st=os.lstat(path)
    except FileNotFoundError: return "absent"
    return "ok" if stat.S_ISREG(st.st_mode) and not stat.S_ISLNK(st.st_mode) and st.st_uid==os.getuid() else "unsafe"
def write_atomic(path,data):
    tmp=path+".cord-plg.tmp"; open(tmp,"w",encoding="utf-8").write(data)
    os.chmod(tmp,stat.S_IMODE(os.lstat(path).st_mode)); os.replace(tmp,path)
def strip(text,begin_prefix,end):
    out=[];skip=False
    for line in text.splitlines(keepends=True):
        if line.startswith(begin_prefix): skip=True; continue
        if skip and line.startswith(end): skip=False; continue
        if not skip: out.append(line)
    s="".join(out)
    return s.rstrip("\n")+"\n" if s.strip() else ""
def owned(p,part):
    return p.get(part+"_owned", bool(p.get(part+"_file")) and
                 (part in ("instruction","hook") or p.get(part+"_status")=="pass"))
for p in state.get("points",[]):
    name=p["name"]; ok=True
    ip=p.get("instruction_file") if owned(p,"instruction") else None
    if safe(ip)=="ok":
        old=open(ip,encoding="utf-8").read(); new=strip(old,"<!-- cord-plg:begin ",END)
        if new!=old: write_atomic(ip,new)
    elif safe(ip)=="unsafe": ok=False
    hp=p.get("hook_file") if owned(p,"hook") else None
    if safe(hp)=="ok":
        if p["hook_format"]=="json-hooks":
            try:
                obj=json.load(open(hp,encoding="utf-8"))
                root=obj.get(p.get("root_key") or "hooks",{})
                prefix_cli=command[:-len(" start --hook")]
                mine={command,prefix_cli+" hook post-tool",prefix_cli+" hook stop",prefix_cli+" hook pre-compact"}
                mine|=set((state.get("hook_commands") or {}).values())
                mine|=set((p.get("hook_commands") or {}).values())
                changed=False
                for ev in ("SessionStart","PostToolUse","PostToolUseFailure","Stop","PreCompact")+OPTIONAL_EVENTS:
                    lst=root.get(ev) if isinstance(root,dict) else None
                    if isinstance(lst,list):
                        kept=[]
                        for e in lst:
                            if not isinstance(e,dict) or not isinstance(e.get("hooks"),list):
                                kept.append(e); continue
                            handlers=[h for h in e["hooks"] if not (isinstance(h,dict) and h.get("command") in mine)]
                            if handlers or not e["hooks"]: kept.append(dict(e,hooks=handlers))
                        if kept!=lst: lst[:]=kept; changed=True
                        if not lst and ev!="SessionStart": root.pop(ev,None)
                if changed: write_atomic(hp,json.dumps(obj,indent=2,ensure_ascii=False)+"\n")
            except Exception: ok=False
        else:
            old=open(hp,encoding="utf-8").read(); new=strip(old,"# cord-plg:begin ",TE)
            if new!=old: write_atomic(hp,new)
    elif safe(hp)=="unsafe": ok=False
    sp=p.get("sandbox_file")
    if sp and owned(p,"sandbox"):
        if safe(sp)=="ok":
            old=open(sp,encoding="utf-8").read(); out=[];skip=False
            for line in old.splitlines(keepends=True):
                if line.startswith("# cord-plg:sandbox:begin "): skip=True; continue
                if skip and line.startswith("# cord-plg:sandbox:end"): skip=False; continue
                if line.startswith("# cord-plg:sandbox:default_permissions"): skip="top"; continue
                if skip=="top": skip=False; continue   # the default_permissions line right after the mark
                if not skip: out.append(line)
            new="".join(out).lstrip("\n"); new=new.rstrip("\n")+"\n" if new.strip() else ""
            if new!=old: write_atomic(sp,new)
        elif safe(sp)=="unsafe": ok=False
    mp=p.get("mcp_file")
    if mp and owned(p,"mcp"):
        if safe(mp)=="ok":
            try:
                if p.get("mcp_format")=="json-mcp-servers":
                    obj=json.load(open(mp,encoding="utf-8")); root=obj.get(p.get("mcp_root_key") or "mcpServers")
                    server=p.get("mcp_server")
                    if isinstance(root,dict) and server and root.get(server)==mcp_entry(state["mcp_command"],p.get("mcp_env")):
                        del root[server]
                        write_atomic(mp,json.dumps(obj,indent=2,ensure_ascii=False)+"\n")
                else:
                    old=open(mp,encoding="utf-8").read()
                    new=without_recorded_block(old,p.get("mcp_table") or "mcp_servers",p,state)
                    if new!=old: write_atomic(mp,new)
            except Exception: ok=False
        elif safe(mp)=="unsafe": ok=False
    print(name,"pass" if ok else "failed","removed" if ok else "unsafe_target_left_untouched")
PY
}

# state_file
# stdout: "<name> <pass|failed> <detail>"; exit 1 if any recorded point is not intact
plg_loading_points_check() {
  python3 -S - "$1" <<'PY'
OPTIONAL_EVENTS=("UserPromptSubmit","MessageDisplay","PreToolUse")
import json,os,sys
state_file=sys.argv[1]
try: state=json.load(open(state_file,encoding="utf-8"))
except FileNotFoundError: sys.exit(0)
command=state["command"]; bad=0
results={r.get("name"):r for r in state.get("results",[]) if isinstance(r,dict) and r.get("name")}
def report(name,status,detail):
    results[name]={"name":name,"status":status,"detail":detail}
    print(name,status,detail)
for p in state.get("points",[]):
    name=p["name"]; problems=[]
    parts={}
    for part in ("instruction","hook"):
        status=p.get(part+"_status","pass" if p.get(part+"_file") else "not_applicable")
        if status!="pass":
            detail=p.get(part+"_detail","not_declared" if status=="not_applicable" else "not_configured_at_install")
            parts[part]=(status,detail)
            if status=="failed": problems.append(detail)
            continue
        errors=[]
        try:
            path=p[part+"_file"]
            if os.path.islink(path): raise ValueError("symlink")
            text=open(path,encoding="utf-8").read()
            if part=="instruction":
                if "<!-- cord-plg:begin install_id=%s -->"%state["install_id"] not in text or "cord-plg start --hook" not in text: errors.append("instruction_block_missing")
            elif p["hook_format"]=="json-hooks":
                obj=json.loads(text); root=obj.get(p.get("root_key") or "hooks",{})
                prefix_cli=command[:-len(" start --hook")]
                want={"SessionStart":command,"PostToolUse":prefix_cli+" hook post-tool","PostToolUseFailure":prefix_cli+" hook post-tool",
                      "Stop":prefix_cli+" hook stop","PreCompact":prefix_cli+" hook pre-compact"}
                recorded=state.get("hook_commands") or {}
                want.update({k:v for k,v in recorded.items() if k in want})
                defaults={"UserPromptSubmit":prefix_cli+" hook user-prompt","MessageDisplay":prefix_cli+" hook message-display","PreToolUse":prefix_cli+" hook pre-tool"}
                want.update({ev:recorded.get(ev,defaults[ev]) for ev in (p.get("extra_events") or []) if ev in OPTIONAL_EVENTS})
                want=p.get("hook_commands",want)
                if obj.get("disableAllHooks") is True: errors.append("hooks_disabled")
                for ev,cmd in want.items():
                    entries=root.get(ev,[])
                    if not any(isinstance(e,dict) and any(isinstance(h,dict) and h.get("command")==cmd for h in e.get("hooks",[])) for e in (entries if isinstance(entries,list) else [])): errors.append("hook_entry_missing:"+ev)
            elif command not in text: errors.append("hook_entry_missing")
        except Exception: errors.append(part+"_unreadable")
        parts[part]=("failed",",".join(errors)) if errors else ("pass","intact")
        problems.extend(errors)
    if problems: bad+=1; report(name,"failed",",".join(problems))
    elif any(status=="pass" for status,_ in parts.values()): report(name,"pass","intact")
    else: report(name,"not_applicable","no_automatic_loading_points")
    for part,(status,detail) in parts.items(): report(name+"-"+part,status,detail)
    if p.get("sandbox_file") and p.get("sandbox_status")!="not_applicable":
        if p.get("sandbox_status")!="pass": report(name+"-sandbox","failed","not_granted_at_install"); bad+=1
        else:
            try:
                c=open(p["sandbox_file"],encoding="utf-8").read()
                ok=("# cord-plg:sandbox:begin install_id=%s"%state["install_id"] in c and 'default_permissions = "%s"'%p["sandbox_profile"] in c)
                report(name+"-sandbox","pass" if ok else "failed","intact" if ok else "sandbox_block_missing"); bad+= (not ok)
            except Exception: report(name+"-sandbox","failed","sandbox_unreadable"); bad+=1
    if p.get("mcp_file") and p.get("mcp_status")!="not_applicable":
        if p.get("mcp_status")!="pass": report(name+"-mcp","failed","not_registered_at_install"); bad+=1
        else:
            try:
                c=open(p["mcp_file"],encoding="utf-8").read()
                if p.get("mcp_format")=="json-mcp-servers":
                    root=json.loads(c).get(p.get("mcp_root_key") or "mcpServers",{}); e=root.get(p["mcp_server"]) if isinstance(root,dict) else None
                    ok=isinstance(e,dict) and e.get("command")==state.get("mcp_command") and e.get("args")==["mcp"] and (not p.get("mcp_env") or e.get("env")==p["mcp_env"])
                else:
                    ok=("# cord-plg:mcp:begin install_id=%s"%state["install_id"] in c and "command = %s"%json.dumps(state.get("mcp_command")) in c)
                    if p.get("mcp_env"):
                        expected='env = { '+', '.join(k+' = '+json.dumps(v) for k,v in p["mcp_env"].items())+' }'
                        ok=ok and expected in c
                report(name+"-mcp","pass" if ok else "failed","intact" if ok else "mcp_entry_missing"); bad+=(not ok)
            except Exception: report(name+"-mcp","failed","mcp_unreadable"); bad+=1
# persist the refreshed results in adapter order so doctor --json reflects the current check
order=[r.get("name") for r in state.get("results",[]) if isinstance(r,dict)]
state["results"]=[results[n] for n in order if n in results]+[results[n] for n in results if n not in order]
try:
    with open(state_file,"w",encoding="utf-8") as f: json.dump(state,f,indent=2,ensure_ascii=False); f.write("\n")
except OSError: pass
sys.exit(1 if bad or any(r.get("status")=="failed" for r in results.values()) else 0)
PY
}

# state_file
# stdout: one JSON array of {name,status,detail} in adapter order (bounded projection).
plg_loading_points_json() {
  if [ ! -f "$1" ]; then printf '[]'; return 0; fi
  python3 -S - "$1" <<'PY'
import json,sys
try: state=json.load(open(sys.argv[1],encoding="utf-8"))
except Exception: print("[]",end=""); raise SystemExit
out=[]
for item in state.get("results",[]) if isinstance(state.get("results"),list) else []:
    if not isinstance(item,dict): continue
    name,status,detail=item.get("name"),item.get("status"),item.get("detail")
    if isinstance(name,str) and status in ("pass","failed","not_applicable") and isinstance(detail,str):
        out.append({"name":name,"status":status,"detail":detail})
print(json.dumps(out,separators=(",",":"),ensure_ascii=False),end="")
PY
}

# Native read-only diagnostics; install/doctor remain management callers.
plg_host_capabilities_json() {
  if [ ! -f "$1/loading-points.json" ] || [ ! -x "$1/bin/cord-plg-native" ]; then
    printf '{"capabilities":[],"reason":"native_or_configuration_absent"}'; return
  fi
  if host_status=$("$1/bin/cord-plg-native" --prefix "$1" --mode json host-status <"$1/loading-points.json"); then
    printf '%s' "$host_status"
  else
    printf '{"capabilities":[],"reason":"native_status_unavailable"}'
  fi
}
plg_host_capabilities_show() {
  display_language=en
  if [ "${HUMAN_COMMAND:-}" = vcord ] && [ "${VERBOSE:-0}" = 0 ]; then
    display_language=${LANG_CODE:-en}
  fi
  plg_host_capabilities_json "$1" | python3 -c '
import json,sys
v=json.load(sys.stdin)
for r in v.get("capabilities",[]):
 print("host_"+r["host"]+"_"+r["capability"]+": configuration="+r["configuration"]+" runtime="+r["runtime"]+" ("+r["reason"]+")")
for host,hint in dict((r["host"],r.get("activation")) for r in v.get("capabilities",[])).items():
 if hint:
  if sys.argv[1]=="zh":
   hint={
    "Confirm hooks are enabled in /hooks and load a new session after installation.": "请在 /hooks 中确认钩子已启用，安装后开启新会话。",
    "Open /hooks to review and trust these definitions; hooks must be enabled. Reload the host after installation.": "请在钩子设置中核对并信任这些定义（CLI 可用 /hooks），启用钩子后重新加载宿主。",
   }.get(hint,hint)
  print(host+": "+hint)
' "$display_language"
}
