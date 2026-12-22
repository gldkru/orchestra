#!/usr/bin/env bash
# orchestra adapter for Orca worktrees and agent terminals on this machine.
# Contract (docs/rfc/0004): effect JSON on stdin, $ORCHESTRA_OP names the op,
# $ORCHESTRA_EFFECT_ID is the idempotency key. The handle goes to stdout;
# exit 75 = transient, anything else non-zero = final. Runs in the project.
#
#   orchestra adapter orca          one effect
#   orchestra adapter orca sync     signs of life and lost sessions ([[polls]])
#
# Env:
#   ORCA_REPO              repo selector (default: path:<project>)
#   ORCA_BIN               default: $ORCA_CLI_COMMAND, else orca-ide / orca
#   ORCA_AGENT[_<profile>] agent id (default: omp)
#   ORCA_MODEL_<profile>, ORCA_EFFORT_<profile>   `-` in a profile is `_`
set -euo pipefail

if [[ -z "${ORCA_BIN:-}" ]]; then
  ORCA_BIN=${ORCA_CLI_COMMAND:-orca}
  # Outside Orca's own terminals `orca` on Linux is a screen reader.
  [[ -z "${ORCA_CLI_COMMAND:-}" && $(uname) == Linux ]] && ORCA_BIN=orca-ide
fi
printf -v report '%q --config %q report --session' "${ORCHESTRA_BIN:?}" "${ORCHESTRA_CONFIG:?}"

# Prints .result, or the error to stderr: 75 when Orca could not be reached,
# 1 when it refused.
orca() {
  local out code
  out=$("$ORCA_BIN" "$@" --environment local --json 2>&1) || true
  if [[ $(jq -r '.ok' <<<"$out" 2>/dev/null) == true ]]; then
    jq -c .result <<<"$out"
    return
  fi
  code=$(jq -r '.error.code // empty' <<<"$out" 2>/dev/null) || code=""
  echo "orca $1 $2: ${out:0:600}" >&2
  case "$code" in
  "" | runtime_* | *timeout* | *unavailable*) return 75 ;;
  *) return 1 ;;
  esac
}

terminals() { orca terminal list --limit 1000; }

workspace_of() { # <branch>
  orca worktree list --limit 1000 | jq -r --arg b "refs/heads/$1" 'first(.worktrees[] | select(.branch == $b or "refs/heads/" + .branch == $b) | .path) // empty'
}

checkpoint() { # <workspace>
  [[ -n $(git -C "$1" status --porcelain) ]] || return 0
  git -C "$1" add -A
  git -C "$1" commit -q --no-verify -m "wip: checkpoint" >&2
}

# Wording of the engine's structured messages.
render() { # <session>
  jq -r --arg r "$report $1" '
    def done: "\($r) done --branch <branch> --head <full sha>";
    def wording: if .kind == "nudge" then "Status check: continue. If you are finished, report: \(done). If you are blocked, ask: \($r) ask \"<question>\""
    elif .kind == "answer" then "Answer to your question: \(.text)"
    elif .kind == "return" then "Review returned your work. Fix every finding, commit, then report again (\(done)):\n\(.findings)"
    elif .kind == "fix_report" then "Your report was refused: \(.problem). Fix it and report again: \(done)"
    elif .kind == "rebase" then "Rebase onto \(.onto) (\(.reason)). Resolve conflicts by hand, never with -X theirs. Then report again: \(done)"
    elif .kind == "renumber" then "Renumber your \(.lane) to \(.to), commit, then report again: \(done) --ordinal \(.lane)=\(.to)"
    elif .kind == "rejected" then "The merge queue rejected your branch. Fix it, commit, then report again (\(done)):\n\(.reason)"
    elif .kind == "resume" then "You continue work that an earlier session left on this branch (\(.reason)). Read the branch log and diff first."
    elif .kind == "revised" then "Your task changed. Read your brief files again before you go on; keep what still applies of any work already on this branch. If you had an open question, this answers it. What changed:\n\(.changes)\nWhen finished, commit and report: \(done)" + (if .also then "\n\nAlso still to take into account:\n" + (.also | wording) else "" end)
    else tostring end;
    wording'
}

