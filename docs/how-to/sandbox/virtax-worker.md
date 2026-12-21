# Run the Virtax worker

Use the `virtax` provider to run foreground commands in an ephemeral VM on
[your Virtax cluster](https://docs.virtax.dev/quickstart). Each lease gets
its own boot disk and a full VM. Networking defaults to off. Virtax pulls the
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
   machines, execute commands, manage files and change machine power state. Verify access with `vx whoami`.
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

The worker allows up to one vCPU, 512 MiB of RAM and four simultaneous leases by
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

Request only `virtax`. Use an empty workspace, a finite TTL and the configured
image. Choose whole cores with `--vcpus` and MiB with `--memory-mib` within
the worker limits. Omitted CPUs use the worker maximum. The CLI defaults
to 512 MiB. The worker enforces VM sizing and has no cumulative CPU timer.

Set `--env KEY=value`, `--working-dir /absolute/path` and `create --user`
or `run --lease-user` for the guest. Use `exec --env`, `--cwd` and `--user`
for command overrides. Foreground commands buffer output, support redaction
and accept timeouts from 1 to 300 seconds. A timeout or lost command receipt
triggers teardown.

## Customize a lease

[Allow native options for the tenant](./native-passthrough-and-regions.md#allow-a-tenant).
Save the following as `options.json` and pass `--virtax-options options.json`
to `sandbox create` or `sandbox run`. In the SDK or MCP, put the object under
`native.virtax` and set `provider_pref` to `["virtax"]` on the wire.

```json
{
  "command": ["/bin/sleep"],
  "args": ["600"],
  "when_it_ends": "stop",
  "tags": ["build"],
  "disk_labels": {"purpose": "scratch"}
}
```

| Native fields | Meaning |
| --- | --- |
| `command`, `args` | String arrays for the entrypoint and its arguments. Omit them to keep the image defaults. |
| `stop_signal`, `when_it_ends` | Signal name and exit policy. Choose `stop`, `restart` or `restart-on-failure`. |
| `name`, `labels`, `tags` | Machine name, string map and string array. The name is metadata and does not enable lease persistence. |
| `disk_name`, `disk_labels`, `disk_tags` | Equivalent boot disk metadata. Both label maps reserve `trogon-attempt` for recovery. |
| `most_cpus`, `most_memory_mib` | Growth ceilings between boot size and worker limits. Memory growth must be a multiple of 128 MiB. Resizing is an operator action. |
| `profile` | Name of a resource grant configured for this tenant on the worker. |

The broker checks native access before dispatch. An approved tenant can
retrieve its machine ID with the native handle API. This grants no Virtax
credentials. The worker rejects unknown keys before provisioning.

## Grant access to existing resources

Set `VIRTAX_PROFILES` or `--profiles` to JSON keyed by tenant and profile
name. The default is `{}`. Configure the same grants across all eligible
workers. The broker chooses a worker by image, capacity and capability.
Only the selected worker resolves the profile.

```json
{
  "acme": {
    "build": {
      "on": "worker-0",
      "nets": ["eth0=net_2"],
      "known_as": ["eth0=builder"],
      "env_secret": {"BUILD_TOKEN": "sto_1/build"}
    }
  }
}
```

Replace example resource IDs with your own. A tenant selects this grant
with `{"profile":"build"}` and `--network-policy allow-all`. A networked
profile requires explicit `spec.network_policy: "allow_all"`. Without
interfaces use `deny_all`. Treat every grant as access to the data and
services it names. Use dedicated resources and references to Virtax secrets.
Keep secret values out of options, profiles, command arguments and labels.

| Profile fields | Values |
| --- | --- |
| `credentials` | Registry credential ID. Alternatively set both `username` and `password_ref` (a `STORE/NAME` reference). |
| `on` | Worker node name in Virtax. |
| `services`, `config` | Guest service names and a map of service names to JSON configuration. |
| `blocks` | Additional preexisting block devices using native `--block` syntax. The operator retains ownership. |
| `nets`, `known_as`, `egress` | Arrays using native `--net`, `--known-as` and `--egress` syntax. Address names and rules must refer to a granted interface. |
| `env_secret`, `env_from`, `files` | Map of environment names to `STORE/NAME`, array of store IDs and array of `/guest/path=STORE/NAME[:MODE]` entries. |

## Use files and dormancy

Create a lease with `--allow-suspend` to permit memory capture. The captured
state can contain secrets. Pause and resume work without this option. Set
`LEASE_ID` to the returned lease ID and run

```sh
printf '%s\n' '{"op":"list","path":"."}' | sandbox fs workspace-op "$LEASE_ID"
sandbox pause "$LEASE_ID"
sandbox resume "$LEASE_ID"
sandbox suspend "$LEASE_ID" --level memory
sandbox wake "$LEASE_ID"
sandbox remove "$LEASE_ID"
```

Use `sandbox copy` for whole files. Structured operations cover stat, list,
read, checksum, write, mkdir, remove and rename. Reads, checksums and writes
are bounded to 16 MiB per request. Writes require offset zero, truncation and
parent creation. Directory creation requires `parents: true`. File operations
use the machine user. Per-operation user overrides are refused.

Use the [operator client](./virtax-control.md) for the full cluster API,
including ports, points, migration, terminal streams, device changes and
cluster configuration. The sandbox contract does not offer Virtax snapshot
export, restore, detached commands, interactive input, port publication,
arbitrary mounts or direct control-plane access.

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
