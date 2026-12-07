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

## Memory

A request must fit the declared budget and the free memory the OS reports, less
`--reserve-mb`. Each running lease holds `declared − measured use` (cgroup
`memory.current`, else its process group's RSS), so a build that has not ramped up
keeps its claim. On Linux the queues also hold while PSI memory `some avg10` exceeds
`--max-memory-pressure` (10%). An idle host always admits the head of each queue.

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
`$HOME` or `/`. A target dir's age is its newest file. `--apply` deletes; only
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
