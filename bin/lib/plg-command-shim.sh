#!/bin/sh
# Installer-owned user command shim.  It owns no Cord state or authority.

plg_shim_preflight() {
  python3 -S - "$@" <<'PY'
import json
import os
import stat
import subprocess
import sys

home, path, prefix, manifest = sys.argv[1:]
home = os.path.abspath(home)
home_real = os.path.realpath(home)
prefix = os.path.abspath(prefix)
if not os.path.isdir(home_real):
    raise SystemExit(1)

path_entries = {os.path.abspath(entry) for entry in path.split(os.pathsep) if entry}
try:
    resolved = subprocess.check_output(
        ["/bin/sh", "-c", "command -v cord-plg"],
        env={"PATH": path},
        stderr=subprocess.DEVNULL,
        text=True,
    ).strip()
except (OSError, subprocess.CalledProcessError):
    resolved = ""
for rel in (".local/bin", ".npm-global/bin"):
    candidate = os.path.join(home, rel)
    if candidate not in path_entries:
        continue
    try:
        info = os.lstat(candidate)
    except OSError:
        continue
    if (stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode)
            or info.st_uid != os.getuid() or info.st_mode & 0o022
            or not os.access(candidate, os.W_OK | os.X_OK)):
        continue
    candidate_real = os.path.realpath(candidate)
    if (candidate_real != os.path.join(home_real, rel)
            or os.path.commonpath((home_real, candidate_real)) != home_real):
        continue
    shim = os.path.join(candidate, "cord-plg")
    target = os.path.join(prefix, "bin", "cord-plg")
    if resolved and os.path.abspath(resolved) != shim:
        raise SystemExit(1)
    if os.path.lexists(shim):
        try:
            with open(manifest) as source:
                old = json.load(source)
            owned = (old.get("command_shim_locator") == shim
                     and old.get("command_shim_target") == target
                     and os.path.islink(shim)
                     and os.readlink(shim) == target)
        except (OSError, ValueError):
            owned = False
        if not owned:
            continue
    print(shim)
    print(target)
    raise SystemExit(0)
raise SystemExit(1)
PY
}

plg_shim_publish_verify() {
  python3 -S - "$@" <<'PY'
import os
import stat
import sys

shim, target = sys.argv[1:3]
try:
    target_info = os.stat(target)
except OSError:
    raise SystemExit(1)
if not stat.S_ISREG(target_info.st_mode):
    raise SystemExit(1)
if os.path.lexists(shim):
    if not (os.path.islink(shim) and os.readlink(shim) == target):
        raise SystemExit(1)
else:
    os.symlink(target, shim)
PY
  # This fault is reachable only through the explicit --dev-fixture install
  # path; production invocation never supplies this third argument.
  [ "${3:-}" != fixture-fail-after-publish ] || return 1
  resolved=$(env PATH="$PATH" sh -c 'command -v cord-plg' 2>/dev/null || true)
  python3 -S - "$resolved" "$1" <<'PY'
import os
import sys

raise SystemExit(0 if sys.argv[1] and os.path.abspath(sys.argv[1]) == os.path.abspath(sys.argv[2]) else 1)
PY
  [ $? -eq 0 ] && [ "$(readlink "$1" 2>/dev/null || true)" = "$2" ]
}

plg_shim_remove_exact() {
  [ -L "$1" ] && [ "$(readlink "$1" 2>/dev/null || true)" = "$2" ] && rm -- "$1"
}

plg_shim_manifest_owned() {
  python3 -S - "$@" <<'PY'
import json
import os
import sys

prefix, manifest = sys.argv[1:]
try:
    with open(manifest) as source:
        value = json.load(source)
    shim = value["command_shim_locator"]
    target = value["command_shim_target"]
except (OSError, ValueError, KeyError, TypeError):
    raise SystemExit(1)
expected = os.path.join(os.path.abspath(prefix), "bin", "cord-plg")
if not isinstance(shim, str) or not isinstance(target, str) or target != expected:
    raise SystemExit(1)
if not (os.path.islink(shim) and os.readlink(shim) == target):
    raise SystemExit(1)
print(shim)
print(target)
PY
}

# The primary user command.  It is a second exact symlink to the same installed
# entry, next to the cord-plg shim; cord-plg stays as the compatible name.
PLG_PRIMARY_COMMAND=vcord

