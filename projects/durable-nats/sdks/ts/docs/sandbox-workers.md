# Coordinate workers in isolated sandboxes

A release needs two test reports. One worker loses its container after finding
a rounding failure. Its peer can still report. Run the same failure with a
temporary filesystem and a Docker volume to see what the replacement gets
from each storage layer.

## Run the example

Start in `projects/durable-nats/sdks/ts` with the repository's Node.js and pnpm,
Docker running in Linux container mode, Rust and `protoc`. You can skip the
build if `DURABLE_NATS_E2E_BINARY` points to a matching engine binary.

```sh
pnpm install --frozen-lockfile --ignore-scripts
(cd ../.. && cargo build --locked --bin durable-nats)
pnpm run demo:sandboxes
```

The example starts a local engine and a disposable JetStream broker. Docker
pulls a Debian slim Node.js image matching your local Node.js version if
needed. The workers analyze sample test results. No model account is required.

```text
Release      Assigned unit and integration checks with separate tmpfs workspaces.
Unit         Killed the sandbox after saving its findings.
Integration  Reported all tests passed while unit was down.
Unit         Replacement had no file and recovered the rounding failure from the checkpoint.
Verified     Two reports, one retry, no work left after resubmission.
Release      Assigned unit and integration checks with separate volume workspaces.
Unit         Killed the sandbox after saving its findings.
Integration  Reported all tests passed while unit was down.
Unit         Replacement found the original marker and verified the file against the checkpoint.
Verified     Two reports, one retry, no work left after resubmission.
```

## Follow the work

1. The [release coordinator](samples/sandbox-workers.ts) checkpoints the
   pending checks and outgoing messages together. Each message becomes an
   invocation on a separate key of the `check` actor.
1. Both [containers](samples/sandbox-container.ts) create `/tmp/findings`
   exclusively. Each file holds the suite, its failed tests and a random
   marker unique to that workspace. The host keeps a copy of the marker for
   verification. Only the suite and failures enter the actor checkpoint.
1. Once both checkpoints commit, the demo kills the unit container. The next
   `docker exec` fails and the SDK requeues that invocation. The integration
   worker reads its own file and reports while the unit check is pending.
1. On attempt two the unit worker skips analysis. With `tmpfs`, the demo
   verifies the file is gone and the new container summarizes the checkpoint.
   With a volume, the host mounts the unit key's volume again. The replacement
   reads the file and the host checks its original marker and compares the
   contents with the saved findings.
1. Each worker checkpoints its summary and outgoing report together. The
   demo checks the final reports and verifies that resubmitting the review
   leaves no further work.

## What survives

The [actor checkpoint](../../../docs/durable-actors.md) in JetStream lets
either replacement skip analysis. The volume preserves a file independently
on the same Docker host. A file write and a checkpoint can fail separately.
This example kills the container only after both succeed.

The trusted host supervises the containers through the Docker CLI. Each
container runs fixed programs as an unprivileged user with JSON input,
a read-only root filesystem, a private writable `/tmp`, no network and no
host bind mounts. The host removes the containers and volumes on normal
exit and on thrown errors. If the host process is forcibly terminated,
check for leftover `durable-nats-demo-` containers and volumes from your run.
For a host process crash and lease expiry, see [support recovery](support-recovery.md).
