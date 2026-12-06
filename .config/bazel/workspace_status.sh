#!/usr/bin/env sh
set -eu

# Source archives can be built without Git metadata.
revision=$(git rev-parse --short=12 HEAD 2>/dev/null) || revision=unknown
printf 'STABLE_TROGONAI_GIT_COMMIT %s\n' "$revision"
