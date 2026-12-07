#!/bin/sh
# Builder-only: compile and stage the native hot-path binary from local source.
# Cargo is forced offline; this script never downloads or publishes artifacts.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUT=

usage() {
  echo "Usage: scripts/build-native.sh --out <new-dir>" >&2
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
}

while [ $# -gt 0 ]; do
  case "$1" in
    --out)
      [ $# -ge 2 ] || usage
      OUT=$2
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
if [ -e "$OUT" ]; then
  echo "FAIL: output path already exists: $OUT" >&2
  echo "reason: refusing to overwrite or reuse an existing directory" >&2
  exit 1
fi

CARGO_WORKSPACE="$ROOT/rust"
# Preserve caller compiler arguments, but do not embed the builder's home,
# dependency cache or checkout path in published native strings/debug metadata.
CARGO_ENCODED_RUSTFLAGS=$(python3 "$ROOT/scripts/publication-privacy.py" rustflags --source "$ROOT")
export CARGO_ENCODED_RUSTFLAGS
CARGO_MESSAGES=$(
  cd "$CARGO_WORKSPACE" &&
    # CORD_NATIVE_FEATURES: test builds only (e.g. sqlite-session); the pack
    # ships the default feature set.
    cargo build --offline --locked --release --bins --message-format=json \
      ${CORD_NATIVE_FEATURES:+--features "$CORD_NATIVE_FEATURES"}
)
BUILT=$(printf '%s\n' "$CARGO_MESSAGES" | python3 -c '
import json
import sys

executables = []
for line in sys.stdin:
    if not line.strip():
        continue
    message = json.loads(line)
    target = message.get("target") or {}
    executable = message.get("executable")
    if (
        message.get("reason") == "compiler-artifact"
        and target.get("name") == "cord-plg-native"
        and executable
    ):
        executables.append(executable)

if len(executables) != 1:
    print(
        "FAIL: cargo reported %d cord-plg-native executables; expected exactly one"
        % len(executables),
        file=sys.stderr,
    )
    raise SystemExit(1)
print(executables[0])
')
check_native "$BUILT"
BOOTSTRAP_BUILT=$(printf '%s\n' "$CARGO_MESSAGES" | python3 -c '
import json,sys
paths=[m["executable"] for m in map(json.loads, filter(str.strip, sys.stdin))
       if m.get("reason")=="compiler-artifact"
       and m.get("target",{}).get("name")=="cord-plg-bootstrap" and m.get("executable")]
if len(paths)!=1: raise SystemExit("FAIL: expected exactly one bootstrap executable")
print(paths[0])
')
BOOTSTRAP_VERSION=$("$BOOTSTRAP_BUILT" --version) || exit 1
case "$BOOTSTRAP_VERSION" in
  "cord-plg-bootstrap "*) ;;
  *) echo "FAIL: unexpected bootstrap identity" >&2; exit 1 ;;
esac

PARENT=$(dirname -- "$OUT")
mkdir -p "$PARENT"
STAGE=$(mktemp -d "$PARENT/.cord-plg-native.XXXXXX")
cleanup() {
  if [ -n "${STAGE:-}" ] && [ -d "$STAGE" ]; then
    rm -rf "$STAGE"
  fi
  return 0
}
trap cleanup EXIT HUP INT TERM

cp "$BUILT" "$STAGE/cord-plg-native"
chmod +x "$STAGE/cord-plg-native"
sha256_file "$STAGE/cord-plg-native" >"$STAGE/cord-plg-native.sha256"
check_native "$STAGE/cord-plg-native"
cp "$BOOTSTRAP_BUILT" "$STAGE/cord-plg-bootstrap"
chmod +x "$STAGE/cord-plg-bootstrap"
sha256_file "$STAGE/cord-plg-bootstrap" >"$STAGE/cord-plg-bootstrap.sha256"
python3 "$ROOT/scripts/publication-privacy.py" scan --root "$STAGE"

[ ! -e "$OUT" ] || {
  echo "FAIL: output path appeared during build: $OUT" >&2
  exit 1
}
mv "$STAGE" "$OUT"
STAGE=

echo "PASS: native binary at $OUT/cord-plg-native"
echo "sha256: $(cat "$OUT/cord-plg-native.sha256")"
