#!/bin/bash
# Runs one generated suite under each named arm, one arm at a time, through
# `trg ai skills eval run`.
#
# Usage: [EXTRA="--tag gaming"] run.sh <suite> <attempts> <arm...>
#
# Arms:
#   trogonai-<name>  trogonai-agent found first on PATH in "$TROGONAI_WRAPPERS/<name>/"; a
#                    wrapper there may export TROGONAI_EXPERIMENT_* (see
#                    experiment-switches.patch) and exec a built binary.
#   opencode         uses OPENCODE_CONFIG_DIR, model "$PROVIDER/$MODEL".
#   pi               uses PI_CODING_AGENT_DIR, model "$PROVIDER/$MODEL".
#
# Required environment: TRG (the trg binary), TROGONAI_WRAPPERS, TROGONAI_AGENT_HOME (a
# trogonai-agent profile selecting the provider), OPENCODE_CONFIG_DIR, PI_CODING_AGENT_DIR, PROVIDER,
# MODEL, OUT (a directory outside any project tree), and the provider's API key.
#
# The arms run shell commands unrestricted, so each runs through `harness:sealed`,
# without your GitHub or SSH credentials. Only the variables below and those
# PASS_ENV names (default AGENTGATEWAY_KEY, the provider's key) reach an arm, and
# of the TROGONAI_AGENT_HOME profile only settings.json and, for trogonai arms,
# mcp.json.
set -u
here="$(cd "$(dirname "$0")" && pwd)"
suite=$1; attempts=$2; shift 2
mkdir -p "$OUT"
# Evals run in their own workspaces, so the launch directory's .mcp.json is not theirs.
sealed=("$here/../../../.config/mise/tasks/harness/sealed" --no-workspace-mcp --settings "$TROGONAI_AGENT_HOME/settings.json")
# Only trogonai arms use these servers, and the seal checks them with the arm's
# trogonai-agent.
mcp=()
[[ -f "$TROGONAI_AGENT_HOME/mcp.json" ]] && mcp=(--mcp-config "$TROGONAI_AGENT_HOME/mcp.json")
for name in OPENCODE_CONFIG_DIR PI_CODING_AGENT_DIR TROGONAI_AGENT_TOOL_COMPONENTS \
  TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT ${PASS_ENV:-AGENTGATEWAY_KEY}; do
  [[ -n "${!name:-}" ]] && sealed+=(--pass-env "$name")
done
for arm in "$@"; do
  out="$OUT/$arm-$suite"
  common=(--skill-dir "$here/build/skills/$suite" --scenario with_skill --permission unrestricted
    --attempts "$attempts" --timeout-secs 900 --grade --trust-skill --out-dir "$out" ${EXTRA:-})
  eval_run=(-- "$TRG" ai skills eval run "${common[@]}")
  case $arm in
    trogonai-*) PATH="$TROGONAI_WRAPPERS/${arm#trogonai-}:$PATH" "${sealed[@]}" ${mcp[@]+"${mcp[@]}"} "${eval_run[@]}" \
            --runner trogonai-agent --runner-model "$MODEL" ;;
    opencode) "${sealed[@]}" "${eval_run[@]}" --runner opencode --runner-model "$PROVIDER/$MODEL" ;;
    pi) "${sealed[@]}" "${eval_run[@]}" --runner pi --runner-model "$PROVIDER/$MODEL" ;;
    *) echo "unknown arm $arm" >&2; exit 2 ;;
  esac > "$out.log" 2>&1
  echo "$arm $suite exit=$? $(date +%H:%M)"
done
