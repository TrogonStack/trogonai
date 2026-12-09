# shellcheck shell=bash
# Sourced by the ci-harness tasks that build and lint the harness crates which
# must stay host independent: they reach the operating system only through the
# trogonai-harness-host traits, so they compile for wasm32-unknown-unknown.

# The crate names without the `trogonai-harness-` prefix.
HARNESS_HOST_INDEPENDENT_CRATES=(
  types text telemetry tool-text host contracts config gateway
  input permissions tooling tools agent
  composition core acp term core-component guest-runtime
  workspace-read-tool search-tool mutation-tool process-tool pty-tool http-tool desktop-tool
  lsp lsp-component contract-checker reference-contract-approver
  auth output skills images workspace
  session upgrade tui render
  reference-provider reference-hook reference-mcp-server
  herdr-hook otlp-exporter
)

# `-p trogonai-harness-<crate>` for each crate, ready to pass to cargo.
HARNESS_HOST_INDEPENDENT_PACKAGES=()
for crate in "${HARNESS_HOST_INDEPENDENT_CRATES[@]}"; do
  HARNESS_HOST_INDEPENDENT_PACKAGES+=(-p "trogonai-harness-${crate}")
done
unset crate