prompt() {
  local files=() f
  while IFS= read -r f; do
    # Briefs may live outside git (.orchestra/), so name them by full path.
    [[ -e "$f" ]] && files+=("- $PWD/$f") || files+=("- $f")
  done < <(jq -r '.brief[]' <<<"$effect")
  if [[ $(field .role) == Reviewer ]]; then
    cat <<EOF
You review task $(field .task). This workspace is checked out at the commit to review; the change is \`git diff $ORCHESTRA_BASE_REF...HEAD\`. Do not edit, commit or push.
Judge only what the task and the rules below ask for, and check claims by reading the code and running what you need.
When finished, run exactly one of these and stop:
  $report $session verdict pass --head \$(git rev-parse HEAD)
  $report $session verdict return "<numbered findings the worker must fix, with file:line>" --head \$(git rev-parse HEAD)
  $report $session verdict block "<why the review cannot finish>" --head \$(git rev-parse HEAD)
EOF
  else
    cat <<EOF
You do task $(field .task) in this workspace, on branch $(field .branch). Nobody watches this terminal: you are heard only through the commands below.
Finished: commit everything on the branch, then run
  $report $session done --branch $(field .branch) --head \$(git rev-parse HEAD) --summary "<one line>"
  Add --evidence <path or command> for each acceptance check you ran. If the command prints an error, fix its cause and run it again.
Blocked or a decision is not yours: run
  $report $session ask "<question>"
After either command stop and wait: the reply arrives here. Never merge, land or push to the base branch.
EOF
  fi
  ((${#files[@]} == 0)) || printf 'Read first:\n%s\n' "$(printf '%s\n' "${files[@]}")"
  [[ $(jq -r .message <<<"$effect") == null ]] || jq -c .message <<<"$effect" | render "$session"
}

if [[ "${1:-}" == sync ]]; then
  status=$("$ORCHESTRA_BIN" --config "$ORCHESTRA_CONFIG" --json status)
  jq -e 'any(.sessions[]; .state == "Busy")' <<<"$status" >/dev/null || exit 0
  live=$(terminals)
  agents=$(orca agent list)
  # A busy session without a terminal is gone. An agent mid-turn is alive
  # however long it is silent; one that ended its turn without a report gets
  # no heartbeat, so the engine nudges it.
  events=$(jq -cn --argjson s "$status" --slurpfile t <(printf '%s' "$live") --slurpfile a <(printf '%s' "$agents") '
    ($t[0].terminals | map({key: .handle, value: "\(.tabId):\(.leafId)"}) | from_entries) as $pane
    | ([$a[0].agents[] | select(.state == "working") | .paneKey]) as $working
    | $s.sessions[] | select(.state == "Busy")
    | if $pane[.handle] == null then {type: "exited", session: .id, reason: "its terminal is gone"}
      elif ($pane[.handle] | IN($working[])) and now - .since > 60 then {type: "heartbeat", session: .id}
      else empty end')
  [[ -z "$events" ]] || "$ORCHESTRA_BIN" --config "$ORCHESTRA_CONFIG" event <<<"$events"
  exit 0
fi

effect=$(cat)
field() { jq -r "$1 // empty" <<<"$effect"; }

case "${ORCHESTRA_OP:?}" in
create_workspace)
  branch=$(field .branch)
  # The reviewer gets its own checkout of the reported commit.
  [[ $(field .role) == Reviewer ]] && branch="review/$(field .task)-${ORCHESTRA_EFFECT_ID:?}"
  # A retry finds the workspace of the lost attempt by its branch.
  path=$(workspace_of "$branch")
  if [[ -z "$path" ]]; then
    path=$(orca worktree create --repo "${ORCA_REPO:-path:$PWD}" --name "$branch" --branch "$branch" --base-branch "$(field .base)" --no-parent | jq -r .worktree.path)
  fi
  echo "$path"
  ;;
remove_workspace)
  path=$(field .workspace)
  [[ -d "$path" ]] || exit 0
  branch=$(git -C "$path" symbolic-ref -q --short HEAD || true)
  # Leftovers of a cancelled task stay on its branch, which Orca keeps.
  if [[ "$branch" == review/* ]]; then git -C "$path" reset -q --hard && git -C "$path" clean -fdq; else checkpoint "$path"; fi
  orca worktree rm --worktree "path:$path" --delete-branch >/dev/null
  # Orca keeps unmerged branches; a review branch never holds work.
  [[ "$branch" != review/* ]] || git branch -qD "$branch" 2>/dev/null || true
  ;;
start_session)
  session=$(field .session)
  profile=$(field .profile)
  profile=${profile//-/_}
  agent=ORCA_AGENT_$profile model=ORCA_MODEL_$profile effort=ORCA_EFFORT_$profile
  args=(--agent "${!agent:-${ORCA_AGENT:-omp}}")
  [[ -z "${!model:-}" ]] || args+=(--model "${!model}")
  [[ -z "${!effort:-}" ]] || args+=(--effort "${!effort}")
  # Orca runs one launch per operation id and prompt: a retry gets the same
  # terminal, never a second agent. So both are on disk before the call, and
  # stay after it: the caller may die before it records the handle.
  launch=$(dirname "$ORCHESTRA_CONFIG")/launches/$ORCHESTRA_EFFECT_ID
  if [[ ! -d "$launch" ]]; then
    mkdir -p "$(dirname "$launch")"
    find "$(dirname "$launch")" -mindepth 1 -maxdepth 1 -mtime +7 -exec rm -rf {} +
    new=$(mktemp -d "$launch.XXXXXX")
    printf '%s000-%s' "$(date +%s)" "$(od -An -tx1 -N16 /dev/urandom | tr -d ' \n')" >"$new/id"
    prompt >"$new/prompt"
    mv "$new" "$launch"
  fi
  result=$(orca agent launch "${args[@]}" --surface terminal --worktree "path:$(field .workspace)" --prompt "$(<"$launch/prompt")" --retry-launch "$(<"$launch/id")")
  jq -er .outcome.handle <<<"$result"
  ;;
send_message)
  orca terminal send --terminal "$(field .handle)" --text "$(jq -c .message <<<"$effect" | render "$(field .session)")" --enter >/dev/null
  ;;
stop_session)
  handle=$(field .handle)
  path=$(terminals | jq -r --arg h "$handle" 'first(.terminals[] | select(.handle == $h) | .worktreePath) // empty')
  [[ -n "$path" ]] || exit 0
  orca terminal close --terminal "$handle" --tab >/dev/null
  [[ $(field .checkpoint) != true ]] || checkpoint "$path"
  ;;
*)
  echo "unsupported op $ORCHESTRA_OP" >&2
  exit 2
  ;;
esac
