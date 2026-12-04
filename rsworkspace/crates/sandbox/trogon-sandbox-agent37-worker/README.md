# Sandbox Agent37 worker

`trogon-sandbox-agent37-worker` is a sandbox worker for the Agent37 hosted instance
platform. It leases one Agent37 instance per sandbox, answers lease operations over
NATS, and keeps what it created recoverable across restarts. The
`trogon-sandbox-agent37-worker` binary runs it.

## Types

- `Agent37Config` holds the worker's settings, built from `Agent37ConfigParts` and
  checked for consistency. `Agent37Template`, `Agent37ApiKey` and `Agent37Endpoint`
  are the parsed pieces. An endpoint must use HTTPS unless its host is loopback.
- `Agent37Api` is the instances REST client. It never follows redirects, so the
  bearer key cannot leave the configured endpoint. `Instance`, `InstanceId`,
  `InstanceStatus`, `PublicPort` and `ExecOutput` are the shapes it returns, and
  `ApiErrorCode` is the only part of an error body the worker keeps.
- `InstanceShape` rounds a requested size up to a shape Agent37 offers and refuses
  a request no shape can meet.
- `GuestCommand` builds the single quoted shell string the exec endpoint takes, and
  `CaptureTrailer` reads the exit status and deadline flag a captured command ends
  its stderr with.
- `Agent37Provider` implements `trogon_sandbox_protocol::Provider`. It validates
  each lease, creates and deletes instances, runs commands, writes and reads files,
  reports public port URLs, and sleeps and wakes instances. Instances carry an owner
  marker in their metadata, so the worker only ever deletes what it created.
- `Agent37Worker` serves a provider on NATS: targeted lease dispatch through the
  durable attempt ledger, cleanup requests, lease operations, heartbeats and the
  authority check. It announces targeted dispatch only with `SANDBOX_DISPATCH_VERIFY=require`
  and the broker's public keys, because it runs a cleanup only when the broker signed it
  for that assignment.

## Behavior

- A lease must be ephemeral, not prewarmed, unprivileged, and name the worker's
  template as its image. Workspace sources, remote mounts, drives, allowlist network
  policies, filesystem policies, secret bindings, platform options, users and disk
  sizes are refused.
- Exposed ports are published at public URLs that carry no authentication. The URL
  is the capability, and the API key is never returned.
- Commands run through a guest wrapper that supplies the working directory,
  environment and deadline the exec endpoint lacks.
- Files move through the exec endpoint in base64 chunks because the instances have
  no file API.
- Memory suspend is offered as instance sleep. Snapshots are unavailable because
  Agent37 backups restore in place over a single slot.
- On start and on shutdown the worker deletes every instance it owns.
- When Agent37 refuses a call for an empty or past-due wallet, the worker reports itself full in its heartbeat and refuses new leases without calling the API until the billing endpoint shows a positive, current balance.
- A lease that is refused for that reason, or whose create call Agent37 refuses, is answered with a launch failure that says to fund the wallet. A refused exec call on a held lease does not produce one.

## Fit

The wire types come from `trogon-sandbox-contract`. Dispatch verification, the
attempt ledger, the authority guard, heartbeats and large-payload transfer come from
`trogon-sandbox-protocol`.

## Running

The binary reads its settings from flags or `TROGON_SANDBOX_*` environment
variables, and the API key from `AGENT37_API_KEY`. It stops on interrupt after
in-flight requests finish.
