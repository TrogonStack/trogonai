# Coordinate workers in isolated sandboxes

A release needs two test reports. One worker loses its container after finding
a rounding failure. The other can still send its report. Start a fresh worker
and see how it recovers the first result with an empty filesystem.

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
Release      Assigned unit and integration checks in one checkpoint.
Unit         Killed the sandbox after saving its findings.
Integration  Reported all tests passed while unit was down.
Unit         Fresh sandbox recovered the rounding failure from the checkpoint.
Verified     Two reports, one retry, no work left after resubmission.
```

## Follow the work

1. The [release coordinator](samples/sandbox-workers.ts) checkpoints the
   pending checks and two outgoing messages together. Each message becomes
   an invocation on a separate key of the `check` actor.
2. Both [containers](samples/sandbox-container.ts) create `/work/findings`
   exclusively. Each worker checkpoints its findings. The demo waits for
   both checkpoints before killing the unit container.
3. The next `docker exec` fails on the dead container. The SDK requeues the
   unit invocation while the integration container reads its own file. A view
   of the release shows one report and one pending check.
4. On attempt two, the unit worker skips analysis and passes the checkpoint
   to a new container. The demo checks that the file is missing there. Each
   worker checkpoints its summary and outgoing report together.
5. Submitting the same review again returns the recorded outcome. The example
   checks the final reports and verifies that no further work is ready.

The trusted host runs the SDK workers and supervises the containers through
the Docker CLI. Containers run fixed analysis and reporting programs with
JSON input, a private temporary workspace, a read-only root filesystem, an
unprivileged user and no network or host mounts.
Only the container dies in this example. For a host process crash and lease
expiry, see [support recovery](support-recovery.md).

Use a separate artifact store for files that must survive a crash. Keep their
references in the [actor checkpoint](../../../docs/durable-actors.md).
