# Run the wasmkernel worker

`trogon-sandbox-wasmkernel-worker` leases Linux sandboxes on a machine without
KVM, root or a container engine. Each lease is one
`trogon-sandbox-wasmkernel-host` process that runs an Alpine Linux guest with
[wasmkernel](https://github.com/Aditya1404Sal/wasmkernel): the Linux kernel is
compiled to WebAssembly, and the guest's arm64 programs run under CPU emulation.

Broker clients must request only `wasmkernel` in `provider_pref`. The broker
never picks this provider for a lease that does not name it.

## Decide whether it fits

- The guest is arm64 Alpine Linux on every worker machine. A lease cannot bring
  an image of its own. The operator adds packages once, for all leases.
- Programs run under CPU emulation. Interpreters and compilers such as Python,
  Node.js and gcc took about 5 to 35 times as long as natively in our
  measurements. A hot loop of compiled C, which wasmkernel translates to
  WebAssembly, came close to native speed.
- A lease has no network at all, and nothing can turn one on: no connection, no
  name lookup and no exposed port. A program that connects to port 80 or 443
  can see the connect succeed before it is refused, because wasmkernel accepts
  there to read the name that is asked for. Nothing is sent on.
- wasmkernel is young and has had no outside security review. Do not make it
  the only wall between hostile tenants. Run the worker as an account of its
  own, in a container or VM that holds nothing else of value.
- Files of a lease live in its memory and are gone with it. The worker takes no
  snapshots.

The worker was tested on macOS and Linux on arm64. On x86_64 it is untested.

## Prepare a worker

1. Get a wasmkernel kernel set: a folder with `smp.wasm`, `alpine.erofs` and
   the `SHA256SUMS` that lists both. The kernel is licensed under GPL-2.0-only.
   You supply the files. Neither the worker nor its container image contains or
   downloads them.
1. Check the files against a source you trust, then compute the digest that pins
   them. Every host checks all three files against it before it starts a guest:

   ```sh
   (cd "$KERNELS" && sha256sum --check SHA256SUMS)
   echo "sha256:$(sha256sum "$KERNELS/SHA256SUMS" | cut -d' ' -f1)"
   ```

1. Choose the cache folder. The hosts share it, and it holds the compiled kernel
   that they load and run. Whoever can write to it can run code in every host,
   so it must belong to the worker's account and be writable by no other. The
   worker refuses to start a sandbox otherwise.
1. Choose a state folder for this worker alone, on storage that survives a
   restart. It holds the worker's identity, the ledger of its leases and one
   folder for each running lease.
1. Set `SANDBOX_DISPATCH_VERIFY=require` and the broker's public keys as
   [Sign worker dispatches](./sign-worker-dispatches.md) describes. The worker
   does not start without them, because it serves signed targeted dispatch only.
1. Run the [doctor](#check-the-setup), then start the worker. It announces no
   capacity before a sandbox has run a command on this machine.

## Configure the worker

Options named after a wasmkernel config key set that key.

| Variable / flag | Purpose |
|-----------------|---------|
| `TROGON_SANDBOX_WASMKERNEL_HOST_BINARY` / `--host-binary` | Path of `trogon-sandbox-wasmkernel-host`. Required. |
| `TROGON_SANDBOX_WASMKERNEL_KERNELS` / `--kernels` | Folder with the kernel set. Required. |
| `TROGON_SANDBOX_WASMKERNEL_KERNELS_SHA256` / `--kernels-sha256` | Digest of the folder's `SHA256SUMS`, as `sha256:<hex>`. Required. |
| `TROGON_SANDBOX_WASMKERNEL_CACHE_DIR` / `--cache-dir` | Folder the hosts share. Default `/var/lib/trogon-sandbox-wasmkernel/cache`. |
| `TROGON_SANDBOX_WASMKERNEL_STATE_DIR` / `--state-dir` | Folder of this worker. Default `/var/lib/trogon-sandbox-wasmkernel/state`. |
| `TROGON_SANDBOX_WASMKERNEL_TEMPLATE` / `--template` | Image name a lease gives to get this worker's guest. Nothing is pulled by it. Default `alpine`. |
| `TROGON_SANDBOX_WASMKERNEL_CPUS` / `--cpus` | Virtual CPUs of each sandbox, 1 to 16. Default 2. |
| `TROGON_SANDBOX_WASMKERNEL_MEMORY_MIB` / `--memory-mib` | Memory of each sandbox, 256 to 4096. Its files live in it too. Default 512. |
| `TROGON_SANDBOX_WASMKERNEL_MAX_LEASES` / `--max-leases` | Leases at once. Default 4. |
| `TROGON_SANDBOX_WASMKERNEL_PREPARE` / `--prepare` | Shell script run once as root in the base every sandbox starts from. Default empty. |
| `TROGON_SANDBOX_WASMKERNEL_PREPARE_ALLOW_HOSTS` / `--prepare-allow-hosts` | Host names the script may reach, separated by commas: exact, or `*.` for subdomains. Default none. |
| `TROGON_SANDBOX_WASMKERNEL_PREPARE_TIME_LIMIT_SECONDS` / `--prepare-time-limit-seconds` | Time limit of the script. Default 600. |
| `TROGON_SANDBOX_WASMKERNEL_MAX_TIME_LIMIT_SECONDS` / `--max-time-limit-seconds` | Longest `timeout_seconds` a command may ask for. Default 86400. |
| `TROGON_SANDBOX_WASMKERNEL_MAX_RUNNING_PER_SANDBOX` / `--max-running-per-sandbox` | Requests one sandbox works on at once, 4 to 256. Three are kept for files and signals, the rest are for commands. Default 16. |
| `TROGON_SANDBOX_WASMKERNEL_MAX_TASKS` / `--max-tasks` | Live tasks of one sandbox. At least 128, and 16 more for each CPU. Default 512. |
| `TROGON_SANDBOX_NATS_URL` / `--nats-url` | NATS connection URL. Default `nats://127.0.0.1:4222`. |
| `TROGON_SANDBOX_NATS_CREDS_FILE` / `--nats-creds-file` | Optional NATS user credentials file. |
| `TROGON_SANDBOX_WORKER_ID` / `--worker-id` | Optional worker id. It must match the identity in the state folder. |
| `SANDBOX_WORKER_AUTHORITY` | Lease authority mode: `off`, `warn` or `enforce`. Default `warn`. See [worker authority](./deploy.md#scope-worker-nats-users-for-the-lease-authority-check). |
| `SANDBOX_METRICS_ADDR` / `--metrics-addr` | Metrics and health listener. Default `127.0.0.1:9119`, derived from service port 8119. |

Plan for `--max-leases` times `--memory-mib` of memory, and some more for the
hosts themselves.

Hosts with the same kernel set, CPUs, memory, `--max-tasks` and `--prepare` share
one base in the cache folder. A change to one of them builds another base at the
next start and leaves the old one. The allowed hosts are not among them: after a
change to `--prepare-allow-hosts` alone, clear the cache folder.

### Add packages

`--prepare` runs once, before any lease, and its result is what every lease
starts from. It has no network unless you name the hosts it may reach:

```sh
trogon-sandbox-wasmkernel-worker \
  --prepare 'apk add --no-cache python3 git' \
  --prepare-allow-hosts dl-cdn.alpinelinux.org
```

The script runs in a machine of its own that is gone before a lease starts, so
a lease has no network and no name lookup either way. Each lease starts about
0.1 s later with this option than without it. Do not put a secret in the
script or its result. Every lease can read what it leaves in the guest, and the
script stands in the process list of the machine.

## Check the setup

`doctor` takes the worker's options and has the host start a sandbox as a lease
would. The first run also builds the base, so give it the options the worker
will run with:

```sh
trogon-sandbox-wasmkernel-worker doctor --json \
  --host-binary /usr/local/bin/trogon-sandbox-wasmkernel-host \
  --kernels "$KERNELS" --kernels-sha256 "$KERNELS_SHA256" \
  --cache-dir "$CACHE"
```

It exits with a nonzero status when the host cannot run a sandbox and prints the
reason on stderr.

## Start the worker

From the repository root:

```sh
cargo build --locked --release --manifest-path rsworkspace/Cargo.toml \
  -p trogon-sandbox-wasmkernel-worker -p trogon-sandbox-wasmkernel-host
rsworkspace/target/release/trogon-sandbox-wasmkernel-worker \
  --host-binary rsworkspace/target/release/trogon-sandbox-wasmkernel-host \
  --kernels "$KERNELS" --kernels-sha256 "$KERNELS_SHA256" \
  --cache-dir "$CACHE" --state-dir "$STATE"
```

Use a release build for anything but a test, because the emulator is part of the
host.

In the [container image](../../reference/container-images.md) the host is in place
and the kernel set is expected at `/kernels`. The image needs no capability and
no device:

```sh
docker run --cap-drop ALL --security-opt no-new-privileges \
  --mount "type=bind,source=$KERNELS,target=/kernels,readonly" \
  --mount type=volume,source=wasmkernel,target=/var/lib/trogon-sandbox-wasmkernel \
  --env TROGON_SANDBOX_WASMKERNEL_KERNELS_SHA256="$KERNELS_SHA256" \
  --env-file worker.env \
  trogon-sandbox-wasmkernel-worker
```

Then create a sandbox and run a command:

```sh
sandbox create --provider wasmkernel --image alpine
sandbox exec "$LEASE_ID" -- uname -a
```

## What a lease may ask for

The worker refuses a lease before it starts anything when it cannot give the
lease what it asks for.

| Field | Handling |
|-------|----------|
| `image` | Must be the worker's template, without a `pull_secret`. |
| `memory_mib`, `vcpu_millis` | Must be the size of the worker's sandboxes. `vcpu_millis` may be left out. |
| `disk_mib` | Refused. Files live in the sandbox's memory. |
| `env` | Set for every command. Names must be shell variable names, and all together at most 32 KiB. |
| `working_dir` | An absolute path, made when it is missing. Without one, commands start in the home of their account. |
| `user` | `user`, the default, or `root`. The guest has no other accounts. |
| `network_policy` | `deny_all`, or none, which means the same here. |
| `boot_mode` | Both values. The guest has no entrypoint to run or to leave out. |
| `platform` | Only `guest`, as `linux`, `arm64` and `emulated`. |
| `isolation_tier` | The broker places no lease on this provider by tier. The worker's profile states `emulated_vm`. |
| `name` | Only with `persistent` set to false. |
| `exposed_ports`, `workspace`, `mounts`, `drives`, `secret_bindings`, `vault_binding`, `fs_policy`, `wasi_capabilities`, `privileged`, `snapshot_out`, `host_imports`, `region`, `prewarm`, `native` options | Refused. |
| `cpu_seconds`, TTL, `idle_timeout_seconds`, `idle_policy`, `retention` | The broker's to enforce, as on other providers. A lease that requires a CPU time limit is refused. |

## Commands

- The command, its variables and its `cwd` may take 64512 bytes together, after
  quoting. A longer one is refused. Put the data in a file instead.
- A command's stdin is closed. Interactive stdin, terminals, process names,
  readiness probes, restarts and commands that last as long as their lease are
  not supported.
- `run_as_user` takes `user` and `root`.
- A run ends with its program. A program it left in the background goes on until
  the lease ends, but a write to the run's output then ends it with `SIGPIPE`, so
  redirect the output of a background program.
- A detached command can be polled, signalled and stopped. A signal goes to its
  process group. The results of the last 32 finished ones are kept.
- Output is kept up to 1 MiB for each stream, without its middle past that.
  Streaming keeps up to 4 MiB waiting and stops for a command that prints much
  faster than the stream takes it. The reply still has both ends.
- A host that does not report the end of a command within 10 seconds of its time
  limit is killed, and its lease ends.

## Files

Reads, writes and the file operations `list`, `stat`, `read`, `write`, `edit`,
`remove`, `mkdir`, `rename` and `checksum` run as commands in the guest, as the
account the request names, so the guest's own permissions decide. Two of them run
at once for each lease. `search`, archives, change tracking and watches are not
supported.

- A read returns at most 32 MiB. Read a larger file in ranges.
- `edit` replaces the file in one step, but a program that writes the file at the
  same time loses what it wrote.
- Writes are not atomic.

## When something ends

- Releasing or purging a lease ends its host and removes its folder before the
  worker confirms, and only then is its place free again.
- When a host ends on its own, for example because the guest was powered off, the
  worker cleans up and reports the lease lost, so the broker ends it.
- A worker that stops ends its leases first. One that is killed takes its hosts
  along, because a host ends when its stdin closes. The next worker on the same
  state folder removes what is left before it announces capacity, and reports
  those leases lost.

## Latency

Measured with the TypeScript client through the ws-gateway and the broker. The
worker and the host were release builds with the default size and an empty
`--prepare`, in an arm64 Linux container with 5 CPUs of an Apple M4 Max.

| Step | Runs | p50 | p95 |
|------|-----:|----:|----:|
| Create a lease | 12 | 116 ms | 789 ms |
| Run `true` | 120 | 8 ms | 22 ms |
| Write 64 KiB | 12 | 39 ms | 44 ms |
| Read 64 KiB | 12 | 43 ms | 51 ms |
| Delete the lease | 12 | 35 ms | 45 ms |

The first start after a change of the kernel set or the size builds the base,
which the worker does before it announces capacity.

## Run the tests

```sh
cd rsworkspace
cargo test -p trogon-sandbox-wasmkernel-worker
cargo build -p trogon-sandbox-wasmkernel-host
WASMKERNEL_TEST_SET="$KERNELS" cargo test -p trogon-sandbox-wasmkernel-worker --test worker -- --ignored
```

The first command needs Docker for its NATS server and runs against a host that
only plays a sandbox. The last one runs the real host and guest, including the
provider conformance suite.
