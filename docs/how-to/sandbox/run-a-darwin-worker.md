# Run a native Darwin worker on macOS

Run ARM64 Darwin guests on Apple Silicon using Virtualization.framework. The worker advertises Darwin/ARM64 native placement and requires signed broker dispatches. See [native Darwin capabilities and acceptance status](../../reference/sandbox/native-darwin-macos.md) before offering an image to tenants.

## Prepare the host and guest

Use an Apple Silicon Mac with virtualization available, a dedicated worker account, a private persistent state directory and operator-approved kernel, initrd and writable root-disk inputs. Obtain guest assets separately from worker executables. The guest must support the selected kernel arguments, VirtIO devices, and the guest agent's dynamic libraries and system calls.

Build `trogon-sandbox-actor-agent` for `aarch64-apple-darwin` with its server feature. Install it in the guest at `/usr/libexec/trogon-sandbox-actor-agent`. Install `rsworkspace/crates/sandbox/trogon-sandbox-guest-init/darwin/native/com.trogon.sandbox.actor.plist` in the guest's `/System/Library/LaunchDaemons`. Both files must be owned by root. Boot into multi-user mode.

Configure the isolated guest Ethernet interface as `192.0.2.2/24`; the worker endpoint is `192.0.2.1`. The guest service discovers a lease-specific credential disk and requires exactly one matching whole disk. Tenant egress remains denied while authenticated guest control is available.

Create `/workspace` in the guest before enabling structured file operations. An explicit command working directory becomes the file-operation root and must exist when the guest binds.

Install matching `trogon-sandbox-darwin-worker`, `trogon-sandbox-darwin-vm-host` and `trogon-sandbox-darwin-image` executables using the repository build or release workflow. Final published archive installation and checksum qualification remain pending. Do not infer release availability from the packaging source.

When qualifying a release archive, obtain its matching `.sha256` file through the release channel. Set `ARCHIVE` to the downloaded filename and `BINDIR` to the extracted directory. Verify both archive and extracted contents before using the binaries:

```sh
shasum -a 256 -c "$ARCHIVE.sha256"
tar -xzf "$ARCHIVE"
(cd "$BINDIR" && shasum -a 256 -c SHA256SUMS)
```

Checksums establish agreement with the supplied checksum files. Continue with signature, entitlement and real guest acceptance for the installed bytes.

## Sign and check the installed host

Set `DARWIN_HOST` to the installed VM host executable. Finish stripping or otherwise changing its bytes before signing. Set `SIGNING_IDENTITY` to an available signing identity; `-` selects ad hoc signing for local development. Run from the Rust workspace:

```sh
codesign --force --sign "$SIGNING_IDENTITY" \
  --entitlements crates/sandbox/trogon-sandbox-darwin-vm-host/virtualization.entitlements \
  "$DARWIN_HOST"
codesign --verify --strict "$DARWIN_HOST"
"$DARWIN_HOST" --doctor
```

Require `backend` to be `apple_virtualization` and `available` to be `true`. Check the `metal` and `live_mount` fields before configuring those devices. `memory_restore` is `false`. A successful doctor check establishes host prerequisites, not guest-image compatibility.

## Pin the image inputs

Set `IMAGE` to a fully qualified digest-pinned OCI image reference, `ASSET_DIR` to the local approved guest assets, and `GUEST_BOOT_ARGS` to the image builder's kernel arguments. Set `TROGON_SANDBOX_DARWIN_MANIFEST` to a new manifest filename. Its parent directory must already exist.

```sh
trogon-sandbox-darwin-image \
  --image "$IMAGE" --host "$DARWIN_HOST" \
  --kernel "$ASSET_DIR/kernel" --initrd "$ASSET_DIR/initrd" \
  --disk "$ASSET_DIR/disk.img" --boot-args "$GUEST_BOOT_ARGS" \
  --max-cpus 2 --max-memory-mib 1536 --startup-seconds 120 \
  --output "$TROGON_SANDBOX_DARWIN_MANIFEST"
```

The tool pins local inputs by digest and preserves an existing output file. Choose memory, CPU and startup bounds supported by the image. Replacing or re-signing the host requires a new manifest.

Enable optional features only when the image supports them:

| Image-tool option | Requirement |
|---|---|
| `--structured-file-ops` | Compatible guest filesystem API and an existing workspace root |
| `--application-preview` | Compatible guest HTTP forwarding and gateway preview configuration |
| `--metal` | Host doctor confirms Metal and the guest includes compatible compute support |
| `--workspace-shares "$SHARE_GRANTS"` | Tenant grants and guest VirtIO-FS support |
| `--cold-snapshot-retention-seconds 3600` | Eligible CPU-only disk captures retained for one hour |
| `--snapshot-max-count-per-tenant`, `--snapshot-max-bytes-per-tenant` | Snapshot quota bounds; zero disables new captures |

### Grant a live workspace

`SHARE_GRANTS` names a JSON array. Directory paths resolve relative to that file and must exist when generating the manifest. Keep grant files and directory parents under operator control. Grants default to read-only.

```json
[
  { "tenant": "review", "directory": "workspaces/project" },
  { "tenant": "build", "directory": "workspaces/project", "writable": true }
]
```

