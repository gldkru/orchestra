#!/usr/bin/env bash
# Pull Forge event plugin: turns pf's PluginEventEnvelope (stdin) into
# orchestra events. Register in pullforge.toml:
#
#   [[plugins]]
#   name = "orchestra"
#   cmd = ["/path/to/adapters/pullforge/pf-plugin.sh"]
#   events = ["batch.landed", "pr.conflict", "pr.ci_failed", "flaky.main_flake"]
#   env = { ORCHESTRA_SSH = "mac-or-coordinator-host", ORCHESTRA_CONFIG = "/path/orchestra.toml",
#           ORCHESTRA_GIT = "ssh orca-worker git -C /home/orca/projects/notion-clone" }
#
# pf events name branches, not heads. The head is read from the branch ref
# at event time; the engine binds it to the enqueued head and only notes a
# mismatch, so a moved branch can never land the wrong commit silently.
set -euo pipefail

env=$(cat)
event=$(jq -r .event <<<"$env")
git_cmd=${ORCHESTRA_GIT:-git}
head_of() { $git_cmd rev-parse --verify --quiet "refs/heads/$1" || echo unknown; }

events=$(
  case "$event" in
  batch.landed)
    main=$(jq -r .payload.new_main_sha <<<"$env")
    for b in $(jq -r '.payload.branches[]' <<<"$env"); do
      jq -cn --arg b "$b" --arg h "$(head_of "$b")" --arg m "$main" '{type:"landed",branch:$b,head:$h,main:$m}'
    done
    ;;
  pr.conflict)
    b=$(jq -r .payload.branch <<<"$env")
    jq -c --arg h "$(head_of "$b")" '{type:"rejected",branch:.payload.branch,head:$h,reason:{kind:"conflict",files:.payload.conflicting_files}}' <<<"$env"
    ;;
  pr.ci_failed)
    b=$(jq -r .payload.branch <<<"$env")
    jq -c --arg h "$(head_of "$b")" '{type:"rejected",branch:.payload.branch,head:$h,reason:{kind:"checks",log:.payload.log_tail}}' <<<"$env"
    ;;
  flaky.main_flake)
    jq -c '{type:"main_flake",test:.payload.test_id}' <<<"$env"
    ;;
  *) exit 0 ;;
  esac
)
[[ -n "$events" ]] || exit 0
cmd=(orchestra --config "${ORCHESTRA_CONFIG:?}" event)
if [[ -n "${ORCHESTRA_SSH:-}" ]]; then
  ssh -o BatchMode=yes -o ConnectTimeout=10 "$ORCHESTRA_SSH" "$(printf '%q ' "${cmd[@]}")" <<<"$events" || exit 75
else
  "${cmd[@]}" <<<"$events"
fi
