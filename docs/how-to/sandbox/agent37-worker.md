# Run the Agent37 worker

`trogon-sandbox-agent37-worker` subscribes to the targeted dispatch and cleanup
subjects for its worker id and to the per-lease verbs under
`sandbox.provider.agent37.*`. It provisions each lease as one Agent37 instance
and deletes the instance when the lease ends.

Broker clients request this provider with `agent37` in `provider_pref`.

## Prepare a worker

1. Create an Agent37 API key and provide it as `AGENT37_API_KEY` through the
   worker's secret configuration. The worker never logs it and sends it only to
   the configured endpoint.
1. Choose the Agent37 template every lease boots from. The template must provide
   `sh`, `timeout`, `mktemp`, `base64`, `dd`, `env`, `mv`, `chmod` and `rm`.
1. Set `TROGON_SANDBOX_NATS_URL` to the broker's NATS account.
1. Set `SANDBOX_DISPATCH_VERIFY=require` and the broker's public keys, as
   [Sign worker dispatches](./sign-worker-dispatches.md) describes. The worker runs
   a cleanup only when the broker signed it, so without required signatures it
   announces legacy dispatch, which it does not serve, and gets no leases.
1. Start the worker binary with the settings below.
1. Request an `agent37` lease through the broker whose image names the template.
   Verify create, command, file, port and pause flows against the account before
   treating the deployment as accepted.

## Configure the worker

| Variable / flag | Purpose |
|-----------------|---------|
| `TROGON_SANDBOX_NATS_URL` / `--nats-url` | NATS connection URL. Default `nats://127.0.0.1:4222`. |
| `AGENT37_API_KEY` / `--key` | Agent37 API key. Required. Hidden from `--help` and logs. |
| `TROGON_SANDBOX_AGENT37_API_URL` / `--endpoint` | API endpoint. Default `https://api.agent37.com`. It must be HTTPS unless it is a loopback address. |
| `TROGON_SANDBOX_AGENT37_TEMPLATE` / `--template` | Template every lease boots from. Required. |
| `TROGON_SANDBOX_AGENT37_STATE_DIR` / `--state-dir` | Directory holding the worker identity and dispatch ledger. Default `/var/lib/trogon-sandbox-agent37`. One worker owns it at a time. |
| `--max-leases` | Capacity announced in the heartbeat. Default 4. |
| `--boot-timeout-seconds` | How long an instance may take to run or wake. Default 300. |
| `TROGON_SANDBOX_WORKER_ID` | Asserts the durable worker id. A mismatch stops the worker. |

On start the worker deletes every instance that carries its ownership metadata,
so a restart never leaves instances behind.

## How a lease maps to Agent37

| Wire field | Agent37 |
|------------|---------|
| `spec.image` | The configured template. Any other image, and native snapshot restore, is refused. |
| `spec.vcpu_millis`, `spec.memory_mib` | The smallest offered shape that is no smaller than the request. A request no shape can meet is refused. |
| `spec.exposed_ports` | `public_ports`. |
| `spec.network_policy` | `network`: allow all or deny all. A policy with an allowlist is refused. |
| `spec.working_dir` | The directory commands start in. The default is `workspace` under the instance's mount path. |
| `spec.env` | Passed to each command. |

The worker refuses privileged access, sandbox users, drives, remote mounts,
workspace sources other than empty, secret bindings, filesystem policy, a disk
size, persistent or prewarmed leases and a platform other than the default.

## Commands and files

Agent37's exec endpoint runs one shell string with no working directory,
environment or timeout of its own. The worker wraps each command in a guest
script that sets those, enforces the deadline and appends a trailer carrying the
exit status and whether the deadline stopped it. Each stream is retained up to
the request's output cap and never beyond Agent37's own per-stream cap, with the
middle dropped.

Agent37 has no general file API for these templates, so files move through the
exec endpoint in base64 chunks. A write lands in a temporary sibling and is
renamed into place. A read is limited to 16 MiB.

## Ports

An exposed port is published at a public Agent37 URL. That URL carries no
authentication, so anyone who learns it can reach the port. The worker returns it
only to the lease's caller and never returns the API key.

## Pause and resume

Pause maps to Agent37 sleep, which saves memory, and resume maps to start. Disk
only suspend is unsupported.

## Limits

- No native snapshots. Agent37 backups restore in place over a single slot and
  cannot be exported or branched.
- No detached, streamed or per-user commands, terminals or file watches.
- Instances run in the default region and type.
- When the Agent37 wallet is empty or past due, the worker fails leases with a message to fund the wallet, reports itself full in its heartbeat, and takes leases again once the billing endpoint shows a positive, current balance.

## Test the worker

```sh
cargo test -p trogon-sandbox-agent37-worker
```

The default suite runs against a local HTTP fake of the Agent37 API, and starts NATS in a container through Docker. The live test needs a real `AGENT37_API_KEY` and runs only
when `TROGON_SANDBOX_AGENT37_LIVE_TEST=1` is set:

```sh
TROGON_SANDBOX_AGENT37_LIVE_TEST=1 TROGON_SANDBOX_AGENT37_TEMPLATE='your-template' cargo test -p trogon-sandbox-agent37-worker --test live -- --ignored
```

Replace `your-template` with the name of an Agent37 template in your workspace.

## Related

- [Sandbox providers](../../reference/sandbox-providers.md)
- [Run the Vercel Sandbox worker](./vercel-worker.md)
