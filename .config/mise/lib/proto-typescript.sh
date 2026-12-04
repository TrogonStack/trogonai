# shellcheck shell=bash

proto_generate_typescript() (
  local buf="$1"
  local template="$2"
  cd "$MISE_PROJECT_ROOT/tsworkspace/packages/proto"

  "$buf" generate --template "$template" || return

  if [[ -f src/gen/google/type/money_pb.ts ]]; then
    unlink src/gen/google/type/money_pb.ts
  fi
)

proto_generate_key_custody_typescript() (
  local buf="$1"
  local output=src/gen
  local imported_binding
  cd "$MISE_PROJECT_ROOT/tsworkspace/packages/proto"

  if [[ -d "$output/trogonai/platform/key_custody" ]]; then
    find "$output/trogonai/platform/key_custody" -type f -delete
  fi

  if [[ -d "$output/trogonai/model_access/provider_management" ]]; then
    find "$output/trogonai/model_access/provider_management" -type f -delete
  fi

  for imported_binding in \
    "$output/buf/validate/validate_pb.ts" \
    "$output/elixirpb_pb.ts" \
    "$output/trogon/error/v1alpha1/code_pb.ts" \
    "$output/trogon/error/v1alpha1/options_pb.ts" \
    "$output/trogon/error/v1alpha1/visibility_pb.ts" \
    "$output/trogon/hierarchy/v1alpha1/node_pb.ts"
  do
    if [[ -f "$imported_binding" ]]; then
      unlink "$imported_binding"
    fi
  done

  proto_generate_typescript "$buf" buf.key-custody.gen.yaml
)
