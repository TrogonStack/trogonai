#!/usr/bin/env bash
# Runs one check against a private copy of the Buf workspace, offline, with the
# registry modules from the //proto:buf_cache archive.
#
# Usage: buf_test.sh BUF CACHE_ARCHIVE CHECK [CHECK_ARGS...] -- WORKSPACE_FILES...
set -euo pipefail

buf="$PWD/$1"
cache="$PWD/$2"
check="$3"
shift 3

check_args=()
while [[ $# -gt 0 && "$1" != "--" ]]; do
  check_args+=("$1")
  shift
done
shift

# Runfiles are symlinks into the source tree, and generators write next to the
# files they replace, so every check works on real copies.
ws="$TEST_TMPDIR/ws"
mkdir -p "$ws"
for file in "$@"; do
  mkdir -p "$ws/$(dirname "$file")"
  cp -L "$file" "$ws/$file"
done

export HOME="$TEST_TMPDIR"
export BUF_CACHE_DIR="$TEST_TMPDIR/buf-cache"
mkdir -p "$BUF_CACHE_DIR"
tar -xf "$cache" -C "$BUF_CACHE_DIR"
# Any registry request means a module is missing from the cache, so it fails
# instead of quietly reaching the network.
export HTTPS_PROXY=http://127.0.0.1:9 HTTP_PROXY=http://127.0.0.1:9 NO_PROXY=

# Fails with the difference between the committed tree and the regenerated one.
assert_generated() {
  local committed="$1" generated="$2" regenerate="$3"
  if ! diff -ru "$committed" "$generated"; then
    echo "$committed is stale; regenerate it with \`$regenerate\`." >&2
    exit 1
  fi
}

case "$check" in
format)
  cd "$ws"
  exec "$buf" format --diff --exit-code proto
  ;;
lint)
  ln -s "$PWD/${check_args[0]}" "$ws/proto/buf-plugin-trogonai"
  cd "$ws"
  exec "$buf" lint proto
  ;;
build)
  cd "$ws"
  exec "$buf" build proto
  ;;
board-descriptor)
  cd "$ws"
  exec "$buf" build proto -o "${check_args[0]}" --as-file-descriptor-set --path proto/trogonai/board/v1alpha1/board.proto
  ;;
workflow-descriptor)
  cd "$ws"
  exec "$buf" build proto -o "${check_args[0]}" --as-file-descriptor-set --path proto/trogonai/workflow_management/v1alpha1/workflow_management.proto
  ;;
schedules-descriptor)
  cd "$ws"
  exec "$buf" build proto -o "${check_args[0]}" --as-file-descriptor-set --path proto/trogonai/scheduler/schedules
  ;;
verification-descriptor)
  cd "$ws"
  exec "$buf" build proto -o "${check_args[0]}" --as-file-descriptor-set --path proto/trogonai/verification/v1alpha1
  ;;
scheduler-domain)
  # CHECK_ARGS: COMMITTED_SRC PLUGIN RUSTFMT RUSTFMT_TOML
  mkdir -p "$ws/rsworkspace/target/debug"
  ln -s "$PWD/${check_args[1]}" "$ws/rsworkspace/target/debug/protoc-gen-trogon-domain"
  (cd "$ws" && "$buf" generate --template .config/buf/buf.domain.gen.yaml)
  for path in "${check_args[0]}"/commands/{domain,proto_wire}/generated.rs; do
    "$PWD/${check_args[2]}" --edition 2024 --config-path "$PWD/${check_args[3]}" "$ws/$path"
    assert_generated "$path" "$ws/$path" "mise run proto:generate-domain"
  done
  ;;
agent-vault-domain-ids)
  # CHECK_ARGS: COMMITTED_FILE PLUGIN RUSTFMT RUSTFMT_TOML
  mkdir -p "$ws/rsworkspace/target/debug"
  ln -s "$PWD/${check_args[1]}" "$ws/rsworkspace/target/debug/protoc-gen-trogon-domain"
  (cd "$ws" && "$buf" generate --template .config/buf/buf.domain-ids.gen.yaml)
  "$PWD/${check_args[2]}" --edition 2024 --config-path "$PWD/${check_args[3]}" "$ws/${check_args[0]}"
  assert_generated "${check_args[0]}" "$ws/${check_args[0]}" "mise run proto:generate-domain"
  ;;