# Prints the primary shim path for the directory the cord-plg shim uses.
# Exit 2: the name is taken by something this installer did not record.
plg_primary_shim_preflight() {
  python3 -S - "$PLG_PRIMARY_COMMAND" "$@" <<'PY'
import json
import os
import subprocess
import sys

name, path, shim, target, manifest = sys.argv[1:]
primary = os.path.join(os.path.dirname(os.path.abspath(shim)), name)
try:
    resolved = subprocess.check_output(
        ["/bin/sh", "-c", 'command -v "$1"', "sh", name],
        env={"PATH": path},
        stderr=subprocess.DEVNULL,
        text=True,
    ).strip()
except (OSError, subprocess.CalledProcessError):
    resolved = ""
if resolved and os.path.abspath(resolved) != primary:
    print(os.path.abspath(resolved))
    raise SystemExit(2)
if os.path.lexists(primary):
    try:
        with open(manifest) as source:
            old = json.load(source)
        owned = (old.get("primary_command_locator") == primary
                 and old.get("primary_command_target") == target
                 and os.path.islink(primary)
                 and os.readlink(primary) == target)
    except (OSError, ValueError):
        owned = False
    if not owned:
        print(primary)
        raise SystemExit(2)
print(primary)
PY
}

plg_primary_shim_publish_verify() {
  python3 -S - "$PLG_PRIMARY_COMMAND" "$PATH" "$@" <<'PY'
import os
import stat
import subprocess
import sys

name, path, shim, target = sys.argv[1:5]
try:
    if not stat.S_ISREG(os.stat(target).st_mode):
        raise SystemExit(1)
except OSError:
    raise SystemExit(1)
if os.path.lexists(shim):
    if not (os.path.islink(shim) and os.readlink(shim) == target):
        raise SystemExit(1)
else:
    os.symlink(target, shim)
try:
    resolved = subprocess.check_output(
        ["/bin/sh", "-c", 'command -v "$1"', "sh", name],
        env={"PATH": path},
        stderr=subprocess.DEVNULL,
        text=True,
    ).strip()
except (OSError, subprocess.CalledProcessError):
    resolved = ""
raise SystemExit(0 if resolved and os.path.abspath(resolved) == os.path.abspath(shim) else 1)
PY
}

# Prints the recorded primary shim and its target.  Exit 3: this install
# recorded none (installed before the primary command existed).  Exit 1: it
# recorded one and the link is missing or was changed.
plg_primary_shim_manifest_owned() {
  python3 -S - "$PLG_PRIMARY_COMMAND" "$@" <<'PY'
import json
import os
import sys

name, prefix, manifest = sys.argv[1:]
try:
    with open(manifest) as source:
        value = json.load(source)
except (OSError, ValueError):
    raise SystemExit(1)
if not isinstance(value, dict):
    raise SystemExit(1)
if "primary_command_locator" not in value and "primary_command_target" not in value:
    raise SystemExit(3)
shim, target = value.get("primary_command_locator"), value.get("primary_command_target")
beside = value.get("command_shim_locator")
expected = os.path.join(os.path.abspath(prefix), "bin", "cord-plg")
if (not isinstance(shim, str) or not isinstance(target, str) or target != expected
        or not isinstance(beside, str)
        or shim != os.path.join(os.path.dirname(beside), name)):
    raise SystemExit(1)
if not (os.path.islink(shim) and os.readlink(shim) == target):
    raise SystemExit(1)
print(shim)
print(target)
PY
}

