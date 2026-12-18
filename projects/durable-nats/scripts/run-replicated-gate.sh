#!/usr/bin/env bash
# Disposable Linux engines need different wall clocks, but the same monotonic rate.
set -euo pipefail
cd "$(dirname "$0")/.."
docker info >/dev/null || { echo 'UNEXECUTED: replicated gate requires Docker' >&2; exit 1; }
git rev-parse --verify HEAD
if [[ ${1:-} == --vm-hosts ]] && ! command -v limactl >/dev/null; then
    echo 'UNEXECUTED: independent VM hosts require Lima' >&2
    exit 1
fi
volume=$(docker volume create)
trap 'docker volume rm "$volume" >/dev/null' EXIT
image=rust@sha256:81a87d0b3d296888fc77f27fa8cd09a17b211a77f029254cbd6e67d148ec4539
# The whole repository, because the tests' path dependency on trogon-nats must resolve for cargo to load the package.
docker run --rm -v "$volume:/build" -v "$(git rev-parse --show-toplevel):/source:ro" -w /build "$image" sh -ec '
    apt-get update -qq
    apt-get install -qq --no-install-recommends protobuf-compiler libfaketime
    cp /usr/lib/*/faketime/libfaketime.so.1 .
    CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked -j 2 --bin durable-nats \
        --manifest-path /source/projects/durable-nats/Cargo.toml --target-dir target
    sha256sum target/debug/durable-nats
'
uv run --project sdks/python --frozen --extra dev python scripts/replicated_gate.py "$image" "$volume" "$@"
