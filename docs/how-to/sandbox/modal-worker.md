# Run the Modal worker

`trogon-sandbox-modal-worker` subscribes to `sandbox.provider.modal.lease` and
the cancel wildcard `sandbox.provider.modal.cancel.>`. It provisions each lease
as a Modal Sandbox.

Broker clients request this provider with `modal` in `provider_pref`.
`modal-com` and `modal-labs` are accepted as aliases.

## Why the worker needs Python

Modal's control plane is gRPC over Protobuf, and Modal ships its Sandbox client
as an official Python SDK. The worker drives that SDK through a one-shot JSON
bridge, `src/modal_bridge.py`, which is compiled into the binary and unpacked
into a private temporary directory at startup. Every control-plane call spawns
the interpreter, writes one JSON request on stdin and reads one JSON response on
stdout.

The provider depends only on the `ModalSandboxApi` trait, so the bridge can be
replaced by another transport without changing the provider.

The host that runs the worker therefore needs a Python interpreter with the
official `modal` package importable.

## Configure the worker

This worker reads its settings from variables with the `TROGON_SANDBOX_`
prefix.

| Variable / flag | Purpose |
|-----------------|---------|
| `TROGON_SANDBOX_NATS_URL` / `--nats-url` | NATS connection URL. Default `nats://127.0.0.1:4222`. |
| `TROGON_SANDBOX_DISPATCH_FENCE_FILE` / `--dispatch-fence-file` | Journal that keeps the lease fence across restarts. Unset keeps it in memory. |
| `TROGON_SANDBOX_MODAL_DISPATCH_LEDGER_FILE` / `--dispatch-ledger-file` | Dispatch ledger. With it and `SANDBOX_DISPATCH_VERIFY=require` the worker takes targeted dispatch. See [Targeted dispatch](#targeted-dispatch). |
| `MODAL_TOKEN_ID`, `MODAL_TOKEN_SECRET` | Modal workspace credentials. The Modal SDK reads them inside the bridge child process. The worker does not log or forward them. |
| `TROGON_SANDBOX_MODAL_APP_NAME` / `--app-name` | Modal App every sandbox is created under. Created on first use. Default `trogon-sandboxes`. |
| `TROGON_SANDBOX_MODAL_ENVIRONMENT` / `--environment` | Modal environment name. Unset uses the workspace default. |
| `TROGON_SANDBOX_MODAL_CPU_CORES` / `--cpu-cores` | Cores a sandbox gets when its lease names none. |
| `TROGON_SANDBOX_MODAL_MAX_VCPUS` / `--max-vcpus` | Most vCPUs a lease may ask for. Default 8. |
| `TROGON_SANDBOX_MODAL_REGIONS` / `--regions` | Regions to advertise, comma separated. |
| `TROGON_SANDBOX_MAX_CONCURRENT_LEASES` / `--max-concurrent-leases` | Capacity announced in the heartbeat. Default 4. |
| `TROGON_SANDBOX_MODAL_PYTHON` / `--python` | Interpreter that runs the bridge. It must have `modal` importable. Default `python3`. |
| `TROGON_SANDBOX_MODAL_VOLUME_CREDENTIAL_ID` / `--volume-credential-id` | Pull-secret id under which the credential broker issues S3 volume credentials. Default `modal-volume`. |
| `TROGON_SANDBOX_MODAL_VOLUME_REGION` / `--volume-region` | Region for the S3 volume backend. Default `us-east-1`. |
| `TROGON_SANDBOX_MODAL_VOLUME_ENDPOINT` / `--volume-endpoint` | Custom S3 endpoint, for example a MinIO server. |

Observability flags are shared by all workers. See
[Observe the sandbox stack](./observability.md).

## How a lease maps to Modal

| Wire field | Modal |
|------------|-------|
| `spec.image` | `Image.from_registry(...)` at create. A registry image or a Modal native snapshot reference is accepted. |
| `ttl_seconds` | `timeout`, Modal's maximum sandbox lifetime. The profile advertises 86400 seconds as the lifetime limit. |
| `spec.memory_mib` | `memory` |
| `spec.vcpu_millis` | CPU request, from 125 millis up to `--max-vcpus` |
| `spec.env` | `env`, plus `TROGON_SANDBOX_MODAL_IMAGE`, `TROGON_SANDBOX_MODAL_IMAGE_TAG` and `TROGON_SANDBOX_MODAL_IMAGE_DIGEST` describing the resolved reference |
| `lease_id`, `tenant`, `name` | Sandbox tags `trogon.lease_id`, `trogon.tenant` and `trogon.name`, set in the create call |
| Targeted attempt | Sandbox tag `trogon.attempt` and sandbox name `ta-<digest>`, both derived from the worker and attempt ids |
| `spec.network_policy` | `block_network` and `outbound_cidr_allowlist` |

The workspace is staged at `/mnt/workspace` inside the sandbox.

## Targeted dispatch

With `TROGON_SANDBOX_MODAL_DISPATCH_LEDGER_FILE` set and `SANDBOX_DISPATCH_VERIFY=require`,
the worker takes its id from the ledger and announces the `TargetedV1` dispatch
protocol. The broker then sends a Modal lease to a worker that announces it when
one has capacity, and to legacy workers otherwise, so a fleet can move over one
worker at a time. A worker with a ledger whose signatures are not required stays
on the legacy protocol and logs a warning, since it could not authorize a single
cleanup.

- Each dispatch attempt is recorded in the ledger. A repeat of an attempt gets
  its first receipt, and an attempt that was cleaned up is refused.
- A cancel becomes a cleanup the worker must confirm. The broker keeps the lease
  as cancelling and retries the cleanup until the worker reports the sandbox
  ended, so a terminate that fails is retried instead of leaking the sandbox.
- A terminate waits until Modal reports the sandbox finished, for at most two
  minutes, before the cleanup counts as done.
- Each sandbox is created tagged `trogon.attempt` and named for its attempt.
  Modal lets only one running sandbox hold a name, so an attempt never gets a
  second one. A cleanup whose attempt has no receipt, because the allocation
  failed or the worker stopped before recording it, lists the attempt's
  unfinished sandboxes by that tag and ends them.
- A cleanup runs only when it is signed for exactly the lease, worker, attempt
  and epoch it names.
- A sandbox the worker still holds is ended as a cancel ends it, read-write
  volume push included. After a restart the sandbox the receipt names is
  terminated without a volume push.
- Until its cleanup arrives, a sandbox the ledger holds a receipt for counts
  toward the capacity in the heartbeat.
- The worker keeps serving the shared lease subject, so legacy dispatches still
  reach it during a rollout, and it heartbeats only once every subject is served.

Keep the ledger file on storage that survives a restart, and give each worker
its own file. Named sandboxes need a deployed Modal App; the App the worker
creates on first use is one.

## Workspace sources

| Workspace source | Behavior |
|------------------|----------|
| Empty | An empty scratch directory is uploaded as is. |
| Clone | `git clone --depth=1` on the worker host, then `git checkout <sha>`, then the tree is uploaded. |
| S3 volume | Pulled to worker-local scratch, uploaded, and changed files pushed back when the lease is cancelled. Read-write only. |
| Host mount | Rejected. The sandbox runs in Modal's cloud and cannot see the worker's filesystem. |

Remote mounts are rejected for the same reason. A mount is materialized on the
worker host and cannot reach a sandbox that runs in Modal's cloud.

## Snapshots

The profile declares native snapshots only. A live checkpoint that accepts
native receipts snapshots the sandbox filesystem into a Modal image and returns
the image id as a native snapshot reference. A lease whose image is that
reference creates a sandbox from the image. The image holds the filesystem only.

OCI snapshot images, snapshot tags and Hyperlight modules are refused with
`SnapshotUnsupported`.

## Limits

- No memory checkpoint. A snapshot captures the filesystem only.
- No pause and resume, no warm pool, and no change of ports after create.
- No file operations, terminals, interactive stdin or named processes.
- The worker advertises user-space kernel isolation and best-effort egress
  enforcement. The cold start latency in the capability profile is a static
  figure, so measure a real deployment before depending on it.

## Test the worker

```sh
cargo test -p trogon-sandbox-modal-worker
```

The tests run against an in-process `ModalSandboxApi` mock and need no Modal
credentials.

The bridge is also checked against the real Modal SDK without reaching Modal:
its calls are bound to the SDK's own signatures and name and tag validators.
Point `TROGON_SANDBOX_MODAL_SDK_PYTHON` at an interpreter with the pinned SDK to
run those checks; without it they return early.

```sh
python3 -m venv /tmp/modal-sdk && /tmp/modal-sdk/bin/pip install modal==1.5.5
TROGON_SANDBOX_MODAL_SDK_PYTHON=/tmp/modal-sdk/bin/python \
  cargo test -p trogon-sandbox-modal-worker --test sdk_contract
```

Two tests create real Modal sandboxes: one leases and cancels a sandbox, and
one checks that an attempt's sandbox is found by its tag until it is
terminated. They are ignored by default:

```sh
cargo test -p trogon-sandbox-modal-worker --test live_modal -- --ignored
```

It needs `MODAL_TOKEN_ID` and `MODAL_TOKEN_SECRET`, plus a Python with the
`modal` package (`TROGON_SANDBOX_MODAL_PYTHON`, default `python3`). It also
honors `TROGON_SANDBOX_MODAL_APP_NAME` and `TROGON_SANDBOX_MODAL_ENVIRONMENT`.
Each sandbox is ended before its test ends and lives at most 300 seconds.

## Related

- [Provider option matrix](../../reference/sandbox/provider-option-matrix.md)
- [Run the Daytona worker](./daytona-worker.md)
