# Trogon host budget

One daemon per host admits every build and test an agent runs, as
[ADR#0102](../../../../docs/adr/0102-one-host-budget-admits-builds-and-agent-commands.md)
describes. The daemon decides when a command starts and owns its processes until
they are gone. The client keeps the caller's working directory, environment, file
creation mask, stdin, stdout and stderr, and exits with the command's status.

From `rsworkspace/`:

```sh
mise exec -- cargo build -p trogon-host-budget --release
hb=target/release/trogon-host-budget
$hb serve --reserve-mb 2048 &                           # big work on slots, small work on a 4-token pool
$hb serve --cpu 16 --lane all=slots &                    # or: reserved slots for everything
$hb serve --lane big=slots,min-cpu=4,max=2 --lane small=pool:4 &   # or: your own lanes
$hb run --cpu 8 --mem-mb 3000 --key pr-2049 -- cargo nextest run
$hb run -- cargo clippy -p trogon-host-budget             # sizes from the command's kind
$hb status
$hb release --force 7                                   # a lease kept after uncertain cleanup
$hb gc --root ~/work --max-total-gb 200
```

## Lanes

CPU is split into lanes, each `--lane NAME=KIND[:SIZE]` with optional `,min-cpu=N`
(default 1) and `,max=N`. A lane with no size gets `--cpu` (all cores by default).
A request goes to the lane with the highest `min-cpu` at or below the CPUs it asks
for, and each lane keeps its own first-in, first-out queue, so a full lane never
holds up another.

- **`slots`** lanes reserve the CPUs a lease asks for. The command gets
  `CARGO_BUILD_JOBS`, `NEXTEST_TEST_THREADS` and `MAKEFLAGS=-jN`.
- **`pool`** lanes run one GNU make 4.4 `fifo:` jobserver of `SIZE` tokens. The
  command gets `CARGO_MAKEFLAGS`; Cargo, rustc and build scripts take a token per
  extra job. Each lease costs one token (its implicit job, held out of the pool by
  the daemon), so leases never outnumber tokens. When the lane is idle the pool is
  refilled to exactly `SIZE`, restoring tokens a killed build took with it.
  `NEXTEST_TEST_THREADS` stays per lease: nextest does not use the jobserver.
- **`max=N`** caps how many leases run in a lane at once, even with slots free.

The default is the ADR's split, `--lane big=slots,min-cpu=4 --lane small=pool:4`:
leases asking for 4 or more CPUs reserve `--cpu` slots, and smaller leases share a
4-token pool on top. Small work can run up to the pool size beyond the host's CPU
count.

## Sizes by command kind

`run` with neither `--cpu` nor `--mem-mb` sizes the lease from the command, using the
numbers the benchmark declared (given one of them, the other is 1 CPU or 0 MB):

| Kind | Commands | CPU | Memory |
| --- | --- | --- | --- |
| cold | a build or test (`cargo build/check/clippy/test/nextest/…`, `bazel build/test/run/coverage`, `make`, `ninja`, except their `--version`/`-n`-style info runs) with no Cargo target dir yet | 8 | 3000 MB |
| rebuild | a Cargo build or test over an existing target dir, found as Cargo finds it: `--target-dir`, `CARGO_TARGET_DIR`, `build.target-dir` in `.cargo/config.toml`, else the nearest `target/` up to the checkout root (from `-C` or `--manifest-path` when given) | 2 | 1000 MB |
| light | anything else | 1 | 500 MB |

An explicit `-j N` or `--jobs N` sets the CPU; arguments after `--` belong to the
program and are not read. The daemon cuts a default CPU to the size of the lane that
takes it and default memory to the host budget, where an explicit `--cpu` or
`--mem-mb` too big is refused. With the default lanes a rebuild shares the small
pool, so an edit-and-check loop does not wait behind cold builds. The kind starts the
lease's label, so the lease log shows how each was sized.

## Running it as a service

On Linux, [`systemd/trogon-host-budget.service`](systemd/trogon-host-budget.service)
runs the daemon as a systemd user unit with the default lanes and a lease log in
`~/.local/state/trogon-host-budget/leases.jsonl`; its header has the install steps.
Clients find it on the default socket,
`/tmp/host-budget-$UID.sock`, whatever their `TMPDIR`; `--socket` or
`HOSTBUDGET_SOCKET` overrides it. A lock on `<socket>.lock` keeps a second daemon
from starting on the same socket. With `cgroup` isolation each command runs in its own
scope outside the unit's cgroup, named after the socket, so a restart (an upgrade, a
crash) does not stop the builds in flight. Each `run` client waits up to 30 s for the
next daemon and reclaims its command's scope; the command's launcher writes its exit
code to `<socket>.exits/`, so the client still gets it. The new daemon starts no other
work until every leftover scope is reclaimed or `--reclaim-grace-ms` (5 s) passes,
then stops the commands nobody reclaimed; daemons on other sockets keep theirs. A
process holding a lease for itself sends `hold` again to the new daemon. Under the
`supervisor` backend a command ends with its daemon, so its client fails.

