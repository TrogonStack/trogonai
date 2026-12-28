# Run a native Darwin worker on macOS

Run ARM64 Darwin guests on Apple Silicon using Virtualization.framework. The worker advertises Darwin/ARM64 native placement and requires signed broker dispatches. See [native Darwin capabilities and acceptance status](../../reference/sandbox/native-darwin-macos.md) before offering an image to tenants.

For Darwin guests executed by Wasmtime, follow [Configure a Darwin worker with Wasmtime](./run-a-wasm-darwin-worker.md). That backend uses its own guest startup helper and control transport. Real guest startup and complete SDK/CLI acceptance remain unverified for the Wasmtime backend.

## Optional host account setup

Skip this step if you already have a dedicated worker account. This helper creates one local macOS account for the host worker. It leaves guest accounts, service startup and sudo rules unchanged.

Choose an unused numeric user ID from 400 through 499 under your site's allocation policy. Check for files that still belong to that ID. The example uses 479. Run these commands from a trusted repository checkout with the Xcode command line tools installed.

```sh
work="$(mktemp -d)"
swiftc -parse-as-library devops/macos/WorkerAccount.swift -o "$work/worker-account"
"$work/worker-account" --preview 479
```

Review the preview. Run the next command only if the name, ID and home are available. Avoid concurrent account changes during setup.

```sh
sudo "$work/worker-account" --create 479
id _trogonsandbox
ls -lde /Users/trogonsandbox
```

Check that the hidden account belongs to staff and has no admin membership. The helper sets the shell to `/usr/bin/false` and the password field to `*`. Check that the worker owns its home with mode `0700` and no additional access grants.

The helper refuses an existing name, ID or home. If setup fails, inspect the directory record and home before retrying. The helper never deletes them. Keep the worker stopped until you verify both.

Configure your service manager to run the worker as `_trogonsandbox`. Use a private directory under its home for `TROGON_SANDBOX_DARWIN_STATE_DIR`. Keep the worker executable and service configuration under administrator control.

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

| Image-tool option                                                      | Requirement                                                                  |
| ---------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `--structured-file-ops`                                                | Compatible guest filesystem API and an existing workspace root               |
| `--application-preview`                                                | Compatible guest HTTP forwarding and gateway preview configuration           |
| `--model-relay-tenant "$TENANT" --model-relay-host-port "$RELAY_PORT"` | A dedicated model relay listening on the Mac at `127.0.0.1:$RELAY_PORT`      |
| `--metal`                                                              | Host doctor confirms Metal and the guest includes compatible compute support |
| `--workspace-shares "$SHARE_GRANTS"`                                   | Tenant grants and guest VirtIO-FS support                                    |
| `--cold-snapshot-retention-seconds 3600`                               | Eligible CPU-only disk captures retained for one hour                        |
| `--snapshot-max-count-per-tenant`, `--snapshot-max-bytes-per-tenant`   | Snapshot quota bounds; zero disables new captures                            |

### Enable a tenant model relay

Configure a dedicated service on the worker Mac that accepts model requests on an IPv4 loopback port. Give that service only the provider credentials and operations it needs. Keep the service and its configuration under operator control. The worker forwards bytes to this one service, so the service must restrict which upstream requests it accepts.

Generate a new manifest with `--model-relay-tenant "$TENANT" --model-relay-host-port "$RELAY_PORT"`. Use a matching signed VM host whose `--doctor` report enables `model_relay`. The relay is enabled only for the configured tenant and requests with `provider_pref: ["darwin_vm"]`, an explicit `darwin/arm64` native guest, and this network policy:

```json
{
  "user_defined": {
    "rules": [],
    "allow_ranges": ["192.0.2.1:8180"],
    "deny_ranges": [],
    "opaque_tunnels": "allow"
  }
}
```

The guest connects to `192.0.2.1:8180` over the VM's isolated Ethernet link. The VM host accepts TCP on that one address and dials the configured loopback relay port on the Mac. The connection can carry HTTP or TLS depending on the relay. The guest has no route to other host ports and receives its own application configuration separately. A lease using `deny_all` never starts the relay listener. Cold capture is unavailable while a relay is enabled for the lease.

