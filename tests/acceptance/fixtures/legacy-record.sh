#!/bin/sh
# Test fixture only: write a record the way older installs did, with the frozen
# Python writer kept in tests/oracle/lib (the product no longer writes these).
#   legacy-record.sh <prefix> <workspace> text <summary>   a v2 (summary-only) capsule
#   legacy-record.sh <prefix> <workspace> fresh            a fresh-selection record
# Prints the writer's JSON result. The writer loads its modules from the
# prefix, so the oracle modules are placed beside the product ones there.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
prefix=$1
workspace=$2
kind=$3
lib=$prefix/bin/lib
for module in "$ROOT"/tests/oracle/lib/*; do
  name=${module##*/}
  [ -e "$lib/$name" ] || cp -R "$module" "$lib/$name"
done
# shellcheck disable=SC1091
. "$ROOT/tests/oracle/lib/plg-workspace-checkpoint.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/legacy-record.XXXXXX")
case "$kind" in
  text)
    printf '%s\n' "$4" >"$work/input"
    plg_workspace_checkpoint_op create "$prefix" "$workspace" "$work/input" "$work/out"
    ;;
  fresh)
    plg_workspace_checkpoint_op fresh_publish "$prefix" "$workspace" "$work/out"
    ;;
  *)
    echo "usage: legacy-record.sh <prefix> <workspace> text <summary> | fresh" >&2
    exit 2
    ;;
esac
cat "$work/out"
rm -rf "$work"