# Looks for an install other than the one given: where a user command in PATH
# leads, and where the hosts under HOME are registered to run.  A host's MCP
# server names its program in a command field, read as a whole path; a hook
# counts only when its shell line runs an install's program as a hook.  Prints
# two lines, a word and a path: "owned" is an install this installer made,
# "unverified" is a registered place that is not one (gone, incomplete, or
# someone else's), "unreadable" is a host file that registers the server in a
# way this cannot read.  Exit 1: nothing points elsewhere.
plg_install_elsewhere() {
  local_status=0
  python3 -I -S -B - "${SCRIPT_DIR:-${5%/adapters/loading-points}}/lib" "$PLG_PRIMARY_COMMAND" "$@" <<'PY' || local_status=$?
import glob
import json
import os
import re
import shlex
import subprocess
import sys

sys.path.insert(0, sys.argv[1])
from plg_host_toml import toml_commands

primary, path, prefix, owner_name, home, adapters = sys.argv[2:]
prefix = os.path.realpath(prefix)
found = []
unreadable = []


def install_of(program):
    directory, name = os.path.split(program or "")
    if os.path.isabs(directory) and os.path.basename(directory) == "bin" and name in ("cord-plg", "cord-plg-native", "cord-plg-bootstrap"):
        return os.path.dirname(directory)
    return None


def note(directory):
    if directory and os.path.realpath(directory) != prefix and directory not in found:
        found.append(directory)


for name in (primary, "cord-plg"):
    try:
        resolved = subprocess.check_output(
            ["/bin/sh", "-c", 'command -v "$1"', "sh", name],
            env={"PATH": path},
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        continue
    if resolved and os.path.islink(resolved) and os.path.basename(os.readlink(resolved)) == "cord-plg":
        note(install_of(os.readlink(resolved)))


def hook_program(line):
    try:
        words = shlex.split(line)
    except ValueError:
        return None
    if words and words[0] in ("env", "/usr/bin/env"):
        words = words[1:]
        while words and re.match(r"[A-Za-z_][A-Za-z0-9_]*=", words[0]):
            words = words[1:]
    rest = words[1:]
    as_hook = rest[:2] == ["start", "--hook"] or rest[:1] == ["hook"] or any(
        rest[i : i + 2] == ["--mode", "hook"] for i in range(len(rest)))
    return words[0] if words and as_hook else None


def json_servers(text, root_key):
    servers = json.loads(text).get(root_key)
    for server in servers.values() if isinstance(servers, dict) else ():
        if isinstance(server, dict) and isinstance(server.get("command"), str):
            yield server["command"]


def json_hooks(text, root_key):
    events = json.loads(text).get(root_key)
    for entries in events.values() if isinstance(events, dict) else ():
        for entry in entries if isinstance(entries, list) else ():
            for handler in (entry.get("hooks") if isinstance(entry, dict) else None) or ():
                if isinstance(handler, dict) and isinstance(handler.get("command"), str):
                    yield handler["command"]


for descriptor in sorted(glob.glob(os.path.join(adapters, "*.json"))):
    try:
        with open(descriptor, encoding="utf-8") as source:
            host = json.load(source)
    except (OSError, ValueError):
        continue
    if not isinstance(host, dict) or not os.path.isdir(os.path.join(home, str(host.get("home_dir", "")))):
        continue
    for part in ("mcp", "hook"):
        declared = host.get(part) if isinstance(host.get(part), dict) else {}
        if not isinstance(declared.get("file"), str):
            continue
        name = os.path.join(home, declared["file"])
        try:
            with open(name, encoding="utf-8") as source:
                text = source.read()
        except (OSError, UnicodeDecodeError):
            continue
        kind = declared.get("format")
        try:
            if kind == "json-mcp-servers":
                programs = list(json_servers(text, declared.get("root_key", "mcpServers")))
            elif kind == "toml-mcp-servers":
                programs = [program for server in [declared.get("server"), *declared.get("earlier_servers", [])]
                            for program in toml_commands(text, [declared.get("table", "mcp_servers")], server)]
            elif kind == "json-hooks":
                programs = [hook_program(line) for line in json_hooks(text, declared.get("root_key", "hooks"))]
            elif kind == "toml-hooks":
                programs = [hook_program(line) for line in toml_commands(text, ["hooks"]) if line]
            else:
                programs = []
        except (ValueError, AttributeError):
            continue
        if kind == "toml-mcp-servers" and None in programs:
            unreadable.append(name)
        for program in programs:
            note(install_of(program))

unverified = None
for directory in found:
    try:
        with open(os.path.join(directory, "owner"), encoding="utf-8") as source:
            owned = "installer=" + owner_name in source.read()
    except (OSError, UnicodeDecodeError):
        owned = False
    if owned and not os.path.islink(directory):
        print("owned")
        print(directory)
        raise SystemExit(0)
    unverified = unverified or directory
for word, where in (("unverified", unverified), ("unreadable", (unreadable or [None])[0])):
    if where:
        print(word)
        print(where)
        raise SystemExit(0)
raise SystemExit(3)  # No registration points elsewhere.
PY
  case "$local_status" in 0) return 0 ;; 3) return 1 ;; *) return 2 ;; esac
}
