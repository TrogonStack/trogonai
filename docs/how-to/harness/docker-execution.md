# Run headless commands in Docker

Docker execution is an explicit option for `trogonai-agent ask`. Direct execution remains
the default. The isolated tool registry exposes the captured `shell` tool;
interactive terminals, background commands, MCP, subagents, and native file or
web tools are unavailable on this surface.

Prepare a trusted image containing `/bin/bash`, then select its immutable local
image ID or registry digest:

```sh
export TROGONAI_AGENT_DOCKER_IMAGE="$(docker image inspect --format '{{.Id}}' your-image)"
TROGONAI_AGENT_EXECUTION_BACKEND=docker mise exec -- cargo run -p trogonai-harness-cli -- ask 'Inspect the workspace'
```

The image must already exist locally; execution never pulls it implicitly.
The host Docker executable is resolved once and must be outside the mounted
workspace, so workspace edits cannot replace the host adapter through `PATH`.
The current project workspace is the only host bind mount. Commands can modify
that workspace. Host environment variables are not forwarded into the
container; the only variable trogonai sets there is `AI_AGENT=trogonai-agent`. A host-home
directory, filesystem root, or workspace containing a socket is refused.

Each command gets a disposable container with a read-only root, bounded tmpfs,
no external network interface, dropped Linux capabilities, no privilege escalation, and
resource limits. Containers share the Docker host kernel. They do not provide
a separate-kernel VM boundary. Use a trusted local Docker daemon and images
appropriate for the workspace's threat model.

## Enable policy-controlled HTTPS

Build the supplied image with its container-local relay. The image sources ship
with the pinned `trogonai-harness-exec-docker` crate, so the build context is
its directory in the Cargo checkout:

```sh
relay_dir="$(dirname "$(cargo metadata --locked --format-version 1 \
  | jq -r '.packages[] | select(.name == "trogonai-harness-exec-docker") | .manifest_path')")"
docker build -f "$relay_dir/image/Dockerfile" -t trogonai-execution-local "$relay_dir"
export TROGONAI_AGENT_DOCKER_IMAGE="$(docker image inspect --format '{{.Id}}' trogonai-execution-local)"
```

Create a host policy file following the [egress policy reference](/reference/harness/egress).
Set `TROGONAI_AGENT_EGRESS_POLICY` to its path together with `TROGONAI_AGENT_EXECUTION_BACKEND=docker`.
The proxy resolves secret environment references in the host, installs only
its public CA certificate in the guest, and routes guest proxy connections over
a bounded Docker exec relay. The container still has `--network=none`.

The image must include `/usr/local/bin/trogonai-egress-relay`. A failed relay handshake
prevents command execution. Clients must honor the configured HTTP proxy and
CA environment variables; clients that ignore them cannot reach the network.
Direct execution rejects `TROGONAI_AGENT_EGRESS_POLICY` so the setting cannot imply an
enforcement boundary that is absent.

## Recover abandoned containers

Normal completion, timeout, cancellation, and dropped output receivers remove
the command container. After an abrupt host exit, recover by its exact owner
label. Set `TROGONAI_AGENT_DOCKER_OWNER` to a fresh random 32-character lowercase hex value
before a run if you need to retain that recovery identity. Do not reuse an
owner across simultaneously active runs.

Once that owner has stopped, inspect only its containers:

```sh
docker ps --all --filter "label=org.trogonstack.trogonai.execution-owner=$TROGONAI_AGENT_DOCKER_OWNER"
```

Remove those confirmed container IDs with `docker rm --force`. Rust hosts can
call `DockerBackend::cleanup_orphans` with the same owner. No cleanup operation
selects unrelated containers or kills host processes by port.

The existing macOS profile remains opt-in for its background command path.
This feature does not introduce a default interactive sandbox profile. Docker
is the explicit supported isolation boundary for the headless surface.
