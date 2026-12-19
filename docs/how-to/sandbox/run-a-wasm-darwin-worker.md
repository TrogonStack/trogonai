# Configure a Darwin worker with Wasmtime

Use `trogon-sandbox-wasm-machine` to run an ARM64 Darwin guest through Wasmtime. Build and pin the host, core and guest as a set. Supply the binaries and guest image separately.

## Prepare a compatible guest image

Obtain an operator-approved ARM64 kernel, initial RAM disk, raw root disk and compatible emulator core separately. The supplied core and guest assets must support the same boot protocol, VirtIO devices, Darwin system calls and dynamic libraries. A successful source build or host doctor check does not establish OS compatibility.

The managed Darwin startup helper requires an `ext4` root filesystem, an `/sbin/mount` supporting `mount -t ext4 -o update,rw /dev/disk0s2 /`, and the guest interfaces `lo0` and `en0`. For structured file operations, prepare `/workspace` in the image or specify an existing writable working directory on every create and restore. The examples use `/tmp`.

For the first-party ARM64 image, use a guest libSystem with working ARM64 pthread entry points. The loader must copy the host's 256-byte `/chosen/random-seed` into the XNU device tree, clear the source and refuse missing, malformed or all-zero input. Verify that an incompatible boot without this seed stops before XNU. A loader that derives the seed from a virtual counter is unsuitable.

Build the minimal guest executables on Apple Silicon from the Rust workspace. These link flags match the first-party guest image builder. Install the results only in that guest image. The actor uses AWS-LC's non-FIPS system entropy configuration so it draws from XNU through `getentropy`. Use this configuration only with the fresh host seed handoff above. Keep the environment setting local to the actor build.

```sh
cargo rustc --locked --release -p trogon-sandbox-guest-init \
  --bin trogon-sandbox-darwin-init -- -C link-arg=-Wl,-dead_strip_dylibs,-no_adhoc_codesign
AWS_LC_SYS_NO_JITTER_ENTROPY=1 RUSTFLAGS="-C link-arg=-Wl,-dead_strip_dylibs" \
  cargo rustc --locked --release -p trogon-sandbox-actor-agent \
    --bin trogon-sandbox-actor-agent --no-default-features --features server \
    -- -C link-arg=-Wl,-no_adhoc_codesign
otool -L target/release/trogon-sandbox-darwin-init target/release/trogon-sandbox-actor-agent
```

Verify that both executables import only `/usr/lib/libSystem.B.dylib` and that all symbols resolve against the guest libraries. The minimal actor omits the native Git workspace preparation service. Use the image builder to install `trogon-sandbox-darwin-init` and `trogon-sandbox-actor-agent` at their matching `/usr/libexec/` paths inside the guest. For the first-party image, pass the executables to the builder as `--managed-init` and `--managed-actor`. Its PID 1 starts the helper. For a launchd image, install `rsworkspace/crates/sandbox/trogon-sandbox-guest-init/darwin/wasm/com.trogon.sandbox.actor.plist` as `/System/Library/LaunchDaemons/com.trogon.sandbox.actor.plist` in that image. Make the files root-owned and the binaries executable. Enable only one startup path.

Start the helper with `--managed-wasm-guest --interface en0`. The helper verifies the root mount, makes it writable if necessary, configures loopback and `10.0.2.15/24`, and adds a route to `192.0.2.1` through `10.0.2.2`. It then replaces itself with the actor using:

```text
--reverse-control 192.0.2.1:8110 --bootstrap-address 192.0.2.1:8111
```

The actor reads a fixed-size, lease-specific bootstrap sector and serves authenticated control through outbound guest connections. Bootstrap does not wait for connection closure. The host accepts only the control destinations; a public listener inside the guest is unnecessary. Run the helper inside the guest, since it changes the managed guest's root mount and network configuration.

## Pack and pin the boot inputs

Install matching source-built `trogon-sandbox-darwin-worker`, `trogon-sandbox-darwin-image`, `trogon-sandbox-wasm-machine` and `trogon-sandbox-pack-disk` executables. Set `WASM_HOST` to the machine executable and `MACHINE_CORE` to the compatible Wasm core. Set `RAW_DISK`, `KERNEL`, `INITRD` and `GUEST_BOOT_ARGS` to the approved guest inputs.

Use the image builder's managed boot arguments. For the first-party network driver these include `trogon_managed_net=1`. Leave `pdtime` out of the manifest. The managed host supplies current UTC seconds on each cold boot and refuses a caller-supplied value. The core selects a 1 GHz virtual counter for the Darwin boot profile. Linux and legacy checkpoints keep their 1 MHz counter. Guest elapsed time and the host CPU quota are independent.

Pack a quiescent, sector-aligned disk into a new directory.

```sh
trogon-sandbox-pack-disk --input "$RAW_DISK" --output "$PACKED_DIRECTORY"
```

Set `PACKED_DISK_DIGEST` to the printed `sha256:...` value. This identity covers the packed disk manifest and its chunk digests. Hashing `disk.json` alone produces a different identity.

