# trogon-sandbox-docker-worker

A sandbox provider worker that runs each lease in a container on a local Docker daemon.

## Fit

The worker implements the provider side of `trogon-sandbox-protocol` for the `local_docker` provider kind. It drives
the daemon through `trogon-sandbox-providers`, reads leases and writes lifecycle events in the types of
`trogon-sandbox-contract`, and pushes and pulls snapshots as OCI artifacts.

## Agent Vault runtime binding

With `--vault-binding-nats-url` (`SANDBOX_VAULT_BINDING_NATS_URL`), `--vault-binding-openbao-addr` and
`--vault-binding-openbao-token-env`, which names the worker variable holding the OpenBao token, every egress sidecar
the worker starts answers the Agent Vault's runtime bind requests. `--vault-binding-nats-creds-file` and
`--vault-binding-openbao-allow-plaintext` are optional. The worker refuses to start when the token variable is unset.

A lease opts in with `TROGON_VAULT_SESSION_ID` and `TROGON_VAULT_INJECT_HOSTS` in its spec environment. The sidecar then
gets the `EGRESS_PROXY_VAULT_BINDING_*` variables for that lease. The token reaches it through the container
environment only, never a label or an argument. The NATS credentials file is mounted read-only, and the sidecar runs as
uid 65531, so the file must be readable by that user. Loopback hosts in either URL are rewritten to
`host.docker.internal`. The sidecar image must be built with the `vault-binding` feature, as the stock image is.

Only a lease with a `UserDefined` network policy has a sidecar. A lease that names a vault session on a worker without
this configuration, or without a sidecar, is refused before any container starts.

## CPU limits

A lease's CPU size rides on the container's CPU limit (`NanoCPUs`). A daemon without the CPU CFS scheduler or the
cgroup `cpu` controller cannot set one; that is common on rootless Docker, where systemd does not delegate the `cpu`
controller by default. The worker probes the daemon once at startup. When the daemon cannot set a limit, the worker
logs a warning, creates its containers without one, leaves `vcpu_millis` out of the profile it advertises, and refuses
any lease that asks for `vcpu_millis` instead of running it unlimited.

## Managed clone workspaces

On Unix, initialize a dedicated workspace slot pool with the `trogon-sandbox-workspace-slots` tool.
Set `--workspace-slots-config` and `--workspace-slots-tenant` on the worker to authorize that tenant
to use the pool's configured repositories. The pool must be on a path the local Docker daemon can
bind, with the workspace readable by the configured container user. Use the worker's locked
`--state-dir` owner and enable strict targeted dispatch.

For a targeted clone with no request credentials, the worker uses the slot only when the tenant
and remote match and the request names a full commit ID. The checkout is detached with the
configured origin, and Docker mounts it read-only at `/workspace`, as with an ordinary clone.
Other clone requests use the existing materialization path.

For a pool on a filesystem without copy-on-write, set `--workspace-slots-shared-objects`.
Each repository has a host-owned bare mirror that retains the pinned commits. The worker
binds only its object directory at `/run/trogon-workspace-objects` in read-only mode.
Each checkout has its own Git metadata, which refers to that directory. The mirror remains
in the pool after the slot is released.

Keep the same state directory, pool, and Docker daemon across worker restarts. The worker
remembers the exact attempt and reservation before launch. It returns a retired workspace to the
pool after Docker confirms removal of the workload, sidecar, and any earlier containers from the
attempt. A stopped container that is still being removed keeps the slot reserved. Use a pool
dedicated to this worker so it can own the entire reservation lifecycle.

## Live checkpoint

At startup, the worker advertises `snapshot.can_checkpoint_running` only after Docker leaves a source container
running and resumes its PID 1 in a second offline container. The probe uses the configured sandbox image and worker
hardening. Ordinary root filesystem snapshots and restores are available independently.

### Host requirements

- The Docker daemon runs with experimental features enabled, so `docker info` shows `Experimental: true`. On Linux that
  means starting `dockerd` with `--experimental` or setting `"experimental": true` in `/etc/docker/daemon.json`.
- CRIU is installed on the host and `criu check` succeeds.
- The daemon is Docker. Podman's Docker-compatible API has no checkpoint endpoint (404), so the worker leaves live
  checkpoint unsupported there, and the `live_checkpoint` and `calc_fork` tests print `skipped:` and pass without
  checking anything.
- The worker uses the daemon's Unix socket and can read and write checkpoint files in the same filesystem as the
  daemon, including the target container's checkpoint directory under the Docker data root.
- The Linux worker can see the daemon’s task PIDs and cgroups and has `nsenter` and `ip` to enable private loopback.
- The configured sandbox image provides `sleep inf`, `sh`, `cat`, `ls`, and `readlink` for the probe.
- Some kernels and cgroup v2 setups still make CRIU fail on interactive workloads unless the container runs with a
  relaxed seccomp profile.

### Export

