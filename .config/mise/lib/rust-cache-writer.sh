# shellcheck shell=bash
# Sourced by the github:workflows:*:cache-writer and github:actions:*:cache-writer tasks.

rust_cache_writer_decide() {
  # Only a push to main saves, so a pull request never writes a cache that main
  # or another pull request restores.
  #
  # rust-cache puts absolute paths (the home directory and the workspace) into the
  # cache version, and every sunny-go slot has its own, so a cache saved from one
  # slot is invisible to the other. If both saved, each job would hold two caches,
  # and the Cargo-only tests alone are about 2.8 GB of the repository's 10 GB. One
  # slot saves instead: slot 2, which takes most jobs. The other slot restores
  # nothing until the runner image gives every slot the same paths and announces
  # it with SUNNY_GO_STABLE_PATHS, which lets every slot save the one shared cache.
  save=false
  if [[ "${CI_REF:-}" == refs/heads/main && "${CI_EVENT_NAME:-}" == push ]]; then
    if [[ "${CI_RUNNER_ENVIRONMENT:-}" == github-hosted || -n "${SUNNY_GO_STABLE_PATHS:-}" || "${HOME:-}" == /home/runner2 ]]; then
      save=true
    fi
  fi
  echo "save=$save" >> "${GITHUB_OUTPUT:?}"
}
