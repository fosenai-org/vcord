#!/bin/sh
# Private explicit-fresh navigation selection. It is not a checkpoint or Core truth.
# shellcheck disable=SC2148

plg_workspace_fresh_selection_publish() { plg_workspace_checkpoint_op fresh_publish "$1" "$2" "$3"; }
plg_workspace_fresh_selection_inspect() {
  if [ -n "${CORD_PLG_RESOLVED:-}" ] && [ -f "$CORD_PLG_RESOLVED/resolve.json" ]; then
    [ "$3" = "$CORD_PLG_RESOLVED/fresh.json" ] || { [ -f "$CORD_PLG_RESOLVED/fresh.json" ] && cp "$CORD_PLG_RESOLVED/fresh.json" "$3"; }
    plg_workspace_resolved_replay fresh_inspect; return $?
  fi
  plg_workspace_checkpoint_op fresh_inspect "$1" "$2" "$3"
}
plg_workspace_fresh_selection_is_active() {
  if [ -n "${CORD_PLG_RESOLVED:-}" ] && [ -f "$CORD_PLG_RESOLVED/resolve.json" ]; then
    plg_workspace_resolved_replay fresh_active; return $?
  fi
  plg_workspace_checkpoint_op fresh_active "$1" "${2:-$PWD}"
}
