# Run the Daytona worker

`trogon-sandbox-daytona-worker` subscribes to `sandbox.provider.daytona.lease`
and to the per-lease verbs under `sandbox.provider.daytona.*`, including
`sandbox.provider.daytona.cancel.>`. It provisions each lease as a Daytona
sandbox through the Daytona v2 HTTP API.

Broker clients request this provider with `daytona` in `provider_pref`.
`daytona-io` is accepted as an alias.

## Upgrade from Daytona v0

Drain v0 leases and finish pending cleanup with the v0 worker before upgrading.
The platforms have separate sandbox IDs. Keep the old worker and its ledger
available until it has released all its resources.

Use a project API key for the v2 project containing your images. Check that
your [migrated snapshots](https://www.daytona.com/docs/migrate-from-v0) are
available as named images, update the default image if needed, and remove any
v0 `DAYTONA_BASE_URL` override. Use the same project for the lifetime of a
dispatch ledger.

## Configure the worker

| Variable / flag | Purpose |
|-----------------|---------|
| `DAYTONA_API_KEY` / `--api-key` | Daytona v2 project API key. Required. Hidden from `--help` and logs. |
| `DAYTONA_BASE_URL` / `--api-url` | API base URL. Default `https://api.daytona.com`. |
| `DAYTONA_ORGANIZATION_ID` / `--organization-id` | Optional organization ID. Startup fails if the project key belongs to another organization. |
| `SANDBOX_NATS_URL` / `--nats-url` | NATS connection URL. Default `nats://127.0.0.1:4222`. |
| `SANDBOX_DISPATCH_FENCE_FILE` / `--dispatch-fence-file` | Journal that keeps dispatch fencing across worker restarts. Unset keeps it in memory. See [Sign worker dispatches](./sign-worker-dispatches.md). |
| `SANDBOX_DAYTONA_SNAPSHOT` / `--snapshot` | Daytona image to boot when a lease names no image. Default `sandbox-agent`. |
| `SANDBOX_DAYTONA_GUEST_ARCHITECTURE` / `--guest-architecture` | Set `arm64` or `amd64` to advertise a Linux guest platform and send that value as `cpu_arch` on every `POST /sandboxes`, even when a lease omits a guest preference. Leave unset to advertise no guest platform and let Daytona choose the architecture. Chart value `guestArchitecture`. |
| `SANDBOX_DAYTONA_REGIONS` / `--regions` | Comma-separated Daytona region IDs to advertise. Empty advertises no region choice. |
| `SANDBOX_DAYTONA_HTTP_TIMEOUT_SECS` / `--http-timeout-secs` | Timeout for Daytona requests in seconds. Default 300, minimum 1. A foreground command can extend the wait to its own timeout plus 10 seconds. |
| `SANDBOX_DAYTONA_START_TIMEOUT_SECS` / `--start-timeout-secs` | Seconds a sandbox may take to start or stop before the lease fails. Default 300, range 1 to 3600. |
| `SANDBOX_DAYTONA_COMMAND_SUPERVISOR` / `--command-supervisor` | Worker-host path to the static Linux command supervisor that ordinary detached commands run through. Give it together with its SHA-256 pin. See [Control detached commands](#control-detached-commands). |
| `SANDBOX_DAYTONA_COMMAND_SUPERVISOR_SHA256` / `--command-supervisor-sha256` | Lowercase hex SHA-256 of that exact artifact. Each flag requires the other, and a missing or invalid artifact or a pin that does not match refuses worker startup. |
| `SANDBOX_MAX_CONCURRENT_LEASES` / `--max-concurrent-leases` | Capacity announced in the heartbeat. Default 4. |
| `SANDBOX_DAYTONA_DISPATCH_LEDGER_FILE` / `--dispatch-ledger-file` | Dispatch ledger. Set it to have the worker take dispatches and cleanups addressed to it alone. See [Targeted dispatch](#targeted-dispatch). |

Observability flags such as `--metrics-addr` and `--otlp-endpoint` are shared
by all workers. See [Observe the sandbox stack](./observability.md).

## Targeted dispatch

With `SANDBOX_DAYTONA_DISPATCH_LEDGER_FILE` set and `SANDBOX_DISPATCH_VERIFY=require`,
the worker takes its id from the ledger and announces the `TargetedV1` dispatch
protocol. The broker then sends a Daytona lease to a worker that announces it
when one has capacity, and to legacy workers otherwise, so a fleet can move over
one worker at a time. A worker with a ledger whose signatures are not required
stays on the legacy protocol and logs a warning, since it could not authorize a
single cleanup.

- Each dispatch attempt is recorded in the ledger. A repeat of an attempt gets
  its first receipt, and an attempt that was cleaned up is refused.
- A cancel becomes a cleanup the worker must confirm. The broker keeps the lease
  as cancelling and retries the cleanup until the worker reports the sandbox
  deleted, so a delete that fails is retried instead of leaking the sandbox.
- A cleanup removes the lease's native snapshots that were not kept before it
  deletes the sandbox, the same as a cancel.
- A cleanup finds the sandbox by the attempt's receipt and its snapshots through
  snapshot custody, so it still works after the worker restarts. Until then, the
  heartbeat counts the sandboxes the ledger holds a receipt for, so a restart
  does not report their capacity as free.
- A cleanup runs only when it is signed for exactly the lease, worker, attempt
  and epoch it names.
- The worker keeps serving the shared lease subject, so legacy dispatches still
  reach it during a rollout.

Keep the ledger file on storage that survives a restart, and give each worker
its own file.

## Choose an image

A registry image reference names an image in the Daytona project. Use the
name or `img_` ID of a Linux image compatible with the configured architecture
and region. Omit registry hosts, tags, digests and pull credentials. An empty
repository uses `SANDBOX_DAYTONA_SNAPSHOT`. A native Daytona receipt restores
the captured filesystem as an image. The worker refuses other providers'
receipts and per-lease `vcpu_millis` or `disk_mib` overrides. When specifying
`CapabilityRequirements.image_kind`, use `provider_image`.

## How a lease maps to Daytona

| Wire field | Daytona |
|------------|---------|
| `spec.image` | `image` |
| `spec.env` | `env` |
| `tags` | Labels |
| `req.region` | `region_id` |
| `spec.network_policy` | Omit or allow all. The worker refuses restricted egress before allocation because it cannot verify enforcement. |
| `spec.idle_timeout_seconds` | `lifecycle_policy.idle_expiry_seconds` with the stop action, minimum 60 seconds |
| `ttl_seconds` | `lifecycle_policy.timeout_seconds` with the stop action |
| `spec.workspace` | An empty workspace creates `/workspace`. A clone workspace runs a git clone of the pinned commit into `/workspace`. |

The clone URL must use `https`, must not carry credentials, and must have no
query or fragment. Pass credentials as the clone auth. A host mount or an S3
volume workspace is refused, and so is any mount, because Daytona cannot bind
a worker host path into the sandbox.

## Lifecycle and native options

Use a bounded lease. Daytona enforces its own timeout, so the broker refuses
extensions after creation. The worker creates persistent sandboxes so pause
can stop the guest and resume can start it again. Files survive a stop.
Processes end. A repeated pause or resume has no effect.

Under `native.daytona`, set `auto_stop_interval` in minutes from 0 to 525600
to override the idle timeout. Zero disables idle expiry. Port previews are
private. The worker accepts `public: false` and refuses `public: true`,
`auto_archive_interval`, `auto_delete_interval`, `class` and `gpu` before
creating a sandbox.

## Snapshots

Give a running checkpoint a native name to capture the disk as a Daytona
image. Restore it with the native receipt. The worker cannot export that
image as an OCI artifact.

## Commands

- Commands run through the toolbox inside a guest capture script. The guest
  needs `sh`, `env` and `timeout`. Finite commands use the guest `timeout`
  utility. An explicit lease deadline requires a detached command and installs
  no finite timer.
- A detached command starts in the background and is polled by its command id.
  The capture directory is removed when the command is collected.
- `run_as_user` wraps the command in `sudo -n -u <user> env`, so the user needs
  passwordless sudo, as Daytona's default user has.
- Interactive commands use toolbox processes. Terminals use the Daytona SSH
  gateway. Live output streaming, named processes, sandbox users and groups,
  and command cancellation are unsupported.
- Ports are previewable, including after create (`supports_port_preview` and
  `supports_expose_after_create`).

## Control detached commands

Signalling an unfinished detached command needs the command supervisor.
Without `--command-supervisor` and `--command-supervisor-sha256`, a signal
request for such a command is denied.

1. Build a static Linux ELF supervisor for the guest architecture: x86-64 for a
   Node `x64` guest, AArch64 for `arm64`. The target is the guest, even when the
   worker runs on another operating system.
2. Compute its SHA-256 as 64 lowercase hex digits and start the worker with the
   artifact path and the digest.
3. Use an image that runs Linux with Node.js 22.7 or newer. Before releasing
   a detached command, the worker probes the guest platform and architecture,
   uploads the supervisor, and refuses the command when the guest does not
   qualify.

## Test the worker

```sh
cargo test -p trogon-sandbox-daytona-worker
```

## Related

- [Native passthrough and regions](./native-passthrough-and-regions.md)
- [Provider option matrix](../../reference/sandbox/provider-option-matrix.md)
