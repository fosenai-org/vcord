#!/bin/sh
# Local submit/query/cancel use the existing native executor and source journal.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(mktemp -d "${TMPDIR:-/tmp}/local-verification.XXXXXX")
BOX=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$BOX")
PREFIX="$BOX/prefix"; mkdir -p "$PREFIX/home"
. "$ROOT/tests/acceptance/lib/prefix.sh"
plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=local-verification\n' > "$PREFIX/owner"
plg_prefix_manifest "$PREFIX"
python3 -B "$ROOT/tests/acceptance/local-verification.py" "$BOX"
