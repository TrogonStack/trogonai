# Run the Docker Sandboxes worker

Use `trogon-sandbox-docker-sandboxes-worker` to run TrogonAI leases as
microVMs on Docker Cloud. The broker provider kind is `docker_sandboxes`.

## Prepare the worker

1. Activate Docker Cloud Sandboxes on the Docker account the worker will use.
   Create a Docker Hub personal access token with `sandbox:use` and supply
   the Docker ID as `DOCKER_SANDBOXES_USER` and the token as
   `DOCKER_SANDBOXES_PAT` through the worker's secret configuration.
   The worker exchanges the token for a short-lived Docker Hub access token.
   Each sandbox endpoint receives a separate credential scoped to the operation.
   [Docker Sandboxes authentication](https://docs.docker.com/ai/sandboxes-api/authentication/)
1. Set `TROGON_SANDBOX_DOCKER_SANDBOXES_ENDPOINT_DOMAIN` to
   `https://sbx.sandboxes-cloud.docker.com`. Docker gives each Cloud sandbox
   its own HTTPS hostname under this domain. For an environment with a
   single fixed endpoint, set
   `TROGON_SANDBOX_DOCKER_SANDBOXES_ENDPOINT_ORIGIN` to that HTTPS origin
   instead.
1. Set `TROGON_SANDBOX_NATS_URL` to the broker's NATS account. Configure
   `SANDBOX_DISPATCH_VERIFY=require` and the broker's public keys as described
   in [Sign worker dispatches](./sign-worker-dispatches.md).
1. Set `TROGON_SANDBOX_DOCKER_SANDBOXES_STATE_DIR` to a durable writable
   directory owned by this worker. Reuse the directory when restarting the
   same worker and keep it bound to the same Docker ID. Give each worker
   its own directory.
1. Start `trogon-sandbox-docker-sandboxes-worker` in that environment. The
   worker uses the management API at `https://connect.docker.com/sandboxes`.

Set `TROGON_SANDBOX_DOCKER_SANDBOXES_MAX_LEASES` to limit concurrent leases
and `TROGON_SANDBOX_DOCKER_SANDBOXES_BOOT_TIMEOUT_SECONDS` to bound how long
the worker waits for a new microVM to reach the running state. A Docker
account's compute quota and sandbox TTL limits still apply.

By default Docker chooses the CPU architecture of a sandbox, so the worker
does not advertise one, and refuses a lease that names a guest platform
(`spec.platform.guest`). Set
`TROGON_SANDBOX_DOCKER_SANDBOXES_GUEST_ARCHITECTURE` (chart value
`guestArchitecture`) to `arm64` or `amd64` to create every sandbox with that
platform and advertise it. Docker refuses the create if your account or the
image does not support it. To offer both, run one worker per architecture.
[Docker Sandboxes API](https://docs.docker.com/reference/api/sandboxes/legacy/)

## Deploy with Helm

Enable the `trogon-sandbox-docker-sandboxes-worker` subchart and set
`persistence.existingClaim` to a claim dedicated to this worker. Select
`endpointOrigin` or `endpointDomain` and point `credentialsSecret` at an
existing Secret containing the Docker ID and PAT. Use `natsUrlSecret` if
your NATS URL contains credentials. Provide the signed dispatch keys through
the umbrella chart's `global.dispatchAuth` configuration.

When the umbrella chart applies network policies, the default rules allow
DNS, the release's NATS service on TCP 4222, and public HTTPS on port 443.
If you override the NATS URL with `natsUrlSecret` or `global.natsUrl`, set
`natsEgress` on the worker subchart to configure the NATS rule:

- Set `sameRelease: true` if the URL points to the release's NATS service.
- Set `namespace` and `podLabels` for NATS pods in another namespace, or
  list the destination networks in `cidrs` for a NATS endpoint outside the
  cluster.
- Set `port` to the destination TCP port if it differs from 4222.

The chart uses these values to render the allow rule without reading the
Secret. If the NATS destination has an ingress policy, allow the worker
there as well. A sandbox endpoint outside public HTTPS needs its own
egress rule.

## Verify a lease

Use a configured [Sandbox CLI](https://github.com/TrogonStack/trogonai/blob/main/tsworkspace/packages/sandbox-cli/README.md)
profile with access to the gateway.

```sh
lease_id="$(sandbox create --provider docker_sandboxes \
  --image docker.io/library/ubuntu:24.04 --timeout 300000 --json | jq -er '.lease_id')"
sandbox exec "$lease_id" -- /bin/sh -c 'printf hello-docker-sandboxes'
sandbox stop "$lease_id"
```

The command should print `hello-docker-sandboxes`. Confirm the sandbox
disappears from the Docker Cloud account after the lease stops.

For a direct worker acceptance test, supply the Docker ID, PAT, and trusted
endpoint domain described above, then run this from `rsworkspace/`:

```sh
cargo test --locked -p trogon-sandbox-docker-sandboxes-worker --test cloud_live \
  cloud_lease_runs_a_command_round_trips_a_file_and_cleans_up -- --ignored
```

This creates one billable sandbox, runs a command, transfers a binary file,
and confirms Docker deleted the sandbox.

To verify native expiry and recovery, set `DOCKER_SANDBOXES_TEST_UBUNTU_DIGEST`
to a digest for `docker.io/library/ubuntu:24.04`. Run the digest test to boot
that image, wait for Docker to delete its sandbox, and recover the worker's
durable lease record.

```sh
cargo test --locked -p trogon-sandbox-docker-sandboxes-worker --test cloud_live \
  cloud_digest_lease_expires_and_recovers -- --ignored
```

## Choose lease options

Start with a public OCI image and an empty workspace. The example above
requests bare boot, so the worker starts an idle process in place of the
image entrypoint. Options such as `--memory-mib` and `--working-dir` send an
explicit spec that uses the image entrypoint. With bare boot, the worker
passes the lease environment to foreground commands. Requests that use the
image entrypoint must leave the lease environment empty.

Foreground commands accept argv, environment overrides and a working
directory. File transfer uses Docker’s sandbox file endpoints. The worker
accepts leases with a finite TTL within the account's limit. Docker Cloud
deletes an expired sandbox as a backstop for broker cleanup. Choose the full
lifetime when creating a lease. The worker can retire the whole microVM when
it cannot confirm whether a command ended. After startup the worker keeps
retrying pending cleanup from earlier runs. A create that may have reached
Docker can hold a worker slot while its outcome remains unconfirmed.

The worker refuses explicit network policies, host mounts, private registry
pull secrets, privileged mode and requests that depend on persistent
sandboxes. These leases use the Docker account's network policy. Check that
policy before running a workload with outbound access requirements.

This worker uses Docker Cloud. Docker's local `sbx` runs through the
`sandboxd` API and requires a local agent profile and workspace configuration.