To verify the transport against a loopback HTTP fixture, set `TROGON_DARWIN_NATIVE_MANIFEST` to an image manifest with the matching signed VM host and a native guest containing `curl`. From the Rust workspace, run:

```sh
cargo test -p trogon-sandbox-darwin-runtime --test model_relay -- --ignored
```

### Grant a live workspace

`SHARE_GRANTS` names a JSON array. Directory paths resolve relative to that file and must exist when generating the manifest. Keep grant files and directory parents under operator control. Grants default to read-only.

```json
[
  { "tenant": "review", "directory": "workspaces/project" },
  { "tenant": "build", "directory": "workspaces/project", "writable": true }
]
```

The share appears at `/workspace`. After mounting it, the worker sets the guest's `vfs.generic.virtiofs.entry_cache` to `0` so subsequent path lookups observe host atomic replacements. The image must provide `/bin/sysctl` and permit this setting. Failure rejects the lease and reclaims the guest. Repeated path opens incur additional host filesystem requests.

### Use a managed Git workspace

Install `trogon-sandbox-workspace-slots` on the same Mac as the worker. The macOS ARM64 release workflow includes the pool CLI and its optional NATS service. Create a pool configuration with an absolute canonical path on a private volume or directory owned by the worker account. Use case-sensitive APFS when the repository contains filenames that differ only by case. Give each worker in the deployment its own pool path.

```json
{
  "root": "/Volumes/WorkspacePool/worker-1",
  "slot_count": 4,
  "repositories": {
    "project": "ssh://git@example.com/team/project.git"
  }
}
```

Keep upstream credentials in the host account. The configuration takes repository aliases and credential-free URLs. The pool fetches into a private template and materializes each reservation as an independent checkout. Initialize the pool under the worker account and use its output as the image tool's workspace grants:

```sh
trogon-sandbox-workspace-slots --config "$POOL_CONFIG" init --tenant "$TENANT" > "$SHARE_GRANTS"
```

Generate a manifest with `--workspace-shares "$SHARE_GRANTS"`. Grant the tenant those exact slot paths in the broker's host mount policy. Start the worker with `--workspace-slots-config "$POOL_CONFIG" --workspace-slots-tenant "$TENANT"` in addition to its normal arguments. Keep the pool's parent directories outside any writable workspace share and protect them from modification by guest users.

To acquire a checkout and mount it:

```sh
trogon-sandbox-workspace-slots --config "$POOL_CONFIG" acquire \
  --repository project --revision refs/heads/main > "$RESERVATION"

sandbox --tenant "$TENANT" create --image "$IMAGE" --workspace-reservation "$RESERVATION"
```

The guest sees the checkout at `/workspace`, and the host can access the directory in the reservation response. Treat files the guest changed as untrusted.

Managed slots use Git's normal index refresh by default. In a test deployment with a compatible guest agent, `"prepare_git_index": true` in the pool configuration opts into preparing the index of a newly acquired, untouched APFS clone. The worker consumes that reservation's one-time metadata witness, mounts the workspace through its private guest control connection, and finishes index preparation before binding the lease. Old guest images, unsupported index formats, and checkouts whose metadata changed still use Git's normal refresh. Keep this setting disabled for production until the exact worker and guest image pass signed startup qualification.

```sh
sandbox exec "$LEASE_ID" --stdio --cwd /workspace -- /bin/cat
```

Use `--stdio` for programs that exchange data through standard input and output. It keeps stdout and stderr separate, forwards input closure to the guest, and returns the guest process's exit code. Use a guest image with detached stream support and keep broker command logs enabled.

After stopping or deleting the sandbox, save any results you want to keep, then release the reservation. Release clears the checkout and returns the slot to the pool. Set `RESERVATION_ID` from the acquisition response.

```sh
trogon-sandbox-workspace-slots --config "$POOL_CONFIG" release --reservation-id "$RESERVATION_ID"
```

