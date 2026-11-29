#!/usr/bin/env bash
# Bench driver for trogon-sandbox-firecracker-worker on a KVM host, through the same harness as
# experiments/hluk-worker-spike. Prints Markdown to stdout, diagnostics to stderr.
#   run.sh build    firecracker, the musl guest agent, the guest kernel and rootfs, the worker, the latency example
#                   and the conformance tests (release)
#   run.sh measure  lease latency through NATS -> worker -> Firecracker, and the conformance suite
set -uo pipefail

root=${ROOT:-$(git rev-parse --show-toplevel)}
version=${FIRECRACKER_VERSION:-v1.15.1}
# sha256 of firecracker-$version-x86_64.tgz, from the release's .sha256.txt.
tarball_sha256=${FIRECRACKER_SHA256:-d4a32ab2322d887ca1bc4a4e7afa9cc35393e6362dfc2b3becb389d362e4275a}
base=${RUNNER_TEMP:-/tmp}/fc-bench
bin=$base/bin
guest=$base/guest
export PATH=$bin:$PATH
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/fc-bench.XXXXXX")
# Lease directories hold Unix sockets, so the state dir path stays short.
state_dir=/tmp/fcb
iterations=${ITERATIONS:-50}
target=$root/rsworkspace/target
nats_url=nats://127.0.0.1:4222
# The worker serves one fixed rootfs; the image is only a label for it.
image=guest:bench

host_info() {
  echo "### Host"
  echo
  echo '```text'
  grep -m1 'model name' /proc/cpuinfo
  echo "cpus: $(nproc), mem: $(free -g | awk '/Mem:/ { print $2 }') GiB, governor: $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo n/a)"
  echo "load: $(cut -d' ' -f1-3 /proc/loadavg), virt: $(systemd-detect-virt 2>/dev/null || echo unknown), kernel: $(uname -r)"
  echo "firecracker: $(firecracker --version 2>/dev/null | head -1)"
  echo "state: $state_dir ($(df --output=fstype /tmp | tail -1)), affinity: $(taskset -pc $$ 2>/dev/null | sed 's/.*: //')"
  echo '```'
  echo
}

install_firecracker() {
  [ -x "$bin/firecracker" ] && return
  mkdir -p "$bin" "$work/fc"
  curl -fsSL --retry 3 -o "$work/fc/fc.tgz" \
    "https://github.com/firecracker-microvm/firecracker/releases/download/$version/firecracker-$version-x86_64.tgz" &&
    echo "$tarball_sha256  $work/fc/fc.tgz" | sha256sum -c - >&2 &&
    tar -xzf "$work/fc/fc.tgz" -C "$work/fc" &&
    install -m 0755 "$work/fc/release-$version-x86_64/firecracker-$version-x86_64" "$bin/firecracker"
}

cmd_build() {
  install_firecracker || { echo "firecracker $version did not install" >&2; exit 1; }
  firecracker --version >&2
  cd "$root/rsworkspace" || exit 1
  rustup target add x86_64-unknown-linux-musl >&2 &&
    cargo build --release --locked -p trogon-sandbox-actor-agent --target x86_64-unknown-linux-musl &&
    "$root/rsworkspace/crates/sandbox/trogon-sandbox-firecracker-worker/scripts/build-guest-rootfs.sh" \
      --agent-bin "$target/x86_64-unknown-linux-musl/release/trogon-sandbox-actor-agent" \
      --out "$guest/rootfs.ext4" --size 1G --cache-dir "$base/cache" --kernel-out "$guest/vmlinux" >&2 &&
    cargo build --release --locked -p trogon-sandbox-firecracker-worker &&
    cargo test --release --locked -p trogon-sandbox-firecracker-worker redispatch_returns_the_assigned_epoch_for_a_cached_grant &&
    cargo build --release --locked -p trogon-sandbox-conformance --example latency &&
    cargo test --release --locked -p trogon-sandbox-conformance --test conformance --no-run
}

pids=()
cleanup() { for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done; wait 2>/dev/null; }
trap cleanup EXIT

