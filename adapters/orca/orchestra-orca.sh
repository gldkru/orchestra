#!/usr/bin/env bash
# orchestra adapter for Orca-managed worktrees and agent terminals.
# Contract (docs/rfc/0004): effect JSON on stdin, $ORCHESTRA_OP names the
# op, $ORCHESTRA_EFFECT_ID is the idempotency key. Print the handle on
# stdout; exit 75 for transient failures, anything else non-zero is final.
#
# Env:
#   ORCA_REPO          repo selector for create_workspace (id:..., path:...)
#   ORCA_ENVIRONMENT   paired Orca server (omit for local)
#   ORCA_AGENT         agent id for start_session (default: omp)
#   ORCA_MODEL_<profile>  optional model per orchestra profile
#   ORCHESTRA_BIN      how agents call back (default: orchestra)
set -euo pipefail

effect=$(cat)
field() { jq -r "$1 // empty" <<<"$effect"; }
env_args=()
[[ -n "${ORCA_ENVIRONMENT:-}" ]] && env_args=(--environment "$ORCA_ENVIRONMENT")
bin=${ORCHESTRA_BIN:-orchestra}

# Network/runtime trouble is transient; a refused request is not.
orca_json() {
  local out rc=0
  out=$(orca "$@" "${env_args[@]}" --json 2>/tmp/orchestra-orca.$$.err) || rc=$?
  if ((rc != 0)); then
    cat /tmp/orchestra-orca.$$.err >&2
    if grep -qiE 'timeout|timed out|unreachable|ECONN|not running|temporar' /tmp/orchestra-orca.$$.err; then
      rm -f /tmp/orchestra-orca.$$.err
      exit 75
    fi
    rm -f /tmp/orchestra-orca.$$.err
    exit 1
  fi
  rm -f /tmp/orchestra-orca.$$.err
  printf '%s' "$out"
}

# Render a structured message for an agent. Wording lives here, not in the
# engine, so each environment can phrase it its own way.
render() {
  jq -r --arg bin "$bin" '
    def report: "When done: \($bin) report done --branch <branch> --head <sha> [--evidence <path>]... ; questions: \($bin) report ask <text>";
    if .kind == "nudge" then "Status check: continue, or report where you are. " + report
    elif .kind == "answer" then "Answer from the coordinator: \(.text)"
    elif .kind == "return" then "Review returned your work. Fix every finding, then report done again:\n\(.findings)"
    elif .kind == "fix_report" then "Your done report was refused: \(.problem). Fix it and report again."
    elif .kind == "rebase" then "Rebase onto \(.onto) (\(.reason)). Resolve conflicts by hand; never -X theirs. Then report done."
    elif .kind == "renumber" then "Lane \(.lane) moved: renumber your \(.lane) to \(.to), then report done with --ordinal \(.lane)=\(.to)."
    elif .kind == "rejected" then "The merge queue rejected your branch: \(.reason). Fix, then report done."
    elif .kind == "resume" then "Resume the task (\(.reason)). Work in progress was checkpointed on this branch."
    else tostring end'
}

case "${ORCHESTRA_OP:?}" in
create_workspace)
  task=$(field .task) branch=$(field .branch) base=$(field .base)
  # Idempotent: the branch name is unique per task, so a retried create
  # finds the workspace made by the lost attempt.
  existing=$(orca_json worktree list | jq -r --arg b "$branch" '[.. | objects | select(.branch? == $b or .branch? == ("refs/heads/" + $b)) | .path? // empty][0] // empty')
  if [[ -n "$existing" ]]; then echo "$existing"; exit 0; fi
  orca_json worktree create --repo "${ORCA_REPO:?}" --name "$branch" --branch "$branch" --base-branch "$base" --no-parent \
    | jq -r '[.. | objects | .path? // .worktreePath? // empty][0]'
  ;;
remove_workspace)
  orca_json worktree rm --worktree "path:$(field .workspace)" --delete-branch >/dev/null
  ;;
start_session)
  session=$(field .session) workspace=$(field .workspace) role=$(field .role) profile=$(field .profile)
  model_var="ORCA_MODEL_${profile//-/_}"
  model_args=()
  [[ -n "${!model_var:-}" ]] && model_args=(--model "${!model_var}")
  prompt=$(jq -r --arg bin "$bin" --arg s "$session" '
    "You are the \(.role) for task \(.task) on branch \(.branch).\n" +
    "Every orchestra command needs ORCHESTRA_SESSION=\($s) in its environment.\n" +
    "Read first:\n" + (.brief | map("- " + .) | join("\n")) + "\n" +
    (if .role == "Reviewer" then
      "Verdict: \($bin) report verdict pass|return|block <text> --head <reviewed sha>"
     else
      "When done: \($bin) report done --branch \(.branch) --head <sha> [--evidence <path>]... ; questions: \($bin) report ask <text>. Never merge or land yourself."
     end)' <<<"$effect")
  if [[ -n "$(field .message)" ]]; then
    prompt+=$'\n'$(jq -c .message <<<"$effect" | render)
  fi
  orca_json agent launch --agent "${ORCA_AGENT:-omp}" --worktree "path:$workspace" --prompt "$prompt" "${model_args[@]}" \
    | jq -r '[.. | objects | .terminal? // .handle? // .terminalHandle? | strings][0]'
  ;;
send_message)
  text=$(jq -c .message <<<"$effect" | render)
  orca_json terminal send --terminal "$(field .handle)" --text "$text" --enter >/dev/null
  ;;
stop_session)
  handle=$(field .handle)
  if [[ "$(field .checkpoint)" == "true" ]]; then
    # Ask the agent to commit work in progress before the terminal closes.
    orca_json terminal send --terminal "$handle" --text "Stop now: commit all work in progress as 'wip: checkpoint' on your branch, then exit." --enter >/dev/null || true
    sleep "${ORCA_CHECKPOINT_GRACE:-60}"
  fi
  orca_json terminal close --terminal "$handle" --tab >/dev/null || true
  ;;
notify)
  # Optional: forward decisions to a coordinator terminal.
  [[ -n "${ORCA_NOTIFY_TO:-}" ]] || exit 0
  jq -r '"[orchestra decision \(.decision)] \(.kind) \(.task // "")\n\(.text)"' <<<"$effect" \
    | orca orchestration send --to "$ORCA_NOTIFY_TO" --type question --subject "orchestra decision" --body-file - "${env_args[@]}" >/dev/null
  ;;
*)
  echo "unsupported op $ORCHESTRA_OP" >&2
  exit 2
  ;;
esac
