#!/bin/sh
# Build a distributable release: one pack tarball + its SHA-256, ready to be
# attached to a GitHub release. The bootstrap `install.sh` downloads exactly
# these two files, verifies the digest, and runs the pack's own `install`.
#
#   scripts/make-release.sh --version <tag> [--native <cord-plg-native>] [--lang zh|en] [--out <dir>]
#
# Mac tarballs add release.json to the standalone pack, binding its source
# inventory and architecture pair. Publishing remains a separate step.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
VERSION=; NATIVE=; LANG_DEFAULT=; OUT=; RELEASE_BASE=
while [ $# -gt 0 ]; do
  case "$1" in
    --from) echo "Core --from is retired; use --native for the standalone pair" >&2; exit 2 ;;
    --version) [ $# -ge 2 ] || exit 2; VERSION=$2; shift 2 ;;
    --native) [ $# -ge 2 ] || exit 2; NATIVE=$2; shift 2 ;;
    --lang)
      case "${2:-}" in zh|en) LANG_DEFAULT=$2 ;; *) echo "--lang must be zh or en" >&2; exit 2 ;; esac
      shift 2 ;;
    --out) [ $# -ge 2 ] || exit 2; OUT=$2; shift 2 ;;
    --release-base) [ $# -ge 2 ] || exit 2; RELEASE_BASE=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$VERSION" ] || { echo "usage: make-release.sh --version <tag> [--native <cord-plg-native>] [--lang zh|en] [--out <dir>]" >&2; exit 2; }
case "$VERSION" in *[!A-Za-z0-9._-]*|"") echo "version must be [A-Za-z0-9._-]" >&2; exit 2 ;; esac
OUT=${OUT:-$ROOT/dist/$VERSION}
[ -e "$OUT" ] && { echo "FAIL: $OUT exists; refusing to overwrite" >&2; exit 1; }
mkdir -p "$OUT"
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/cord-plg-release.XXXXXX"); trap 'rm -rf "$STAGE"' EXIT
NAME=vcord-$VERSION
set -- --out "$STAGE/$NAME"
if [ -n "$NATIVE" ]; then set -- "$@" --native "$NATIVE"; fi
if [ -n "$LANG_DEFAULT" ]; then set -- "$@" --lang "$LANG_DEFAULT"; fi
sh "$ROOT/scripts/make-private-pack.sh" "$@" >/dev/null
PLATFORM=$(python3 - "$STAGE/$NAME" <<'PY'
import pathlib,platform,struct,sys
root=pathlib.Path(sys.argv[1])
if platform.system()!="Darwin":
    print(""); raise SystemExit(0)
cpus=[]
for binary in ("cord-plg-native","cord-plg-bootstrap"):
    raw=(root/"bin"/binary).read_bytes()
    if len(raw)<32 or raw[:4]!=b"\xcf\xfa\xed\xfe":
        raise SystemExit("FAIL: Mac pack requires a native Mach-O pair")
    cpus.append(struct.unpack_from("<I",raw,4)[0])
if cpus[0]!=cpus[1] or cpus[0] not in (0x01000007,0x0100000c):
    raise SystemExit("FAIL: Mac native/bootstrap architectures differ")
print("macos-"+{0x01000007:"x86_64",0x0100000c:"arm64"}[cpus[0]])
PY
)
if [ -n "$PLATFORM" ]; then
  mv "$STAGE/$NAME" "$STAGE/$NAME-$PLATFORM"
  NAME=$NAME-$PLATFORM
  python3 - "$ROOT" "$STAGE/$NAME" "$VERSION" "$PLATFORM" <<'PY'
import hashlib,json,pathlib,subprocess,sys
root,pack=map(pathlib.Path,sys.argv[1:3]); tag,platform=sys.argv[3:]
def digest(path): return "sha256:"+hashlib.sha256(path.read_bytes()).hexdigest()
def git(*args):
    top=subprocess.run(["git","-C",str(root),"rev-parse","--show-toplevel"],text=True,capture_output=True)
    if top.returncode or pathlib.Path(top.stdout.strip()).resolve()!=root.resolve():
        return None
    p=subprocess.run(["git","-C",str(root),*args],text=True,capture_output=True)
    return p.stdout.strip() if p.returncode==0 else None
inputs=[root/"rust/Cargo.toml",root/"rust/Cargo.lock",
        root/"scripts/build-native.sh",root/"scripts/publication-privacy.py",
        *sorted((root/"rust/src").rglob("*.rs"))]
dirty=git("status","--porcelain","--untracked-files=no")
manifest={"schema":"cord-mac-release/v1","tag":tag,"platform":platform,
          "source_revision":git("rev-parse","HEAD"),
          "source_tree":git("rev-parse","HEAD^{tree}"),
          "source_dirty":bool(dirty) if dirty is not None else None,
          "native_inputs":{str(p.relative_to(root)):digest(p) for p in inputs},
          "files":{str(p.relative_to(pack)):digest(p) for p in sorted(pack.rglob("*")) if p.is_file()}}
(pack/"release.json").write_text(json.dumps(manifest,sort_keys=True,indent=2)+"\n")
PY
fi
python3 "$ROOT/scripts/portable_archive.py" "$STAGE/$NAME" "$OUT/$NAME.tar.gz"
python3 - "$OUT/$NAME.tar.gz" >"$OUT/$NAME.tar.gz.sha256" <<'PY'
import hashlib,os,sys
p=sys.argv[1]; print(hashlib.sha256(open(p,"rb").read()).hexdigest()+"  "+os.path.basename(p))
PY
cp "$ROOT/install.sh" "$OUT/install.sh"
if [ -n "$RELEASE_BASE" ]; then
  python3 - "$OUT/install.sh" "$RELEASE_BASE" <<'PY'
import pathlib,re,sys
p=pathlib.Path(sys.argv[1]); base=sys.argv[2].rstrip("/")
if not re.fullmatch(r"https://[A-Za-z0-9._/-]+",base):
    raise SystemExit("FAIL: release base must be an HTTPS release path")
text=p.read_text()
text,count=re.subn(r"^DEFAULT_RELEASE_BASE=.*$", "DEFAULT_RELEASE_BASE='"+base+"'", text, flags=re.M)
if count!=1: raise SystemExit("FAIL: release base assignment missing")
p.write_text(text)
PY
fi
echo "PASS: release files in $OUT"
ls -la "$OUT" | awk 'NR>1{print "  "$5"\t"$9}'
echo "Core download files are assembled; this is not a complete published delivery."
echo "Mac users use one install entry; architecture packages are selected automatically."
echo "Before publishing '$VERSION', follow docs/distribution.md for source, hashes and Mac reception evidence."
echo "After those materials are available with the release, users can run:"
BASE=$(sed -n "s/^DEFAULT_RELEASE_BASE='\(.*\)'\$/\1/p" "$OUT/install.sh")
echo "  curl -fsSL $BASE/$VERSION/install.sh | sh -s -- $VERSION"