1. The worker pauses the source container, captures its processes with CRIU, and commits the filesystem while
   the source is still frozen. It resumes the source before exporting or uploading the immutable commit. If the
   source cannot be resumed after a few attempts, the worker retires the lease rather than leave it paused. A
   source that an authority freeze already paused is captured as it is and stays paused for that freeze to thaw.
2. The worker stores the layers the source added to its original Docker image, that image's ID and the CRIU files
   in a compressed `SandboxRootfsV1` artifact. External volumes require their own storage lifecycle. The checkpoint
   layer carries `trogon.docker.checkpoint.v1=true`, its checkpoint name and
   `trogon.docker.checkpoint.format=writable-layer-v2`.

### Restore

The worker verifies that the requested parent resolves to the captured image ID and combines its local layers and
image configuration with the checkpoint layers. Concurrent restores share the temporary image, which Docker deletes
once every container restored from it is torn down. Temporary tags carry the worker's owner digest, so after a
crash the next run with that owner removes its leftover tags once its old containers are gone. Tags from other
workers on the same daemon are left alone. A restored child records the original image as its parent, so
a checkpoint of that child restores from the same image as the first checkpoint. Older, process-only checkpoints
continue to restore from their specified parent image.

Each restore stages the CRIU files in its own container's Docker-managed checkpoint directory. The workers sharing
a daemon serialize checkpoint starts because Docker can race when uploading identical checkpoint content to
containerd. Each offline child gets independent network files and a private network namespace. The worker verifies the
task's cgroup and enables loopback inside that namespace before returning the lease. Staging is removed on success
or failure, and the worker removes a target whose restore fails. The parent image reference is required for both
checkpoint formats. Building a child image uses temporary disk space for Docker's export of the local base image.

### Encryption

A checkpoint holds the sandbox's memory, so anything the workload held, such as tokens or an unsaved document,
travels with it. Give the worker `--checkpoint-key-file` (`SANDBOX_CHECKPOINT_KEY_FILE`), a file with 32 random bytes
as hex, to encrypt every checkpoint before it is pushed:

```sh
umask 077 && openssl rand -hex 32 > checkpoint.key
```

Each archive gets its own AES-256-GCM key, derived from the configured key with HKDF-SHA256 and a random salt. The
checkpoint name, format, key id and algorithm are authenticated with the ciphertext, so changing any of them makes
decryption fail. The registry, repository and artifact reference are not authenticated. These checks cover only an
archive that is stored encrypted. While unencrypted checkpoints are allowed, someone who can write to the registry
can replace an archive with an unencrypted one that restores without any check, and the worker logs a warning when
it restores one. Set `--require-encrypted-checkpoints` or verify cosign signatures to rule that out. The layer records the algorithm in `trogon.docker.checkpoint.encryption` and the
key's fingerprint in `trogon.docker.checkpoint.key-id`. The key itself never leaves the worker.

Workers that restore each other's checkpoints need the same key. To rotate, give workers the new key as
`--checkpoint-key-file` and the old one as `--checkpoint-decrypt-key-file`, which only opens checkpoints. Retire the
old key once no checkpoint sealed with it is still needed. To see which checkpoints each key sealed, run
`trogon-sandbox-admin snapshot checkpoint-keys` with the workers' registry and key files and the tenants to read:

```sh
trogon-sandbox-admin snapshot checkpoint-keys acme --registry registry.example:5000 \
  --checkpoint-key-file new.key --checkpoint-decrypt-key-file old.key
```

It reads manifests only, groups the checkpoints by key id, and marks which id is the sealing key, which are
decrypt-only keys and which no configured key opens. It lists every checkpoint still in the registry, including
ones the broker no longer needs, so a key it lists may still be retirable once the broker's snapshot sweep, or
`snapshot delete`, has removed those checkpoints.

Checkpoints are not re-sealed under a new key. A checkpoint is addressed by its digest, which the broker's
snapshot records and any cosign signature name, so sealing it again would give it a new digest, and the old one,
still sealed under the old key, would stay in use.

Without a key the worker pushes checkpoints unencrypted and logs a warning. Unencrypted checkpoints still restore
unless `--require-encrypted-checkpoints` is set; turn it on once none remain in use. That flag also needs
`--checkpoint-key-file`, and the worker refuses to start without one. Rootfs snapshots are not
encrypted.

### Moving checkpoints between hosts

CRIU state is not portable. A restore on another machine needs a matching kernel version and configuration, cgroup
hierarchy, CPU features, seccomp and AppArmor profiles, and Docker storage driver. Treat a checkpoint like a VM
migration image: restore it on the same host or a closely matched peer, and schedule checkpoint restores for locality.

## Testing

`cargo test -p trogon-sandbox-docker-worker` runs the unit tests and the lanes that need only a container runtime for the test NATS server (see ADR 0010).
Lanes that need a Docker daemon or prepared images are ignored by default. Prepare what the ignore reason names, then
run one with `--ignored`:

```sh
cargo test -p trogon-sandbox-docker-worker --test live_checkpoint -- --ignored --nocapture
```