The share appears at `/workspace`. After mounting it, the worker sets the guest's `vfs.generic.virtiofs.entry_cache` to `0` so subsequent path lookups observe host atomic replacements. The image must provide `/bin/sysctl` and permit this setting. Failure rejects the lease and reclaims the guest. Repeated path opens incur additional host filesystem requests.

## Start the worker

Configure the broker signing key and worker public-key trust using [dispatch signing](./sign-worker-dispatches.md). Set `SANDBOX_DISPATCH_VERIFY=require`; this worker requires verified targeted dispatch. Configure the worker's NATS connection and permissions, and retain the private state directory across restarts.

```sh
trogon-sandbox-darwin-worker doctor \
  --manifest "$TROGON_SANDBOX_DARWIN_MANIFEST" --json

trogon-sandbox-darwin-worker \
  --manifest "$TROGON_SANDBOX_DARWIN_MANIFEST" \
  --state-dir "$TROGON_SANDBOX_DARWIN_STATE_DIR" \
  --worker-id darwin-worker-1 --max-leases 1
```

Doctor verifies pinned inputs and configured host capabilities without allocating a lease. Startup recovers retained state and authenticates each guest using lease-specific mutual TLS credentials.

Request a native lease with the sandbox CLI:

```sh
sandbox create --image "$IMAGE" --provider darwin_vm \
  --guest darwin/arm64 --execution-mode native --network-policy deny-all
```

In a lease spec, select `platform.guest` as `{"os":"darwin","architecture":"arm64","execution_mode":"native"}`. Whole-vCPU allocation is supported. Strict cumulative per-VM CPU-time budgets are refused on this host.

## Configure previews and settlement

For HTTP previews, enable `--application-preview`, configure gateway signing and its public URL, and declare application ports when creating the lease. The application listens on guest loopback. Follow [preview gateway setup](./expose-sandbox-ports.md). The gateway routes authenticated requests through the broker to the owning worker; it needs no inbound route to the VM. Release revokes preview access. Each request and response body is limited to 192 KiB and responses are buffered.

To settle quota after autonomous worker teardown, configure `TROGON_SANDBOX_TERMINAL_SIGNER_FILE` with a protected JSON file containing `deployment` and `seed`. The seed is a base64-encoded 32-byte Ed25519 seed, distinct from the dispatch signing key. Give each worker its own key and each deployment its own identifier. Restrict the file to the worker account and mount it read-only.

Configure every broker's `SANDBOX_TERMINAL_TRUST_FILE` with the same `deployment` and a `workers` object mapping worker IDs to arrays of base64-encoded public keys. Protect the trust file's integrity. Allow the broker to request and this worker to subscribe to `sandbox.provider.darwin_vm.worker.<worker_id>.terminal_status`.

The worker signs terminal status after its durable ledger confirms teardown of the same tenant, lease, worker, attempt and epoch. The broker reconciles exact cleanup before settling usage; repeated confirmation refunds the reservation once. Missing or mismatched status leaves reconciliation pending. Without enrolled trust, use explicit release, an idle policy or a wall deadline for settlement.

To rotate a receipt key, enroll the new public key alongside the old one, restart brokers, replace the worker secret and restart the worker, then remove the retired public key and restart brokers. Each broker accepts up to four public keys per worker. Retain worker state across restarts. Deployment permissions and enrolled receipt trust require acceptance in the configured deployment.

## Capture and upgrade safely

Cold snapshots capture the writable disk and restore into a new boot with fresh control credentials and processes. Capture requires a CPU-only lease, no live workspace mount, idle commands, closed terminals and a successful filesystem flush. Stop applications or use their backup procedure when application consistency matters; RAM and open transactions are not captured.

The startup example sets `--max-leases 1`, which is also the worker default. A child restored while its source is still running consumes another lease slot. To keep a parent and child active together, start the worker with enough capacity for both, for example:

```sh
trogon-sandbox-darwin-worker \
  --manifest "$TROGON_SANDBOX_DARWIN_MANIFEST" \
  --state-dir "$TROGON_SANDBOX_DARWIN_STATE_DIR" \
  --worker-id darwin-worker-1 --max-leases 2
```

Size host memory and vCPU capacity for the simultaneous guests. A cold reference does not transfer its retained source lease slot to a child. Each restore also reserves its own tenant CPU budget. Set explicit `spec.cpu_seconds` and `spec.memory_mib` in `Sandbox.fromSnapshot` options so the parent and children fit the tenant limits. The SDK default reserves 3600 CPU seconds for a restore; increasing `--max-leases` does not increase that quota. Retire an owned native capture using the helper in [snapshot capture and deletion](./snapshot-a-running-sandbox.md#provider-native-snapshots).

Snapshot compatibility binds the tenant, worker, host identity and verified boot inputs. Retain state, the old host binary, manifest and assets until snapshots expire or are deleted. A changed host digest is not an interchangeable restore target.

Before upgrading, finish or release active leases. Install the guest agent into a new image version as well as replacing host executables. Qualify the exact image and installed binaries with signed SDK/CLI commands, separate streams, exits including signals, binary files, terminal resize/close, preview expiry/release, restart quota settlement and owned-state cleanup. For enabled mounts and Metal, repeat the corresponding real-device checks. [Acceptance status and remaining gates](../../reference/sandbox/native-darwin-macos.md#remaining-qualification)