### Optionally prepare a RAM template for new leases

Use an operator-controlled image with no preinstalled lease or application credentials. Install the [XNU checkpoint hook](https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-wasm-machine#clone-a-darwin-ram-checkpoint) before compiling the kernel. Include the managed network extensions in the rebuilt kernel collection and initrd. The interactive console's network configuration can leave the helper without `en0`.

Set `RAM_TEMPLATE` to an unused file in a private directory owned by the worker account. Run this command as that account after packing the disk.

```sh
GUEST_BOOT_ARGS="$GUEST_BOOT_ARGS -trgclone"
"$WASM_HOST" --prepare-ram-template "$RAM_TEMPLATE" \
  --kernel "$KERNEL" --initrd "$INITRD" --module "$MACHINE_CORE" \
  --disk "$PACKED_DIRECTORY/disk.json" --disk-sha256 "${PACKED_DISK_DIGEST#sha256:}" \
  --memory-mib 512 --cpus 1 --boot-args "$GUEST_BOOT_ARGS"
```

The host boots without a control sector or a network bridge. It stops at the first kernel checkpoint and refuses any transition to userspace before capture. Keep the file private. It contains kernel memory, including state established at boot. Clones share a kernel boot lineage. Use separate cold boots when workloads require independent boot identities.

Add `--ram-template "$RAM_TEMPLATE"` to the image command below and keep the same boot arguments and memory size. The trusted manifest pins the template digest. Rebuild the template when the core, kernel, initrd, packed disk, boot arguments or memory size changes. A console checkpoint or a running lease cannot serve as this template.

Each new lease restores a private machine and receives new host entropy and UTC before XNU returns to userspace. The actor starts after this handoff and receives its own lease credentials. Provider-native disk restores continue to cold boot with the disk overlay. Omit the template to cold boot every lease.

### Create the manifest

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
  --working-dir /tmp --cpu-seconds 60 --require-cpu-time-limit --memory-mib 512 --timeout 600000
```

For SDK callers, set `guest` to `{ os: 'darwin', architecture: 'arm64', execution_mode: 'wasm' }` and `providerPref` to `['darwin_vm']`, with the explicit image, `working_dir` and resource limits. See [the client API](https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-ws-client) for connection and lease cleanup. A Wasm lease is configured to run a Darwin guest OS through a Wasm emulator core; it is separate from a WASI application lease.

The CPU limit is enforced against host CPU consumed by the supervised machine process, including startup. Instruction fuel and the wall deadline are separate bounds. A deployment must advertise and satisfy the requested cumulative CPU-time capability. The example's resource settings do not establish that a particular OS image can become ready within them. Real-guest enforcement requires its own acceptance result.

## Qualify previews and snapshots

For an application preview, declare its port with `sandbox create --port`, run the service on guest loopback, and configure the [preview gateway](./expose-sandbox-ports.md). The gateway reaches the owning worker through the broker; it needs no direct network route to the guest. Qualification must cover preview access, expiry and lease release.

Managed captures contain disk changes and restore through a fresh boot with new control credentials. Finish commands, close terminals and flush application state before capture. They do not resume guest RAM or running processes. Capture and restore retain the tenant, worker and boot-input compatibility checks. Specify the CPU allowance, memory, working directory and guest target again on restore. Verify that a restored child reads the captured data even after the parent changes its copy.

```sh
sandbox --tenant "$TENANT" snapshots create "$LEASE_ID" --accept-native > "$RECEIPT"
sandbox --tenant "$TENANT" create --from-snapshot "$RECEIPT" \
  --provider darwin_vm --guest darwin/arm64 --execution-mode wasm \
  --network-policy deny-all --working-dir /tmp --cpu-seconds 60 --require-cpu-time-limit \
  --memory-mib 512 --timeout 600000
sandbox --tenant "$TENANT" snapshots delete "$RECEIPT"
```

Use the same authenticated tenant context for capture, restore and deletion. A concurrent source and child require independent worker slots, memory and tenant CPU reservations. Keep the receipt until cleanup is confirmed. SDK callers use `snapshot({ acceptNative: true })`, `Sandbox.fromSnapshot` with the explicit Wasm target, and `Sandbox.deleteNativeSnapshot`. See [snapshot capture and deletion](./snapshot-a-running-sandbox.md#provider-native-snapshots).

The standalone console, browser host and machine library also provide full machine checkpoints that include RAM and disk state. Those artifacts have their own core and disk identity checks. They are separate from managed provider-native cold captures. See [the machine and console guide](https://github.com/TrogonStack/trogonai/tree/main/rsworkspace/crates/sandbox/trogon-sandbox-wasm-machine) and [browser host guide](https://github.com/TrogonStack/trogonai/tree/main/tsworkspace/packages/sandbox-wasm-host).

Before offering this backend to tenants, qualify the exact host, core and guest bytes through authenticated startup, SDK/CLI commands and files, CPU exhaustion, previews, cold capture/restore/deletion, disconnect, worker restart and owned-state cleanup. Record the exact input digests and the result of each test. Repeat the checks when any input changes.
