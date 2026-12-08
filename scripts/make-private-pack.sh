#!/bin/sh
# Builder-only: assemble a private first-run pack. Does not publish or git-add binaries.
set -eu

OUT=
NATIVE=
LANG_DEFAULT=auto
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

usage() {
  echo "Usage: scripts/make-private-pack.sh --out <new-dir> [--native <cord-plg-native>] [--lang zh|en]" >&2
  exit 2
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    line=$(LC_ALL=C sha256sum "$1") || return 1
  elif command -v shasum >/dev/null 2>&1; then
    line=$(LC_ALL=C shasum -a 256 "$1") || return 1
  else
    echo "FAIL: no SHA-256 tool found (need sha256sum or shasum)" >&2
    return 1
  fi
  digest=${line%% *}
  case "$digest" in
    *[!0-9a-f]*|"")
      echo "FAIL: SHA-256 tool returned an invalid digest" >&2
      return 1
      ;;
  esac
  [ "${#digest}" -eq 64 ] || {
    echo "FAIL: SHA-256 tool returned an invalid digest length" >&2
    return 1
  }
  printf '%s\n' "$digest"
}

check_native() {
  candidate=$1
  [ -f "$candidate" ] || {
    echo "FAIL: native binary not found: $candidate" >&2
    return 1
  }
  [ -x "$candidate" ] || {
    echo "FAIL: native binary is not executable: $candidate" >&2
    return 1
  }
  version=$(
    "$candidate" --version 2>/dev/null
  ) || {
    echo "FAIL: native binary cannot run on this host: $candidate" >&2
    return 1
  }
  case "$version" in
    "cord-plg-native "*) ;;
    *)
      echo "FAIL: unexpected native binary identity: $version" >&2
      return 1
      ;;
  esac
  # A version/hash identifies bytes, not this product's admission semantics.
  # Reject pre-retirement binaries instead of relabeling them as standalone.
  profile=$("$candidate" --product-profile 2>/dev/null) || {
    echo "FAIL: native lacks the standalone product protocol; rebuild it" >&2
    return 1
  }
  [ "$profile" = standalone-v1 ] || {
    echo "FAIL: incompatible native product protocol: $profile" >&2
    return 1
  }
}

while [ $# -gt 0 ]; do
  case "$1" in
    --from)
      echo "FAIL: Core packs are retired; --from is no longer supported" >&2
      exit 2 ;;
    --out)
      [ $# -ge 2 ] || usage
      OUT=$2
      shift 2
      ;;
    --native)
      [ $# -ge 2 ] || usage
      NATIVE=$2
      shift 2
      ;;
    --lang)
      [ $# -ge 2 ] || usage
      case "$2" in zh|en) LANG_DEFAULT=$2 ;; *) usage ;; esac
      shift 2
      ;;
    -h|--help)
      usage
      ;;
    *)
      usage
      ;;
  esac
done

[ -n "$OUT" ] || usage

OUT=$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$OUT")
if [ -e "$OUT" ]; then
  echo "FAIL: output path already exists: $OUT" >&2
  echo "reason: refusing to overwrite or reuse an existing directory" >&2
  exit 1
fi

for notice in LICENSE NOTICE THIRD_PARTY_NOTICES.txt; do
  [ -s "$ROOT/$notice" ] && [ ! -L "$ROOT/$notice" ] || {
    echo "FAIL: required distribution notice is missing or unsafe: $notice" >&2
    exit 1
  }
done

NATIVE_STAGE=
cleanup() {
  if [ -n "${NATIVE_STAGE:-}" ] && [ -d "$NATIVE_STAGE" ]; then
    rm -rf "$NATIVE_STAGE"
  fi
  return 0
}
trap cleanup EXIT HUP INT TERM
if [ -z "$NATIVE" ]; then
  NATIVE_STAGE=$(mktemp -d "${TMPDIR:-/tmp}/cord-plg-native-pack.XXXXXX")
  sh "$ROOT/scripts/build-native.sh" --out "$NATIVE_STAGE/output"
  NATIVE="$NATIVE_STAGE/output/cord-plg-native"
fi
check_native "$NATIVE"
BOOTSTRAP=$(dirname -- "$NATIVE")/cord-plg-bootstrap
[ -f "$BOOTSTRAP" ] && [ ! -L "$BOOTSTRAP" ] && [ -x "$BOOTSTRAP" ] || {
  echo "FAIL: native artifact must have its adjacent cord-plg-bootstrap; rebuild the pair" >&2
  exit 1
}
BOOTSTRAP_VERSION=$("$BOOTSTRAP" --version) || exit 1
case "$BOOTSTRAP_VERSION" in
  "cord-plg-bootstrap "*) ;;
  *) echo "FAIL: bootstrap cannot run on this host" >&2; exit 1 ;;
esac

mkdir -p "$OUT/bin"
for notice in LICENSE NOTICE THIRD_PARTY_NOTICES.txt; do
  cp "$ROOT/$notice" "$OUT/$notice"