In GitHub Actions, select **Docker live checkpoint restore** using the `docker_checkpoint` input of the
**Sandbox Live Verification** workflow. Set the repository variable `SANDBOX_LIVE_DOCKER_CHECKPOINT` to
`true` to include the same test in its nightly run.

The tests whose leases ask for a CPU size (`vcpu_millis`) need a daemon that can set a CPU limit; see
[CPU limits](#cpu-limits). On a daemon that cannot, they print `skipped:` and pass without checking anything. Make the
controller available (for example, delegate `cpu` to the user's systemd slice) to run them.

| Test target | Needs |
| --- | --- |
| `live_checkpoint` | Docker in experimental mode, CRIU, and a local zot registry. |
| `calc_fork` | The live checkpoint host requirements and the Calc fixture built below. |
| `egress_sidecar` | Docker, the `trogon-sandbox-egress-proxy:dev` image (the tag its Dockerfile builds; override with `SANDBOX_EGRESS_PROXY_IMAGE`), and a cached `busybox:1.36.1`. `only_proxied_tcp_leaves_the_sandbox` also needs internet access: it checks that DNS to `1.1.1.1` is refused and that `example.com` is reached through the proxy. |
| `conformance_egress_probe` | `SANDBOX_DOCKER_EGRESS_PROBE_TEST=1`, a cached Python 3 image without `nc` named in `SANDBOX_DOCKER_PYTHON_NO_NC_IMAGE`, the cached egress image and Docker. Its invalid endpoint lane runs by default. |
| `command_readiness_process`, `custodian_signal_process`, `targeted_command_fence` | Docker, a cached `node:22`, and a static command supervisor named in `SANDBOX_DOCKER_COMMAND_SUPERVISOR`. |
| `trusted_native_observer` | `SANDBOX_DOCKER_TRUSTED_OBSERVER=1`, Docker on Unix, and cached `python:3.12-slim` and `node:22` images. |
| `composed_named_cancellation` | `SANDBOX_DOCKER_COMPOSED_NAMED=1`, the command supervisor, Docker, cached `node:22`, SpiceDB and egress proxy images, `grpcurl` and a built `trogon-sandbox-broker`. Its diagnostic tail lanes run by default. |

### Runtime floors of the targeted process tests

Measured per step on a shared Linux bench box in a quiet window (rootless Podman; engine contention from other runs
swings totals 2–3x, so compare steps, not totals). What is left after the fixtures stopped paying for avoidable work:

| Step | Time | Why it stays |
| --- | --- | --- |
| NATS testcontainer start | 1.0–1.7 s (up to 4.4 s under load) | The container is the price of [ADR 0010](../../../../docs/adr/0010-testcontainers-for-infrastructure-tests.md); each test is its own process, so nothing shares it. |
| First worker heartbeat | 0.2–1.0 s | The live checkpoint probe runs after the worker starts serving, so the heartbeat no longer waits for it (it was 1.7 s, up to 4.3 s under load, [#3151](https://github.com/TrogonStack/trogonai/issues/3151)). The heartbeat reports no live checkpoint support until the probe passes. |
| Snapshot fixture prepare | 4.2–4.3 s | Export of the ~200 MB Node rootfs plus fast gzip (1.7 s). The fixture drops the package managers, headers and docs from the rootfs; the `node` binary is half of what remains. |
| First snapshot dispatch | 7.2 s | Pull 1.0 s, gunzip 0.8 s, Podman import 3.3 s; the layer is pulled twice per lease ([#3152](https://github.com/TrogonStack/trogonai/issues/3152)). |
| `zot_support` / `snapshot_roundtrip` gzip | 0.45 s | Their rootfs is Alpine (8 MB), not the Node rootfs, so default-level gzip is under 5% of a test. `snapshot_roundtrip` keeps the product's `gzip_tar` on purpose. |

### Fork an unsaved Calc workbook

This opt-in test checks a desktop workload beyond the worker's PID 1 startup probe. It opens a new
Calc workbook, writes a marker in A1, selects B3 and requests a live checkpoint through the worker.
Four or eight concurrent leases restore that checkpoint. Each child must retain its own B3 edit after
all its siblings and the source have written to the same cell. A single-child case continuously edits A2 while
tracking the same sequence in writer memory and an append-only file. Both copies must continue advancing after restore.

Run from `rsworkspace` on the Linux Docker host. The test executable needs access to the Docker data root.

```sh
docker build -t localhost/trogon-calc:test crates/sandbox/trogon-sandbox-docker-worker/tests/fixtures/calc
binary=$(cargo test --locked -p trogon-sandbox-docker-worker --test calc_fork --no-run \
    --message-format=json-render-diagnostics | jq -ers 'map(select(.target.name == "calc_fork" and .executable != null) | .executable) | unique | select(length == 1) | first')
sudo env DOCKER_HOST=unix:///var/run/docker.sock TESTCONTAINERS_RYUK_DISABLED=true \
    "$binary" --ignored --test-threads=1 --nocapture
```
