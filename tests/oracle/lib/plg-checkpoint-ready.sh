#!/bin/sh
# Single required-module check for B2-B. Sourced by checkpoint/start and doctor.
# Does not copy compiler decisions.
# shellcheck disable=SC2148

plg_checkpoint_load() {
  _plg_ck_bin=$1
  _plg_ck_lib=${_plg_ck_bin}/lib
  [ -n "$_plg_ck_bin" ] && [ -d "$_plg_ck_lib" ] || return 1
  for _plg_ck_name in \
    plg-shell-command.sh \
    plg-workspace-checkpoint.sh \
    plg-checkpoint-store-probe.py \
    plg-workspace-selection-store.py \
    plg-workspace-selection-scope.py \
    plg-workspace-fresh-selection.sh \
    plg-checkpoint-product.sh \
    plg-harness-context.sh \
    plg-checkpoint-ready.sh
  do
    _plg_ck_path=${_plg_ck_lib}/${_plg_ck_name}
    if [ ! -f "$_plg_ck_path" ] || [ ! -s "$_plg_ck_path" ]; then
      return 1
    fi
  done
  # shellcheck disable=SC1090
  . "${_plg_ck_lib}/plg-shell-command.sh" || return 1
  # shellcheck disable=SC1090
  . "${_plg_ck_lib}/plg-workspace-checkpoint.sh" || return 1
  . "${_plg_ck_lib}/plg-workspace-fresh-selection.sh" || return 1
  # shellcheck disable=SC1090
  . "${_plg_ck_lib}/plg-checkpoint-product.sh" || return 1
  # shellcheck disable=SC1090
  . "${_plg_ck_lib}/plg-harness-context.sh" || return 1
  for _plg_ck_fn in \
    plg_workspace_checkpoint_create \
    plg_workspace_checkpoint_inspect \
    plg_workspace_checkpoint_pointer \
    plg_workspace_fresh_selection_publish \
    plg_workspace_fresh_selection_inspect \
    plg_workspace_fresh_selection_is_active \
    cmd_start \
    posix_argv_join
  do
    if ! command -v "$_plg_ck_fn" >/dev/null 2>&1; then
      return 1
    fi
  done
  return 0
}

plg_checkpoint_store_probe() {
  _plg_ck_probe_prefix=$1
  _plg_ck_probe_store=${_plg_ck_probe_prefix}/workspace-checkpoints
  python3 -S "${_plg_ck_probe_prefix}/bin/lib/plg-checkpoint-store-probe.py" "$_plg_ck_probe_store"
}