done
cp "$ROOT/install" "$OUT/install"
cp "$ROOT/bin/cord-plg" "$OUT/bin/cord-plg"
cp "$NATIVE" "$OUT/bin/cord-plg-native"
chmod +x "$OUT/bin/cord-plg-native"
sha256_file "$OUT/bin/cord-plg-native" >"$OUT/bin/cord-plg-native.sha256"
cp "$BOOTSTRAP" "$OUT/bin/cord-plg-bootstrap"
chmod +x "$OUT/bin/cord-plg-bootstrap"
sha256_file "$OUT/bin/cord-plg-bootstrap" >"$OUT/bin/cord-plg-bootstrap.sha256"
mkdir -p "$OUT/bin/lib"
# Explicit runtime surface: adding an experiment or oracle under lib must not
# silently ship it. Native owns checkpoint/session decisions; these files are
# the remaining transport, installer, management and gate entry points.
for module in \
  plg-checkpoint-store-probe.py \
  plg-command-shim.sh \
  plg-gate.py \
  plg-ledger.sh \
  plg-loading-point-projection.sh \
  plg-memory-gc.py \
  plg-memory.sh \
  plg-native-dispatch.sh \
  plg-prefix-ownership.sh \
  plg-skill-projection.sh \
  plg_host_toml.py \
  plg-store-query.py; do
  [ -s "$ROOT/bin/lib/$module" ] && [ ! -L "$ROOT/bin/lib/$module" ] || {
    echo "FAIL: runtime module is missing or unsafe: $module" >&2
    exit 1
  }
  cp "$ROOT/bin/lib/$module" "$OUT/bin/lib/$module"
done
mkdir -p "$OUT/bin/policies"
cp "$ROOT/bin/policies/"*.json "$OUT/bin/policies/"
mkdir -p "$OUT/bin/verifiers"
cp "$ROOT/bin/verifiers/"*.json "$OUT/bin/verifiers/"
mkdir -p "$OUT/bin/workflows"
cp "$ROOT/bin/workflows/coding-v0.json" "$OUT/bin/workflows/"
cp "$ROOT/bin/workflows/verified-task-v0.json" "$OUT/bin/workflows/"
cp "$ROOT/bin/workflows/reviewed-task-v0.json" "$OUT/bin/workflows/"
cp "$ROOT/bin/workflows/final-task-v0.json" "$OUT/bin/workflows/"
cp "$ROOT/bin/workflows/current-requirements-v0.json" "$OUT/bin/workflows/"
cp "$ROOT/bin/workflows/delivery-stage-v0.json" "$OUT/bin/workflows/"
mkdir -p "$OUT/bin/adapters/loading-points"
cp "$ROOT/bin/adapters/loading-points/"*.json "$OUT/bin/adapters/loading-points/"
python3 -c 'import json,sys; json.dump({"kind":"cord-plg-product-profile","version":1,"profile":"standalone-v1"},open(sys.argv[1],"w"),sort_keys=True)' "$OUT/product-profile.json"
cp "$ROOT/docs/standalone-install.md" "$OUT/使用手册.md"
chmod +x "$OUT/install" "$OUT/bin/cord-plg" "$OUT/bin/cord-plg-native"
if [ "$LANG_DEFAULT" != auto ]; then
  python3 -c 'import json,sys; json.dump({"lang": sys.argv[1]}, open(sys.argv[2],"w"))' "$LANG_DEFAULT" "$OUT/ui.json"
fi

if [ "$LANG_DEFAULT" = zh ]; then
  cat >"$OUT/README.txt" <<'EOF'
请运行：

    ./install

这是 vcord 的独立安装包。
不会启动网络或真实任务。

新安装请使用新的空目录；已有安装仅能在安装器持有的目录上升级：

    ./install --prefix <目录>

升级保留用户状态并备份旧产品；外来或不安全的目录会拒绝。
先阅读包内《使用手册.md》，核对平台和升级限制。
EOF
else
  cat >"$OUT/README.txt" <<'EOF'
Run this:

    ./install

This is the standalone vcord installer.
It does not start a network or a new task.

Use a new empty directory for a first installation. Upgrade only an installer-owned prefix:

    ./install --prefix <directory>

Upgrades preserve user state and back up the old product. Foreign or unsafe directories are refused.
Read the included 使用手册.md for platform and upgrade limits first.
EOF
fi

cat >>"$OUT/README.txt" <<'EOF'

./install --lang en   English
./install --lang zh   中文
With no preference, vcord uses LC_ALL, LC_MESSAGES, then LANG (English if unset).
未指定偏好时跟随终端语系；没有语系变量时使用英文。
EOF

# Externally supplied natives also pass the byte-level publication check.
# Remapping alone cannot sanitize arbitrary source literals or linker metadata.
python3 "$ROOT/scripts/publication-privacy.py" scan --root "$OUT"
echo "PASS: private pack at $OUT"
echo "User command: $OUT/install"
echo "lang: $LANG_DEFAULT"
echo "profile: standalone-v1"