## Agent sessions: the shim

Linked under a build tool's name, the binary stands in for it:

```sh
mkdir -p ~/.local/host-budget/bin
for tool in cargo bazel bazelisk make gmake ninja; do
  ln -sf "$(command -v trogon-host-budget)" ~/.local/host-budget/bin/$tool
done
export PATH=~/.local/host-budget/bin:$PATH   # first on the agent session's PATH
```

A build or test waits for a lease sized by its kind and runs the next program of
that name on `PATH`. Everything else runs that program at once. A command inside a
lease (`HOSTBUDGET_LEASE` set, such as a build script calling `cargo`) runs
directly, so it never waits on budget its own lease holds. With no daemon it can reach on the
socket (`HOSTBUDGET_SOCKET`, else the default), or one owned by another user, the shim prints one line and runs
the command unmanaged. Tools that put their own directories ahead of the shims on
`PATH` (`mise exec`, for one) bypass it; call `trogon-host-budget run` there
instead.

## Work that runs inside a process

The harness runs wasm inside its own process, where no build lease sees it. At start a
`trogonai-agent` or `trogonai-tui` process sends `hold` on the socket (`HOSTBUDGET_SOCKET`,
else the default) and gets a memory-only lease at once: it never waits in a queue,
takes no CPU slot or token, and declares `HOSTBUDGET_HOLD_MB` (1024 by default). The
daemon measures that one process like any lease and gives the memory back when the
connection closes, which the kernel does when the process exits. A harness started
inside a lease, or with no daemon to reach, takes none.

## Memory

A request must fit the declared budget and the free memory the OS reports, less
`--reserve-mb`. Each running lease holds `declared − measured use`, so a build that has
not ramped up keeps its claim. Use is the memory the lease has taken from what the OS
reports free: a cgroup's anonymous and shared memory (`memory.stat`), else its process
group's memory: each process's anonymous memory (`RssAnon`) on Linux, its physical
footprint (what Activity Monitor shows) on macOS. File cache and mapped files, such as
the rlibs rustc maps, are left out, because the OS already reports them as free; RSS
counts them, and shared library pages once in every process. Free memory is read
first, and a lease counts the lower of its use before and after that reading, so
memory it takes or frees in between is never counted as both used and free. On Linux
the queues also hold while PSI memory `some avg10` exceeds `--max-memory-pressure`
(10%). An idle host always admits the head of each queue.

Lanes queue CPU independently, but memory is shared in arrival order: once a lane's
head has its CPU and waits only on memory, later requests in any lane that declare
memory wait behind it, so a stream of small leases cannot keep a big build waiting
forever. Requests that declare no memory still start.

Work keys are unique across queued and running leases; a duplicate exits 75.

## Process ownership

- **Linux, `cgroup` (default when `systemd-run --user` works).** The command runs
  in its own systemd user scope. `cgroup.kill` stops every descendant, including
  ones that `setsid`, and the budget returns once `cgroup.events` reports
  `populated 0`. `--memory-high` sets each scope's `memory.high` to its declared
  memory (off by default). Peak memory comes from `memory.peak`.
- **Linux, `supervisor`.** The repository's
  [command supervisor](../sandbox-command-supervisor/README.md) holds the root
  before it executes and reports `family_absent`. It verifies the child through
  `/proc`, so under `hidepid` it needs a private procfs.
- **macOS, `process-group`.** The daemon owns the command's process group;
  descendants that start their own session escape.

If cleanup cannot be confirmed the lease stays reserved, shows `"retained": true`
in `status`, and `release --force` frees it. Lease state lives in memory only.

## Target GC

GC plans from a status snapshot, then takes an exclusive lock on each target's
owner before deleting it; queued and running leases hold a shared lock on theirs.
The owner of a build and of a target dir is the Git checkout root, else the highest
ancestor with a `Cargo.toml`, else the directory itself, so a build never locks
`$HOME` or `/`. A Cargo build that writes somewhere else (`--target-dir`,
`CARGO_TARGET_DIR` or `build.target-dir`, resolved the way Cargo does) tells the daemon,
and the directory holding that target dir is kept and locked too, even when it is in
another checkout. A target dir's age is its newest file. `--apply` deletes; only
Cargo-marked `target/` dirs are candidates. The free-space goal uses the first
root's filesystem.

## Tests

```sh
mise exec -- cargo nextest run -p trogon-host-budget
```

On Linux the end-to-end tests run on cgroup scopes when `systemd-run --user`
works; set `HOSTBUDGET_TEST_ISOLATION=supervisor` and run inside
`unshare --user --map-current-user --pid --fork --mount-proc` for the other
backend. The benchmark rig and its results are in
[`experiments/host-budget`](../../../../experiments/host-budget/README.md).
