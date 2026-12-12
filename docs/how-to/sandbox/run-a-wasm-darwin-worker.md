# Configure a Darwin worker with Wasmtime

The Darwin worker can select `trogon-sandbox-wasm-machine` as its Wasmtime host for an ARM64 guest. This guide describes source setup and the implemented deployment contract. Real Darwin guest startup and complete SDK/CLI acceptance remain unverified for this backend. Binary and guest-image delivery remain deferred.

## Prepare a compatible guest image

Obtain an operator-approved ARM64 kernel, initial RAM disk, raw root disk and compatible emulator core separately. The supplied core and guest assets must support the same boot protocol, VirtIO devices, Darwin system calls and dynamic libraries. A successful source build or host doctor check does not establish OS compatibility.

The managed Darwin startup helper requires an `ext4` root filesystem, an `/sbin/mount` supporting `mount -t ext4 -o update,rw /dev/disk0s2 /`, and the guest interfaces `lo0` and `en0`. Prepare `/workspace` in the image before enabling structured file operations.

Build the guest executables from the Rust workspace:

```sh
cargo build --locked -p trogon-sandbox-guest-init \
  --bin trogon-sandbox-darwin-init --target aarch64-apple-darwin
cargo build --locked --release -p trogon-sandbox-actor-agent \
  --bin trogon-sandbox-actor-agent --features server \
  --target aarch64-apple-darwin
```

Use the image builder to install `trogon-sandbox-darwin-init` and `trogon-sandbox-actor-agent` at their matching `/usr/libexec/` paths inside the guest. Install `rsworkspace/crates/sandbox/trogon-sandbox-guest-init/darwin/wasm/com.trogon.sandbox.actor.plist` as `/System/Library/LaunchDaemons/com.trogon.sandbox.actor.plist` in that image. Make the files root-owned and the binaries executable. The guest must boot far enough to load this launch daemon.

The plist starts the helper with `--managed-wasm-guest --interface en0`. The helper verifies the root mount, makes it writable if necessary, configures loopback and `10.0.2.15/24`, and adds a route to `192.0.2.1` through `10.0.2.2`. It then replaces itself with the actor using:

```text
--reverse-control 192.0.2.1:8110 --bootstrap-address 192.0.2.1:8111
```

The actor reads a fixed-size, lease-specific bootstrap sector and serves authenticated control through outbound guest connections. Bootstrap does not wait for connection closure. The host accepts only the control destinations; a public listener inside the guest is unnecessary. Run the helper through the guest plist, since it changes the managed guest's root mount and network configuration.

## Pack and pin the boot inputs

Install matching source-built `trogon-sandbox-darwin-worker`, `trogon-sandbox-darwin-image`, `trogon-sandbox-wasm-machine` and `trogon-sandbox-pack-disk` executables. Set `WASM_HOST` to the machine executable and `MACHINE_CORE` to the compatible Wasm core. Set `RAW_DISK`, `KERNEL`, `INITRD` and `GUEST_BOOT_ARGS` to the approved guest inputs.

Pack a quiescent, sector-aligned disk into a new directory:

```sh
trogon-sandbox-pack-disk --input "$RAW_DISK" --output "$PACKED_DIRECTORY"
```

Set `PACKED_DISK_DIGEST` to the printed `sha256:...` value. This identity covers the packed disk manifest and its chunk digests. Hashing `disk.json` alone produces a different identity.

Set `IMAGE` to a fully qualified, digest-pinned OCI reference used to identify this image to the broker. Set `TROGON_SANDBOX_DARWIN_MANIFEST` to a new manifest filename whose parent exists. The image tool pins the local executable, core and boot files; it does not fetch an image from that reference.

```sh
trogon-sandbox-darwin-image \
  --image "$IMAGE" --host "$WASM_HOST" \
  --module "$MACHINE_CORE" --packed-disk-digest "$PACKED_DISK_DIGEST" \
  --kernel "$KERNEL" --initrd "$INITRD" \
  --disk "$PACKED_DIRECTORY/disk.json" --boot-args "$GUEST_BOOT_ARGS" \
  --max-cpus 1 --max-memory-mib 512 --startup-seconds 600 \
  --structured-file-ops --application-preview \
  --cold-snapshot-retention-seconds 3600 \
  --snapshot-max-count-per-tenant 4 \
  --snapshot-max-bytes-per-tenant "$SNAPSHOT_BYTE_QUOTA" \
  --output "$TROGON_SANDBOX_DARWIN_MANIFEST"
```

Choose memory, startup and snapshot quotas for the approved image and deployment. The example's startup bound is not a measured boot-time promise. `SNAPSHOT_BYTE_QUOTA` counts logical disk bytes, so budget for the full source disk per retained capture. Zero snapshot count or byte quota disables new captures. Omit the snapshot options to disable capture entirely.

