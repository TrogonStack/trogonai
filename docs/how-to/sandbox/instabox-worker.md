# Run the InstaBox worker

`trogon-sandbox-instabox-worker` subscribes to the targeted dispatch and cleanup
subjects for its worker id and to the per-lease verbs under
`sandbox.provider.instabox.*`. It provisions each lease as one InstaBox Linux
machine and deletes the machine when the lease ends.

Broker clients request this provider with `instabox` in `provider_pref`.

## Prepare a worker

1. Create an InstaBox API key and provide it as `INSTABOX_API_KEY` through the
   worker's secret configuration. Grant the machine write and delete scopes the
   worker needs to create, inspect, operate and remove its machines. The worker
   never logs the key and sends it only to the configured API endpoint.
1. Choose the InstaBox template every lease boots from. The template must
   provide `bash`, which the InstaBox exec endpoint uses. The hosted-provider
   acceptance flow also needs Node.js and the standard userland commands `sh`,
   `sleep`, `mkdir`, `pwd`, `nohup` and `true`, so a bash-only template is not
   enough. Check the templates available to the workspace with
   `instabox templates`.
1. Set `TROGON_SANDBOX_NATS_URL` to the broker's NATS account.
1. Set `SANDBOX_DISPATCH_VERIFY=require` and the broker's public keys, as
   [Sign worker dispatches](./sign-worker-dispatches.md) describes. The worker
   runs a cleanup only when the broker signed it, so without required
   signatures it announces legacy dispatch, which it does not serve, and gets
   no leases.
1. Start the worker binary with the settings below.
1. Request an `instabox` lease through the broker whose image names the
   configured template. Verify create, command, file, port, pause and cleanup
   flows against the account before treating the deployment as accepted.

## Configure the worker

| Variable / flag | Purpose |
|-----------------|---------|
| `TROGON_SANDBOX_NATS_URL` / `--nats-url` | NATS connection URL. Default `nats://127.0.0.1:4222`. |
| `INSTABOX_API_KEY` / `--key` | InstaBox API key. Required. Hidden from `--help` and logs. |
| `TROGON_SANDBOX_INSTABOX_API_URL` / `--endpoint` | API endpoint. Default `https://api.instabox.sh`. It must be HTTPS unless it is a loopback address. |
| `TROGON_SANDBOX_INSTABOX_TEMPLATE` / `--template` | Template every lease boots from. Required. |
| `TROGON_SANDBOX_INSTABOX_STATE_DIR` / `--state-dir` | Directory holding the worker identity and dispatch ledger. Default `/var/lib/trogon-sandbox-instabox`. One worker owns it at a time. |
| `--max-leases` | Capacity announced in the heartbeat. Default 4. |
| `--boot-timeout-seconds` | How long a machine may take to be created or become ready. Default 300. |
| `TROGON_SANDBOX_WORKER_ID` | Asserts the durable worker id. A mismatch stops the worker. |

Keep the state directory on storage that survives a restart, and give each
worker its own directory. On startup, recovery deletes machines that carry the
worker's ownership metadata instead of adopting them into new leases. A
graceful shutdown also deletes the machines the worker owns.

For a Helm deployment, set `persistence.existingClaim` to a PVC that supports
the pod's `fsGroup`. The chart mounts it at `persistence.mountPath`. If you
override `stateDir`, put it beneath that mount so the worker can create the
directory and set its permissions. If recovery needs a longer startup budget,
increase `startupProbe.failureThreshold`. The startup probe runs every five
seconds.

## How a lease maps to InstaBox

