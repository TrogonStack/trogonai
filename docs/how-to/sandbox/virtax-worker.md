# Run the Virtax worker

Use the `virtax` provider to run foreground commands in an ephemeral VM on
[your Virtax cluster](https://docs.virtax.dev/quickstart). Each lease gets
its own boot disk and a full VM without a network interface. Virtax pulls the
OCI image on the cluster. Include any tools and dependencies in that image.

## Prepare the worker

1. Install the [Virtax CLI](https://docs.virtax.dev/reference/vx) on the
   worker host. The adapter uses the JSON output and command syntax of
   `vx` 0.1.12. Use a compatible cluster release. When running the worker
   container, mount a compatible Linux executable read-only into the container.
1. Set `VIRTAX_API` to the cluster's HTTPS ingress origin, for example
   `https://api.example.com`. Use a DNS name without a port or path. Inject
   `VIRTAX_API_KEY` through the worker's secret configuration. Use a dedicated
   identity allowed to create, inspect and remove disks and machines, stop
   machines and execute commands. Verify access with `vx whoami`.
1. Choose an OCI image whose entrypoint keeps running without network access.
   Use the same reference in the worker configuration and the lease. Pin a digest
   when the image contents must be fixed.
1. Give the worker its own durable, writable state directory. Keep it paired
   with one cluster and one worker identity across restarts.
1. Set `TROGON_SANDBOX_NATS_URL` and, when needed,
   `TROGON_SANDBOX_NATS_CREDS_FILE`. Configure
   [signed dispatch](./sign-worker-dispatches.md) with
   `SANDBOX_DISPATCH_VERIFY=require` and the broker's verification keys.
   The worker requires targeted assignments with a lease epoch.

## Start the worker

From the repository root, with the API and dispatch settings in place, run

```sh
export TROGON_SANDBOX_VIRTAX_VX_PATH="$(command -v vx)"
export TROGON_SANDBOX_VIRTAX_IMAGE=docker.io/library/nginx:alpine
export TROGON_SANDBOX_VIRTAX_STATE_DIR=/var/lib/trogon-sandbox-virtax
cargo run --locked --manifest-path rsworkspace/Cargo.toml -p trogon-sandbox-virtax-worker
```

The worker uses one vCPU, 512 MiB of RAM and up to four simultaneous leases by
default. Set `TROGON_SANDBOX_VIRTAX_CPUS`, `TROGON_SANDBOX_VIRTAX_MEMORY_MIB`
and `TROGON_SANDBOX_VIRTAX_MAX_LEASES` to change these limits. Health and
metrics listen on `127.0.0.1:9118` by default.

## Run a command

Once the broker reports a live Virtax worker, use a sandbox CLI profile
configured for that gateway and tenant.

```sh
sandbox run --provider virtax --image docker.io/library/nginx:alpine -- uname -s
```

Expect `Linux`. Check `vx machine list` and `vx disk list` to verify the
lease left no resources behind. The CLI requests deletion even if the command
fails. For a lease created with `sandbox create`, delete it when finished.

Request `virtax` as the sole provider. Match the worker's memory and, if
specified, CPU count. Use an empty workspace and the default image entrypoint.
The worker accepts buffered commands with a timeout of 1 to 300 seconds.
A timeout or lost command receipt triggers teardown of the lease.

Networking, ports, mounts, environment and user overrides, custom working
directories, file transfers, terminals, snapshots, pause and resume are
unavailable. The worker enforces VM sizing and requires a finite lease TTL.
It cannot enforce a cumulative CPU time limit.

## Recover an interrupted lease

The worker records attempts in `dispatch.sqlite` and keeps allocation receipts
beside it. On restart it cleans up prior allocations before accepting work.
It stops and removes each known machine before removing its disk.

If a create reply was lost, the worker keeps the attempt pending and refuses
to repeat the create. With the worker stopped, inspect the matching
`allocation-*.json` receipt. Use its attempt ID to find candidates.

```sh
vx machine list --label "trogon-attempt=$ATTEMPT_ID"
vx disk list --label "trogon-attempt=$ATTEMPT_ID"
```

Labels are advisory. Confirm ownership against cluster records, the cluster
endpoint and any recorded disk ID before removing anything. Keep the ledger
and receipt intact until the attempt is reconciled. A different cluster or an
unresolved create prevents startup.

After verifying that the create has settled and all resources for this attempt
are gone, run the worker once with the original configuration and the attempt ID.

```sh
trogon-sandbox-virtax-worker --confirm-absent-attempt "$ATTEMPT_ID"
```

This offline command checks both label searches and verifies that any known
disk is absent. It never deletes a resource. It clears only the specified
unconfirmed attempt and exits. Restart the worker normally after it succeeds.
