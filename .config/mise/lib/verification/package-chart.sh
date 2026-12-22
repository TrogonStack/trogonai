#!/usr/bin/env bash

package_verification_chart() {
  local chart="$1" work="$2" service="trogon-verification" archive dashboard
  local -a values
  bash "$chart/ci/check"
  helm package "$chart" --destination "$work"
  archive="$work/$service-$(yq -r '.version' "$chart/Chart.yaml").tgz"
  tar -tzf "$archive" >"$work/contents"
  if grep -q "^$service/ci/" "$work/contents"; then
    echo "The packaged chart includes render fixtures" >&2
    exit 1
  fi
  # A chart without its schema can render valid values but accept bad ones.
  tar -xOzf "$archive" "$service/values.schema.json" | cmp "$chart/values.schema.json" -
  for dashboard in false true; do
    values=(-f "$chart/ci/render-values.yaml")
    if [[ "$dashboard" == true ]]; then
      values+=(--set dashboard.enabled=true --set dashboard.credentialsSecret=existing-dashboard-nats)
    fi
    helm template ci "$chart" "${values[@]}" >"$work/source.yaml"
    helm template ci "$archive" "${values[@]}" >"$work/package.yaml"
    cmp "$work/source.yaml" "$work/package.yaml"
  done
}