wait_for() { # log pattern seconds
  for _ in $(seq $(($3 * 5))); do grep -q "$2" "$1" && return 0; sleep 0.2; done
  echo "timed out waiting for '$2' in $1:" >&2
  cat "$1" >&2
  return 1
}

cmd_measure() {
  set -e
  install_firecracker || exit 1
  host_info
  nats-server -a 127.0.0.1 -p 4222 >"$work/nats.log" 2>&1 &
  pids+=($!)
  wait_for "$work/nats.log" 'Server is ready' 10 || exit 1

  # The worker serves targeted dispatch only, which the harness signs, so it gets a throwaway ed25519 key and
  # verifies every dispatch with it. The raw seed and public key are the last 32 bytes of their DER forms.
  openssl genpkey -algorithm ed25519 -outform DER -out "$work/dispatch.der" 2>/dev/null || exit 1
  export SANDBOX_DISPATCH_SIGNING_KEY
  SANDBOX_DISPATCH_SIGNING_KEY=$(tail -c 32 "$work/dispatch.der" | base64 -w0)
  local public_key
  public_key=$(openssl pkey -inform DER -in "$work/dispatch.der" -pubout -outform DER | tail -c 32 | base64 -w0)

  # No jailer: it needs root to chroot and drop to a per-guest UID, so the VMM runs as the runner user
  # (--insecure-dev). No netns helper or host links, so every guest boots with no network device.
  mkdir -p "$state_dir"
  # No broker answers authority checks here, so they are off.
  SANDBOX_DISPATCH_VERIFY=require SANDBOX_DISPATCH_PUBLIC_KEYS=k1:$public_key \
    SANDBOX_DISPATCH_FENCE_FILE=$work/dispatch-fence.jsonl SANDBOX_WORKER_AUTHORITY=off \
    SANDBOX_INSECURE_DEV=true SANDBOX_NATS_URL=$nats_url \
    SANDBOX_FIRECRACKER_BINARY=$bin/firecracker SANDBOX_FIRECRACKER_KERNEL=$guest/vmlinux \
    SANDBOX_FIRECRACKER_ROOTFS=$guest/rootfs.ext4 SANDBOX_FIRECRACKER_STATE_DIR=$state_dir \
    SANDBOX_FIRECRACKER_IMAGE=$image SANDBOX_FIRECRACKER_OCI_CACHE_DIR=$work/oci-cache \
    "$target/release/trogon-sandbox-firecracker-worker" >"$work/worker.log" 2>&1 &
  local worker_pid=$!
  pids+=("$worker_pid")
  wait_for "$work/worker.log" 'worker ready' 60 || exit 1

  echo "### Lease latency through NATS -> worker -> Firecracker ($iterations leases)"
  echo
  echo '"create" is a cold boot of a fresh microVM on a copy of the rootfs until the guest agent answers over vsock;'
  echo '"first exec" is one `run_command ["true"]` through the agent.'
  echo
  echo '```text'
  "$target/release/examples/latency" --nats-url "$nats_url" --provider firecracker --image "$image" --targeted \
    --iterations "$iterations"
  echo '```'

  echo
  echo "### Conformance suite against the firecracker worker (image $image)"
  echo
  echo "| check | verdict | why |"
  echo "|---|---|---|"
  (cd "$root/rsworkspace" &&
    SANDBOX_CONFORMANCE_NATS_URL=$nats_url SANDBOX_CONFORMANCE_IMAGE=$image \
      cargo test --release --locked -p trogon-sandbox-conformance --test conformance \
      -- --ignored --exact firecracker_worker_conforms --nocapture --test-threads 1 2>"$work/conformance.err") |
    grep '^| ' || { tail -50 "$work/conformance.err" >&2; return 1; }
  tail -5 "$work/conformance.err" >&2
  echo "::group::firecracker worker log" >&2
  tail -80 "$work/worker.log" >&2
  echo "::endgroup::" >&2
}

case ${1:-} in
  build) cmd_build ;;
  measure) cmd_measure ;;
  *) echo "usage: $0 build|measure" >&2; exit 2 ;;
esac
