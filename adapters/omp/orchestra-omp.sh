#!/usr/bin/env bash
# orchestra poll for `omp` agents on this machine: what they spent and whether
# their provider refuses them. Read from omp's session files, whichever
# adapter started the agents.
#
#   orchestra adapter omp sync
#
# Env:
#   OMP_SESSIONS          default: ~/.omp/agent/sessions
#   OMP_RATE_LIMIT_SECS   pause of the provider after a 429 (default 300)
set -euo pipefail

[[ "${1:-}" == sync ]] || { echo "usage: $0 sync" >&2; exit 2; }
orchestra() { "${ORCHESTRA_BIN:?}" --config "${ORCHESTRA_CONFIG:?}" "$@"; }
root=${OMP_SESSIONS:-$HOME/.omp/agent/sessions}
shopt -s nullglob globstar

# Session files of agents that worked in <workspace> since <epoch>, with those
# of their subagents.
files_of() {
  local ws=$1 since=$2 dirs dir f rel
  # omp names the directory after the path below $HOME.
  if [[ "$ws" == "$HOME"/* ]]; then
    rel=${ws#"$HOME"/}
    dirs=("$root/-${rel//\//-}")
  else
    dirs=("$root"/*)
  fi
  for dir in "${dirs[@]}"; do
    for f in "$dir"/*.jsonl; do
      # The name of another path can be the same; an earlier task may have
      # used this one.
      head -n 5 "$f" | jq -Rne --arg ws "$ws" --argjson since "$since" '
        first(inputs | fromjson? | select(.type == "session"))
        | .cwd == $ws and (.timestamp | sub("\\.[0-9]+"; "") | fromdate) >= $since' >/dev/null || continue
      printf '%s\0' "$f" "${f%.jsonl}"/**/*.jsonl
    done
  done
}

status=$(orchestra --json status)
now=$(date +%s)
events=""
# Not a tab: `read` would merge the ones around an empty provider.
while IFS=$'\x1f' read -r session known provider cooldown since ws; do
  mapfile -d '' -t files < <(files_of "$ws" "$since")
  ((${#files[@]})) || continue
  # A line may be half written; only whole ones count.
  events+=$(jq -Rnc --argjson session "$session" --argjson known "$known" --arg provider "$provider" \
    --argjson cooldown "$cooldown" --argjson now "$now" --argjson pause "${OMP_RATE_LIMIT_SECS:-300}" '
    def limited: .stopReason == "error"
      and (.errorStatus == 429 or ((.errorMessage // "") | test("\\b429\\b|rate.?limit|too many requests|usage limit"; "i")));
    reduce (inputs | {file: input_filename, entry: fromjson?} | select(.entry.message.role? == "assistant")) as $x
      ({usd: 0, last: {}}; .usd += ($x.entry.message.usage.cost.total // 0) | .last[$x.file] = $x.entry)
    | (.usd * 100 | floor) as $cents
    | (if $cents > $known then {type: "usage", session: $session, cents: $cents} else empty end),
      # Refused last, so not answered since.
      ([.last[] | select(.message | limited) | (.timestamp | sub("\\.[0-9]+"; "") | fromdate) + $pause] | max // 0
       | select(. > $now and . > $cooldown and $provider != "") | {type: "rate_limited", provider: $provider, until: .})
  ' "${files[@]}")$'\n'
done < <(jq -r '
  (.tasks | map({key, value: .created}) | from_entries) as $created | .cooldown as $cooldown
  | .sessions[] | select(.workspace != null)
  | [.id, .cents, .provider, ($cooldown[.provider] // 0), $created[.task], .workspace] | map(tostring) | join("\u001f")' <<<"$status")

[[ -z "${events//$'\n'/}" ]] || orchestra event <<<"$events"
