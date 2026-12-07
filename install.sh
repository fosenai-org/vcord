#!/bin/sh
# vcord one-line bootstrap.
#
#   curl -fsSL https://github.com/fosenai-org/vcord/releases/download/<tag>/install.sh | sh -s -- <tag>
#
# What it does, and nothing more:
#   1. select the Mac hardware architecture (including a Rosetta terminal),
#      use the matching archive + .sha256 next to this script if present,
#      otherwise download them from that release
#   2. verify the digest (refuse on mismatch)
#   3. check the pair and inventory before unpacking or running ./install
# It does not touch PATH, does not use any cord already on PATH, and leaves
# every safety check to the installer. Set CORD_PLG_RELEASE_BASE to point at a
# mirror; set CORD_PLG_KEEP_PACK=1 to keep the unpacked pack.
set -eu

TAG=${1:-}
[ -n "$TAG" ] || { echo "usage: install.sh <release-tag> [installer args…]" >&2; exit 2; }
shift
case "$TAG" in *[!A-Za-z0-9._-]*) echo "bad tag" >&2; exit 2 ;; esac
DEFAULT_RELEASE_BASE='https://github.com/fosenai-org/vcord/releases/download'
BASE=${CORD_PLG_RELEASE_BASE:-$DEFAULT_RELEASE_BASE/$TAG}
NAME=vcord-$TAG
PLATFORM=
case "$(uname -s)" in
  Darwin)
    ARCH=$(uname -m)
    # A translated shell can report x86_64 on Apple Silicon. The hardware
    # capability also covers a native sysctl child of a translated terminal.
    TRANSLATED=$(sysctl -in sysctl.proc_translated 2>/dev/null || true)
    ARM_CAPABLE=$(sysctl -in hw.optional.arm64 2>/dev/null || true)
    if [ "$TRANSLATED" = 1 ] || [ "$ARM_CAPABLE" = 1 ]; then ARCH=arm64; fi
    case "$ARCH" in
      arm64|x86_64) PLATFORM=macos-$ARCH ;;
      *) echo "vcord: unsupported Mac architecture: $ARCH" >&2; exit 1 ;;
    esac
    NAME=$NAME-$PLATFORM
    echo "vcord: selected $PLATFORM"
    ;;
  Linux) ;; # Linux packs carry no platform suffix.
  *) echo "vcord: unsupported operating system" >&2; exit 1 ;;
esac
command -v curl >/dev/null 2>&1 || { echo "curl is required" >&2; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "python3 is required" >&2; exit 1; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/vcord-bootstrap.XXXXXX")
cleanup() { [ "${CORD_PLG_KEEP_PACK:-0}" = 1 ] || rm -rf "$WORK"; }
trap cleanup EXIT
chmod 700 "$WORK"

# A pack already sitting next to this script (e.g. from `gh release download`
# on a private repository) is used as-is; otherwise download from the release.
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" 2>/dev/null && pwd || true)
if [ -n "$HERE" ] && [ -f "$HERE/$NAME.tar.gz" ] && [ -f "$HERE/$NAME.tar.gz.sha256" ]; then
  echo "vcord: using $HERE/$NAME.tar.gz"
  cp "$HERE/$NAME.tar.gz" "$WORK/$NAME.tar.gz"
  cp "$HERE/$NAME.tar.gz.sha256" "$WORK/$NAME.tar.gz.sha256"
else
  echo "vcord: downloading $NAME.tar.gz"
  curl -fsSL --connect-timeout 30 --max-time 180 -o "$WORK/$NAME.tar.gz" "$BASE/$NAME.tar.gz"
  curl -fsSL --connect-timeout 30 --max-time 180 -o "$WORK/$NAME.tar.gz.sha256" "$BASE/$NAME.tar.gz.sha256"
fi
python3 - "$WORK/$NAME.tar.gz" "$WORK/$NAME.tar.gz.sha256" "$NAME" "$TAG" "$PLATFORM" "$WORK" <<'PY'
import hashlib,json,pathlib,struct,sys,tarfile
p,s,name,tag,platform,work=sys.argv[1:]
def refuse(message):
    raise SystemExit("vcord: "+message+"; refusing to install")
sidecar=pathlib.Path(s).read_text(encoding="utf-8").split()
if len(sidecar)!=2 or sidecar[1]!=name+".tar.gz":
    refuse("invalid archive digest file")
want=sidecar[0].lower()
if len(want)!=64 or any(c not in "0123456789abcdef" for c in want):
    refuse("invalid archive digest")
got=hashlib.sha256(pathlib.Path(p).read_bytes()).hexdigest()
if want!=got:
    refuse("digest mismatch")
print("vcord: digest verified "+got[:16]+"…")
with tarfile.open(p,"r:gz") as archive:
    members=archive.getmembers()
    seen=set(); files={}
    for member in members:
        parts=pathlib.PurePosixPath(member.name).parts
        if (not parts or parts[0]!=name or ".." in parts or
                member.name.startswith("/") or "/".join(parts) in seen or
                not (member.isfile() or member.isdir()) or member.mode & 0o7000):
            refuse("unsafe or duplicate archive member")
        seen.add("/".join(parts))
        if member.isfile(): files["/".join(parts[1:])]=member
    if "install" not in files or not files["install"].mode & 0o111:
        refuse("pack has no executable install entry")
    if platform:
        if "release.json" not in files:
            refuse("Mac release manifest missing")
        manifest=json.load(archive.extractfile(files["release.json"]))
        if (manifest.get("schema")!="cord-mac-release/v1" or
                manifest.get("tag")!=tag or manifest.get("platform")!=platform):
            refuse("release version/platform mismatch")
        expected=manifest.get("files")
        if not isinstance(expected,dict) or set(expected)!=set(files)-{"release.json"}:
            refuse("release inventory mismatch")
        for path, digest in expected.items():
            raw=archive.extractfile(files[path]).read()
            if digest!="sha256:"+hashlib.sha256(raw).hexdigest():
                refuse("release file digest mismatch: "+path)
        cpu={"macos-x86_64":0x01000007,"macos-arm64":0x0100000c}[platform]
        for binary in ("cord-plg-native","cord-plg-bootstrap"):
            key="bin/"+binary
            if key not in files or not files[key].mode & 0o111:
                refuse("missing executable native pair")
            raw=archive.extractfile(files[key]).read()
            if (len(raw)<32 or raw[:4]!=b"\xcf\xfa\xed\xfe" or
                    struct.unpack_from("<I",raw,4)[0]!=cpu or
                    struct.unpack_from("<I",raw,12)[0]!=2):
                refuse("native pair architecture mismatch")
            side=key+".sha256"
            if side not in files or archive.extractfile(files[side]).read().decode().strip()!=hashlib.sha256(raw).hexdigest():
                refuse("native pair digest mismatch")
        print("vcord: release inventory and native pair verified")
    # Only checked regular files/directories in the expected root reach this
    # extraction. No downloaded code runs until all checks above have passed.
    archive.extractall(work, members=members)
PY
[ -x "$WORK/$NAME/install" ] || { echo "vcord: pack has no install entry" >&2; exit 1; }
echo "vcord: running the pack installer"
# not exec: the trap must still remove the unpacked pack afterwards
set +e
"$WORK/$NAME/install" "$@"
rc=$?
set -e
exit "$rc"
