#!/bin/sh
# One-line install: make-release.sh produces pack tarball + sha256 + bootstrap;
# install.sh downloads, verifies the digest, and runs the pack's own installer.
# A digest mismatch refuses before anything is unpacked or installed.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=${PLG_RELEASE_EVIDENCE:-$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/beta1-one-line.XXXXXX")")}
mkdir -p "$BOX"
[ -n "${PLG_RELEASE_EVIDENCE:-}" ] || trap 'rm -rf "$BOX"' EXIT
SYSTEM_PATH=/usr/bin:/bin:/usr/sbin:/sbin
NATIVE=${PLG_TEST_NATIVE_DIR:?run through tests/acceptance/run.sh}/cord-plg-native
ok=0; bad=0
check() { n=$1; shift; if "$@"; then printf 'ok %s\n' "$n"; ok=$((ok+1)); else printf 'not ok %s\n' "$n" >&2; bad=$((bad+1)); fi; }

sh "$ROOT/scripts/make-release.sh" --native "$NATIVE" --version v0.0.0-test --lang en --out "$BOX/rel" >"$BOX/rel.out" 2>&1
ARCHIVE=$(find "$BOX/rel" -maxdepth 1 -name "*.tar.gz" -type f)
NAME=$(basename "$ARCHIVE" .tar.gz)
check release_builds grep -q '^PASS' "$BOX/rel.out"
check release_has_three_files sh -c 'test -f "$1/$2.tar.gz" && test -f "$1/$2.tar.gz.sha256" && test -x "$1/install.sh"' _ "$BOX/rel" "$NAME"
check release_digest_matches sh -c 'cd "$1" && test "$(python3 -c "import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],\"rb\").read()).hexdigest())" $2.tar.gz)" = "$(cut -d" " -f1 $2.tar.gz.sha256)"' _ "$BOX/rel" "$NAME"
check release_refuses_overwrite sh -c '! sh "$1/scripts/make-release.sh" --native "$2" --version v0.0.0-test --out "$3/rel" >/dev/null 2>&1' _ "$ROOT" "$NATIVE" "$BOX"
check release_rejects_core sh -c '! sh "$1/scripts/make-release.sh" --from /not/a/core --version v0.0.0-test --out "$2/core" >/dev/null 2>&1 && ! test -e "$2/core"' _ "$ROOT" "$BOX"

# One production reception per runtime architecture: download, MCP continuation,
# failure controls, export/independent consumer, upgrade and backup/uninstall.
python3 -B "$ROOT/tests/acceptance/mac-release-reception.py" \
  --release "$BOX/rel" --tag v0.0.0-test --out "$BOX/reception"
check complete_release_reception test -s "$BOX/reception/report.json"

# argument hygiene
set +e
sh "$BOX/rel/install.sh" >"$BOX/noarg.out" 2>&1; n_ec=$?
sh "$BOX/rel/install.sh" 'v1;rm' >"$BOX/badtag.out" 2>&1; b_ec=$?
set -e
check no_tag_is_usage test "$n_ec" -eq 2
check bad_tag_rejected test "$b_ec" -eq 2
check bootstrap_names_no_host sh -c '! grep -Eiq "codex|grok|claude|chatgpt" "$1"' _ "$ROOT/install.sh"

printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
