#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/write-time-readers.XXXXXX")
trap 'rm -rf "$BOX"' EXIT
PREFIX="$BOX/prefix"
mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=reader-scale\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
python3 -B "$ROOT/tests/acceptance/fixtures/write_time_readers.py" "$BOX"
