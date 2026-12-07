generate_proto_wire_descriptor() {
  local output="$1"
  shift

  cd "$MISE_PROJECT_ROOT"
  exec buf build proto --as-file-descriptor-set --exclude-source-info "$@" -o "$output"
}