`--module` and `--packed-disk-digest` are a required pair. This configuration supports one vCPU and at most 2048 MiB guest memory. The tool refuses Metal, nonempty workspace-share grants, the model relay and the Git relay for this backend. Set `--structured-file-ops` and `--application-preview` only for a guest that implements those services. Changing a pinned executable, core, kernel, initrd or disk manifest requires a new manifest.

## Start and select the worker

Configure authenticated NATS access and [signed worker dispatches](./sign-worker-dispatches.md). Set `SANDBOX_DISPATCH_VERIFY=require`, retain a private worker state directory across restarts, and configure worker permissions for its assigned identity.

```sh
trogon-sandbox-darwin-worker doctor \
  --manifest "$TROGON_SANDBOX_DARWIN_MANIFEST" --json

trogon-sandbox-darwin-worker \
  --manifest "$TROGON_SANDBOX_DARWIN_MANIFEST" \
  --state-dir "$TROGON_SANDBOX_DARWIN_STATE_DIR" \
  --worker-id darwin-wasm-1 --max-leases 2
```

Require the doctor report to identify the Wasmtime backend. Doctor verifies host inputs and the managed core ABI without proving guest readiness. The worker must subsequently complete authenticated guest binding before a lease becomes usable.

Create a lease with an explicit Wasm target and bounded CPU, memory and wall lifetime:

```sh
sandbox --tenant "$TENANT" create --image "$IMAGE" --provider darwin_vm \
  --guest darwin/arm64 --execution-mode wasm --network-policy deny-all \
  --cpu-seconds 60 --require-cpu-time-limit --memory-mib 512 --timeout 600000
```

For SDK callers, set `guest` to `{ os: 'darwin', architecture: 'arm64', execution_mode: 'wasm' }` and `providerPref` to `['darwin_vm']`, with the explicit image and resource limits. See [the client API](https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-ws-client) for connection and lease cleanup. A Wasm lease is configured to run a Darwin guest OS through a Wasm emulator core; it is separate from a WASI application lease. A successful real-OS boot with the exact worker, core and guest image set remains unverified.

The CPU limit is enforced against host CPU consumed by the supervised machine process, including startup. Instruction fuel and the wall deadline are separate bounds. A deployment must advertise and satisfy the requested cumulative CPU-time capability. The example's resource settings do not establish that a particular OS image can become ready within them. Real-guest enforcement requires its own acceptance result.

## Qualify previews and snapshots

For an application preview, declare its port with `sandbox create --port`, run the service on guest loopback, and configure the [preview gateway](./expose-sandbox-ports.md). The gateway reaches the owning worker through the broker; it needs no direct network route to the guest. Qualification must cover preview access, expiry and lease release.

Managed captures contain disk changes and restore through a fresh boot with new control credentials. Finish commands, close terminals and flush application state before capture. They do not resume guest RAM or running processes. Capture and restore retain the tenant, worker and boot-input compatibility checks. Unit and synthetic tests cover the custody mechanics; real-OS capture and restore for this backend remain unverified.

```sh
sandbox --tenant "$TENANT" snapshots create "$LEASE_ID" --accept-native > "$RECEIPT"
sandbox --tenant "$TENANT" create --from-snapshot "$RECEIPT" \
  --provider darwin_vm --guest darwin/arm64 --execution-mode wasm \
  --network-policy deny-all --cpu-seconds 60 --require-cpu-time-limit \
  --memory-mib 512 --timeout 600000
sandbox --tenant "$TENANT" snapshots delete "$RECEIPT"
```

Use the same authenticated tenant context for capture, restore and deletion. A concurrent source and child require independent worker slots, memory and tenant CPU reservations. Keep the receipt until cleanup is confirmed. SDK callers use `snapshot({ acceptNative: true })`, `Sandbox.fromSnapshot` with the explicit Wasm target, and `Sandbox.deleteNativeSnapshot`. See [snapshot capture and deletion](./snapshot-a-running-sandbox.md#provider-native-snapshots).

The standalone console, browser host and machine library also provide full machine checkpoints that include RAM and disk state. Those artifacts have their own core and disk identity checks. They are separate from managed provider-native cold captures. See [the machine and console guide](https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-wasm-machine) and [browser host guide](https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-wasm-host).

Before offering this backend to tenants, qualify the exact host, core and guest bytes through authenticated startup, SDK/CLI commands and files, CPU exhaustion, previews, cold capture/restore/deletion, disconnect, worker restart and owned-state cleanup. These real-OS workflows remain unverified. Retained source, synthetic and checkpoint checks do not establish their completion.
