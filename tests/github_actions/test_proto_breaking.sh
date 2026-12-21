#!/usr/bin/env bash
# Exercise both exemptions against a change that violates both policies.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git init -q "$work"
cd "$work"
mkdir proto
yq 'del(.deps, .lint.ignore_only)' "$root/proto/buf.yaml" > proto/buf.yaml
ln -s "$root/goworkspace" goworkspace
cp "$root/proto/buf-plugin-trogonai" proto/
echo 'syntax = "proto3"; package example.v1; message Original {}' > proto/example.proto
git add proto
BASE_SHA="$(git write-tree)"
export BASE_SHA
echo 'syntax = "proto3"; package example.v1; message Replacement {}' > proto/example.proto

compare() {
  MISE_PROJECT_ROOT="$work" SKIP_BREAKING="$1" NON_ALPHA_APPROVED="$2" \
    "$root/.config/mise/tasks/github/workflows/ci-buf-breaking/check"
}

for skip in false true; do
  for approved in false true; do
    if [[ $skip == true && $approved == true ]]; then
      compare "$skip" "$approved"
      continue
    fi
    if compare "$skip" "$approved" > result; then
      echo "Unexpected success with skip=$skip approved=$approved" >&2
      exit 1
    fi
    if grep -q 'Original' result; then deleted=true; else deleted=false; fi
    if grep -q 'Replacement' result; then added=true; else added=false; fi
    if [[ $deleted == "$skip" || $added == "$approved" ]]; then
      echo "Wrong violations with skip=$skip approved=$approved" >&2
      cat result >&2
      exit 1
    fi
  done
done