If acquisition needs to survive a lost reply, supply your own random version 4 UUID with `--reservation-id` and retry with the same ID and arguments. The worker refuses to mount a slot under any other lease request key. If a lease is still using a slot, release refuses to clear it.

For NATS callers, run `trogon-sandbox-workspace-slot-service --config "$POOL_CONFIG" --worker "$WORKER_ID"` as the pool owner. Give trusted callers publish access to `sandbox.workspace.slots.<worker_id>.acquire` and `sandbox.workspace.slots.<worker_id>.release` and subscribe access to their reply inboxes. Give the service subscribe access to those subjects and permission to answer request inboxes. Use one service per worker ID and limit permissions to callers authorized to allocate or clean up that worker's pool.

An acquire request is `{"id":"<uuidv4>","repository":"project","revision":"refs/heads/main"}` with an optional `branch`. Success returns `{"outcome":"acquired","reservation":{...}}`. Use the reservation's path in a writable `HostMount` request and its ID as the lease request's `idempotency_key`. Release takes `{"id":"<uuidv4>"}` and returns `{"outcome":"released"}` on success. A rejected response includes a machine-readable `reason`. Retrying with the same reservation ID does not allocate another slot.

### Enable remote Git for a managed workspace

Run the broker and Darwin worker on the same Mac under the same user. Create a private socket directory with mode `0700`. Use a short, canonical absolute path so the attempt-specific Unix socket names fit. Set `SANDBOX_GIT_RELAY_CONFIG` in the broker environment to the path of an operator-owned JSON file.

```json
{
  "socket_directory": "/Volumes/PrivateRelay/git",
  "grants": [
    {
      "tenant": "build",
      "worker": "darwin-1",
      "pool_config": "/Volumes/WorkspacePool/worker-1.json",
      "repository_id": "project",
      "repository": "https://git.example.com/team/project.git",
      "fetch": {
        "reference": "project-git-fetch",
        "authentication": { "kind": "bearer" }
      },
      "push": {
        "reference": "project-git-push",
        "authentication": { "kind": "basic", "username": "git" }
      }
    }
  ]
}
```

Use the same HTTPS URL in the workspace pool's `repositories` map. Omit `fetch` or `push` to withhold that operation. Select bearer or Basic authentication according to the upstream server. For each operation, pass the credential JSON on standard input to `trogon-sandbox-admin credential set --tenant "$TENANT" git "$CREDENTIAL_ID"`. Use the reference as the credential ID. The JSON uses `kind` set to `git_http_token`, the exact `repository`, an `operation` of `fetch` or `push`, and the upstream `token`. Run the broker with tenant authorization, signed dispatch, durable committed credential policy, and the same `SANDBOX_KMS_KEY` used by the admin command.

For an upstream with a private certificate authority, set `repository_ca_file` in that grant to the path to its PEM certificate. The broker adds the CA for that repository and still verifies the HTTPS hostname. Configure the host Git account that populates the pool to trust the upstream separately.

Use a guest image with Git and its matching `git-remote-http` executable. If the guest layout differs from Git's compiled paths, point T3's `gitCommand` at a guest launcher that sets `GIT_EXEC_PATH` to the helper directory, puts the guest Git directory on `PATH`, and invokes Git. The guest Git client uses HTTP to reach the isolated relay. The relay uses HTTPS to reach the upstream repository.

Generate the worker image manifest with `--git-relay-tenant "$TENANT" --git-relay-socket-root "$GIT_RELAY_SOCKET_DIR"`. Use the same socket directory as the broker. Request the fetch and push routes with `--darwin-git-fetch-relay` and `--darwin-git-push-relay` on `sandbox create`, together with `--workspace-reservation`. The guest URLs are `http://192.0.2.1:8181/repository.git` for fetch and `http://192.0.2.1:8182/repository.git` for push. The host authenticates the request to the configured upstream after verifying the exact running attempt and its committed policy. The guest receives the Git response through its isolated network link.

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