| Wire field | InstaBox |
|------------|----------|
| `spec.image` | The configured template. Any other image, and snapshot restore, is refused. |
| `spec.env` | Base environment for commands in the lease. Values are visible inside the machine, so do not put secrets in them. |
| `spec.vcpu_millis`, `spec.memory_mib` | Fitted to the smallest InstaBox machine size that satisfies both requests. A request larger than every supported size is refused. |
| `spec.cpu_seconds` | Reserved against the tenant's CPU quota by the broker. InstaBox offers no cumulative CPU time limit, so it refuses leases that require one. |
| `spec.disk_mib` | Refused. The template and workspace determine the disks. |
| `spec.working_dir` | Working directory for commands. It must be an absolute path other than `/`. The default is the InstaBox home directory, `/data/home`. |
| `spec.exposed_ports` | Ports published as InstaBox HTTPS URLs. |
| `spec.network_policy` | A user-defined policy is refused. The baseline does not enforce egress policy or advertise domain allowlists or network-policy updates. |
| `persistent` | Must be false. Persistent and prewarmed leases are not part of the baseline. |

The broker owns the lease TTL and cleanup. The worker does not use an InstaBox
lifetime timeout to expire a lease.

The worker refuses privileged access, sandbox users, drives, remote mounts,
workspace sources other than empty, secret bindings, filesystem policy and
platform-specific options.

## Commands

The worker runs a foreground command through InstaBox's exec endpoint and
returns its stdout, stderr, exit code, timeout state and truncation state. The
command array is sent as InstaBox `argv`, without shell parsing. The worker
passes the working directory, environment and deadline to InstaBox, and applies
the request's output cap to the captured result.

InstaBox limits a foreground command to 600 seconds. Without streaming, it
retains at most 1 MiB of stdout and 1 MiB of stderr. The baseline does not
advertise live output streaming, interactive stdin, detached command handles,
command cancellation, terminals or file watches.

## Files

File reads and writes use InstaBox's native file endpoints, so binary content
does not pass through a shell or base64 encoding. Writes preserve the requested
file mode. Directory transfer, file search, archives and file watches are not
part of the baseline.

InstaBox file routes require a running machine. Resume a manually paused
machine before reading or writing its files.

## Ports

An exposed port is published through the InstaBox ports API and returned as an
HTTPS URL. The baseline publishes public URLs: anyone who learns a URL can
reach the whole service on that port until the machine is deleted. The worker
returns the URL only to the lease's caller and never returns the API key.

InstaBox accepts ports 1024 through 65535, except reserved ports 5901 and 6768,
and allows at most 16 published ports per machine.

## Pause and resume

Pause maps to InstaBox suspend, and resume maps to InstaBox resume. Resume
succeeds only when InstaBox reports that it preserved memory and running
processes. If InstaBox instead boots a fresh machine with the same files, the
worker reports the resume as failed rather than claiming a memory restore.
Disk-only suspend is unsupported.

A machine paused through the worker stays offline until it is resumed. InstaBox
can also pause a machine after it has been idle; that machine wakes on the next
command, file request or visit to a published port.

## Limits

- No worker-managed snapshots, checkpoints, restores, forks or in-place
  rollback. InstaBox snapshots exist, but the baseline does not expose them as
  sandbox snapshot receipts, and `spec.image` names a template rather than a
  snapshot.
- No terminals, file watches, interactive stdin or live output streaming.
- No worker-managed egress allowlists or general network-policy controls.
- InstaBox chooses the machine's region. Machine sizes and templates remain
  subject to the workspace's plan.

## Test the worker

```sh
cargo test -p trogon-sandbox-instabox-worker
```

The default suite runs against a local HTTP fake of the InstaBox API. Tests that
exercise NATS start it in a container through Docker.

The live test needs a real `INSTABOX_API_KEY` and runs only when
`TROGON_SANDBOX_INSTABOX_LIVE_TEST=1` is set. It creates and deletes a real
machine, which can incur InstaBox usage charges:

```sh
TROGON_SANDBOX_INSTABOX_LIVE_TEST=1 \
TROGON_SANDBOX_INSTABOX_TEMPLATE='agent-browser' \
cargo test -p trogon-sandbox-instabox-worker --test live -- --ignored
```

Replace `agent-browser` with a template the API key's workspace can create.

## Related

- [Sandbox providers](../../reference/sandbox-providers.md)
- [Expose sandbox ports](./expose-sandbox-ports.md)
- [Pause idle sandboxes](./pause-idle-sandboxes.md)
