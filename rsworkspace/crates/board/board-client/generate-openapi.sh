#!/bin/sh
set -eu
cd "$(dirname "$0")"
workspace="$(cd ../../../.. && pwd)"
temp="$(mktemp -d)"
trap 'rm -rf "$temp"' EXIT
buf build "$workspace/proto" --path "$workspace/proto/trogonai/board/v1alpha1/board.proto" \
  --as-file-descriptor-set -o "$temp/board.binpb"
mise exec github:sudorandom/protoc-gen-connect-openapi@v0.25.8 -- protoc \
  --descriptor_set_in="$temp/board.binpb" --connect-openapi_out=. \
  '--connect-openapi_opt=path=openapi.yaml,features=google.api.http,base=openapi-base.yaml' \
  trogonai/board/v1alpha1/board.proto
# The generator closes messages with `additionalProperties: false` beside the
# `oneOf` or `allOf` branches, which rejects every branch because that keyword
# only sees properties declared next to it. `unevaluatedProperties` sees the
# properties the branches evaluated, so unknown keys are still refused. Request
# bodies are inlined under `paths`, so this covers the whole document.
mise exec -- yq -i \
  '(.. | select(tag == "!!map" and (has("oneOf") or has("allOf")) and .additionalProperties == false)) |= with_entries(select(.key == "additionalProperties") .key = "unevaluatedProperties")' \
  openapi.yaml
