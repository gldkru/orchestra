#!/usr/bin/env bash
# orchestra poll for the load of this Linux machine: `pressure` stops new
# sessions in its pools, those at work go on.
#
#   orchestra adapter host sync
#
# Env:
#   HOST_POOLS           pools whose sessions run here, space-separated
#   HOST_MIN_FREE_MB     available memory (default 2048)
#   HOST_MIN_DISK_MB     free disk of the project (default 5120)
#   HOST_MAX_LOAD_PCT    1-minute load per CPU (default 200)
#   HOST_PROC            default: /proc
set -euo pipefail

[[ "${1:-}" == sync ]] || { echo "usage: $0 sync" >&2; exit 2; }
orchestra() { "${ORCHESTRA_BIN:?}" --config "${ORCHESTRA_CONFIG:?}" "$@"; }
proc=${HOST_PROC:-/proc}

free=$(awk '/^MemAvailable:/ {print int($2 / 1024)}' "$proc/meminfo")
disk=$(df -Pm . | awk 'NR == 2 {print $4}')
load=$(awk -v cpus="$(nproc)" '{print int($1 * 100 / cpus)}' "$proc/loadavg")
pressed=$(orchestra --json status | jq -r '.pressure[]')

for pool in ${HOST_POOLS:?}; do
  # Relief needs a quarter more than the limit, or a pool would flap around it.
  slack=100 was=ok level=ok
  if grep -qxF -- "$pool" <<<"$pressed"; then slack=125 was=high; fi
  if ((free * 100 < ${HOST_MIN_FREE_MB:-2048} * slack \
    || disk * 100 < ${HOST_MIN_DISK_MB:-5120} * slack \
    || load * slack > ${HOST_MAX_LOAD_PCT:-200} * 100)); then level=high; fi
  [[ $level == "$was" ]] || orchestra pressure "$pool" "$level"
done
