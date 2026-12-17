#!/usr/bin/env bash
# orchestra adapter for a Pull Forge (`pf`) merge queue: enqueue/dequeue.
# Env: PF_BIN (default pf), PF_CONFIG (required), PF_SSH (optional host).
set -euo pipefail

effect=$(cat)
field() { jq -r "$1 // empty" <<<"$effect"; }
pf=${PF_BIN:-/home/orca/.local/bin/pf}

run() {
  local cmd=("$pf" "$@" --config "${PF_CONFIG:?}")
  local rc=0
  if [[ -n "${PF_SSH:-}" ]]; then
    ssh -o BatchMode=yes -o ConnectTimeout=10 "$PF_SSH" "$(printf '%q ' "${cmd[@]}")" || rc=$?
  else
    "${cmd[@]}" || rc=$?
  fi
  # 255: ssh could not connect; retry later.
  ((rc == 255)) && exit 75
  return $rc
}

case "${ORCHESTRA_OP:?}" in
enqueue) run enqueue --branch "$(field .branch)" --priority "$(field .priority)" >&2 ;;
dequeue) run dequeue --branch "$(field .branch)" >&2 ;;
*) echo "unsupported op $ORCHESTRA_OP" >&2; exit 2 ;;
esac