rust|rust-session)
  # CHECK_ARGS: OUT_DIR CARGO_TOML PROTOC_GEN_BUFFA PROTOC_GEN_BUFFA_PACKAGING RUSTFMT RUSTFMT_TOML [SCRIPT_RUNNER]
  out="${check_args[0]}"
  cargo_toml="${check_args[1]}"
  rustfmt="$PWD/${check_args[4]}"
  rustfmt_toml="$PWD/${check_args[5]}"

  # .config/buf/buf.gen.yaml starts each plugin through the mise launcher; this one runs the
  # plugin Bazel provides under the same name.
  mkdir -p "$ws/.config/mise/lib" "$TEST_TMPDIR/bin"
  ln -s "$PWD/${check_args[2]}" "$TEST_TMPDIR/bin/protoc-gen-buffa"
  ln -s "$PWD/${check_args[3]}" "$TEST_TMPDIR/bin/protoc-gen-buffa-packaging"
  printf '#!/bin/sh\nplugin=$1\nshift\nexec "%s/bin/$plugin" "$@"\n' "$TEST_TMPDIR" >"$ws/.config/mise/lib/proto-plugin"
  chmod +x "$ws/.config/mise/lib/proto-plugin"

  if [[ "$check" == "rust-session" ]]; then
    (cd "$ws" && "$buf" generate --template .config/buf/buf.session.gen.yaml)
    session_paths=()
    while IFS= read -r line; do
      case "$line" in
        "      - proto/"*) session_paths+=(--path "${line#      - }") ;;
      esac
    done <"$ws/.config/buf/buf.session.gen.yaml"
    if [[ ${#session_paths[@]} -eq 0 ]]; then
      echo "Session generation requires explicit protobuf input paths" >&2
      exit 1
    fi
    (cd "$ws" && "$buf" build proto --as-file-descriptor-set --exclude-source-info "${session_paths[@]}" -o "$out/contracts.json")
    (cd "$ws" && "$buf" build proto --as-file-descriptor-set --exclude-source-info \
      --path proto/trogonai/session/plans \
      --path proto/trogonai/agents/agents/v1alpha1/agent.proto \
      -o "$out/plan-contracts.json")
  else
    "$PWD/${check_args[6]}" "$ws/.config/mise/lib/proto-crates.py" --buf "$buf" --crate "$(basename "$(dirname "$cargo_toml")")"
  fi

  # proto:generate finishes with cargo fmt, which reaches the generated tree
  # through its mod.rs with the crate's edition and the workspace rustfmt.toml.
  edition="$(sed -n 's/^edition = "\(.*\)"$/\1/p' "$cargo_toml")"
  "$rustfmt" --edition "$edition" --config-path "$rustfmt_toml" "$ws/$out/mod.rs"

  if [[ "$check" == "rust-session" ]]; then
    assert_generated "$out" "$ws/$out" "mise run proto:generate-session"
  else
    assert_generated "$out" "$ws/$out" "mise run proto:generate"
  fi
  ;;
contracts)
  # CHECK_ARGS: RUNNER VALIDATION_REPORT
  runner="$PWD/${check_args[0]}"
  export PROTO_VALIDATION_REPORT="$PWD/${check_args[1]}"
  export BAZEL_BINDIR=.
  exec "$runner" "$ws/tests/proto/validate.py" --buf "$buf"
  ;;
typescript)
  # CHECK_ARGS: PACKAGE_DIR PROTOC_GEN_ES
  package="${check_args[0]}"
  protoc_gen_es="$PWD/${check_args[1]}"

  # buf.key-custody.gen.yaml runs the plugin pnpm links into node_modules. The
  # launcher refuses to start without BAZEL_BINDIR, and "." keeps it in the
  # directory buf starts it from.
  mkdir -p "$ws/$package/node_modules/.bin"
  printf '#!/bin/sh\nBAZEL_BINDIR=. exec "%s" "$@"\n' "$protoc_gen_es" >"$ws/$package/node_modules/.bin/protoc-gen-es"
  chmod +x "$ws/$package/node_modules/.bin/protoc-gen-es"

  MISE_PROJECT_ROOT="$ws"
  source "$MISE_PROJECT_ROOT/.config/mise/lib/proto-typescript.sh"
  proto_generate_key_custody_typescript "$buf"

  assert_generated "$package/src/gen" "$ws/$package/src/gen" "mise run proto:generate-key-custody-typescript"
  ;;
*)
  echo "unknown check: $check" >&2
  exit 2
  ;;
esac
