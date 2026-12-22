#!/usr/bin/env bash
# orchestra adapter for a Locktender merge queue (`forge = "git"`).
#
#   orchestra-locktender.sh              effect on stdin: enqueue | dequeue
#   orchestra-locktender.sh sync         feed finished tickets to orchestra once
#   orchestra-locktender.sh watch [N]    sync every N seconds (default 30)
#   orchestra-locktender.sh plugin       Locktender event on stdin: flaky.main_flake
#
# Landings and rejections come from ticket state, not from Locktender's
# plugin events: those are delivered once and lost on failure, while a sync
# that fails is repeated by the next one.
#
# Env, queue side:   LOCKTENDER_CONFIG (required), LOCKTENDER_BIN (default
#                    locktender), LOCKTENDER_REPO (owner/name, for a host
#                    config with several projects), LOCKTENDER_SSH (host).
# Env, engine side:  ORCHESTRA_CONFIG (required for sync, watch, plugin),
#                    ORCHESTRA_BIN (default orchestra), ORCHESTRA_SSH (host).
set -euo pipefail

# on <ssh host or ""> <command...>: 255 is ssh failing to connect, so retry.
on() {
  local host=$1 rc=0
  shift
  if [[ -n "$host" ]]; then
    ssh -o BatchMode=yes -o ConnectTimeout=10 "$host" "$(printf '%q ' "$@")" || rc=$?
    ((rc == 255)) && return 75
  else
    # `command`: the functions below carry the names of the programs they run.
    command "$@" || rc=$?
  fi
  return "$rc"
}

locktender() {
  local args=("$@" --config "${LOCKTENDER_CONFIG:?}")
  [[ -n "${LOCKTENDER_REPO:-}" ]] && args+=(--repo "$LOCKTENDER_REPO")
  on "${LOCKTENDER_SSH:-}" "${LOCKTENDER_BIN:-locktender}" "${args[@]}"
}

orchestra() {
  on "${ORCHESTRA_SSH:-}" "${ORCHESTRA_BIN:-orchestra}" --config "${ORCHESTRA_CONFIG:?}" "$@"
}

# A ticket keeps its last verdict until the branch is enqueued again, possibly
# at the same head. The order of the three reads drops old verdicts: the task
# is Enqueued at head H; then no enqueue of it is unsettled, so H reached the
# queue; so the ticket read last is about H or something newer.
sync() {
  local tasks unsettled tickets events
  tasks=$(orchestra --json status)
  jq -e 'any(.tasks[]; .phase == "Enqueued")' <<<"$tasks" >/dev/null || return 0
  unsettled=$(orchestra --json effects)
  tickets=$(locktender status --json)
  events=$(jq -cn --slurpfile s <(printf '%s' "$tasks") --slurpfile o <(printf '%s' "$unsettled") \
    --slurpfile t <(printf '%s' "$tickets") '
    [$o[] | select(.op == "enqueue") | .json | fromjson | .task] as $sending
    | (reduce $t[0].branch_tickets[] as $k ({}; .[$k.branch] = $k)) as $ticket
    | [ $s[0].tasks[]
        | select(.phase == "Enqueued" and (.key | IN($sending[]) | not))
        | . as $task | $ticket[.branch] // empty
        | (.rejection_detail // "") as $why
        | if .status == "merged" then
            {type: "landed", branch, head: $task.head, main: .head_sha}
          elif .status == "rejected" then
            {type: "rejected", branch, head: $task.head, reason:
              (if $why | startswith("conflict: ") then {kind: "conflict", files: ($why | ltrimstr("conflict: ") | split(", "))}
               elif $why | startswith("gate_failed:") then {kind: "checks", log: ($why | ltrimstr("gate_failed:") | ltrimstr("\n"))}
               else {kind: "other", reason: $why} end)}
          else empty end ]
    | sort_by(.type)[]')
  [[ -z "$events" ]] || orchestra event <<<"$events"
}

case "${1:-effect}" in
effect)
  effect=$(cat)
  field() { jq -r "$1" <<<"$effect"; }
  # stdout would be read as a handle.
  case "${ORCHESTRA_OP:?}" in
  enqueue) locktender enqueue --branch "$(field .branch)" --head "$(field .head)" --priority "$(field .priority)" >&2 ;;
  dequeue) locktender dequeue --branch "$(field .branch)" >&2 ;;
  *) echo "unsupported op $ORCHESTRA_OP" >&2; exit 2 ;;
  esac
  ;;
sync) sync ;;
watch)
  while :; do
    "$0" sync || echo "sync failed ($?), retrying in ${2:-30}s" >&2
    sleep "${2:-30}"
  done
  ;;
plugin)
  event=$(jq -c 'select(.event == "flaky.main_flake") | {type: "main_flake", test: .payload.test_id}')
  [[ -z "$event" ]] || orchestra event <<<"$event"
  ;;
*) echo "usage: $0 [sync | watch [secs] | plugin]" >&2; exit 2 ;;
esac
