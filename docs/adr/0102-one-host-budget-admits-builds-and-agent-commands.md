---
number: "0102"
slug: one-host-budget-admits-builds-and-agent-commands
status: draft
date: 2026-12-06
---

# ADR#0102: One Host Budget Admits Every Build and Test an Agent Runs: Reserved Slots for Big Work, a Shared Jobserver Pool for Small Work

## Context

Agents run many sessions on one machine, each in its own worktree, and each
session starts builds and tests as if it had the machine to itself. Cargo
defaults to one job per CPU, so eight sessions with cold builds on a 16-thread
host run 64 `rustc` processes at once and use 14 GiB of memory where 4 GiB
does the same work. Nothing shares CPU between sessions, and nothing stops a
cache cleaner from deleting a target dir while a build is using it. In one of
our runs a build cache's cleaner removed the directory holding a running
daemon's binary.

We built a standalone daemon in `experiments/host-budget` and benchmarked the
choices on a shared 16-thread, 62 GB Linux host across eight rounds. Each
build was a cold `cargo build` of the same mid-sized project (reqwest, rustls,
tokio, clap, syn) in its own target dir, with no compiler cache, asking for 8
CPUs. Three workloads: eight cold builds at once (batch); four cold builds
with one agent rebuilding a single edited crate 3 s in (quick); and six cold
builds while three agents each edit and rebuild one crate in a loop, pausing
2 s between edits, until the cold builds finish (mixed). Other users'
jobs added noise of up to about 20% between repetitions; one round ran on a
quiet host.

- **Any budget beat none.** Every managed setup held `rustc` at 16–17 and
  peak memory at 3.4–5.0 GiB, against 33–64 processes and 7.5–14 GiB
  unmanaged, and on a quiet host every managed setup finished big builds
  sooner on average than the unmanaged host (54–94 s against 88–109 s mean
  finish for eight builds).
- **Reserved CPU slots finish big builds earliest.** Builds run in waves of
  two with 8 slots each. On the quiet host, eight builds finished at a mean
  of 54–76 s with slots, 68–73 s with a shared jobserver capped at two big
  builds, and 74–94 s with one shared jobserver.
- **Reserved slots make small work wait.** A one-crate rebuild queued behind
  the cold builds for 35–53 s, because a 2-CPU job never fits beside two
  8-CPU builds holding all 16 slots. Backfill does not help for the same
  reason.
- **A shared GNU make jobserver makes small work start at once** (0.7–1.7 s,
  the same as on an unmanaged host), but builds sharing one pool finish late
  together: each wave of two took 27–30 s against 21–23 s for two builds with
  private slots.
- **Slots for big work plus a small pool for small work kept both
  strengths.** Leases asking for 4 or more CPUs held reserved slots; smaller
  leases shared a 4-token jobserver on top of the 16 slots, in their own
  queue. The quick rebuild took 1.1–1.2 s, and in the one repetition run at
  moderate load the eight builds finished at a mean of 63 s against 76 s for
  slots and 66 s for the capped jobserver, with no extra memory. The later
  repetitions ran on a saturated host and only show that it stayed within
  noise of the capped jobserver.
- **In the mixed workload, slots alone starved the agents and the small pool
  fixed it for about 10% on big builds.** With slots only, each agent's first
  rebuild waited 63–71 s for every cold build to finish, so three agents got
  through three edits. With a 4-token small pool they got through 67–73, each
  taking 1.1–1.2 s at the median and under 3 s at worst (3.1–3.3 s median
  unmanaged), while the cold builds' mean finish went from 42–47 s to
  46–53 s. An 8-token pool did no better than 4, and the capped jobserver
  was within noise of the small pool.
- **On a host shared with unmanaged work, a budget cedes CPU.** With load
  from other users at 12–38, four unmanaged builds finished before every
  managed setup: the budget held our builds to 16 CPUs while the other users'
  jobs did not hold back.

The daemon also owned each command's process family. On Linux each command
ran in its own systemd user scope; `cgroup.kill` stopped every descendant,
including ones that started their own session, and the budget came back only
once the cgroup reported itself empty.

## Decision

1. **One daemon per host admits every build and test an agent runs.** The
   agent's command runs through a client that keeps its working directory,
   environment, stdio and exit status; the daemon decides when it starts and
   owns its processes until they are gone. A command asks for CPU and memory,
   with defaults by command kind.
2. **Big work holds reserved CPU slots; small work shares a jobserver pool.**
   A lease asking for at least a threshold of CPUs (default 4) holds that
   many of the host's slots and gets `CARGO_BUILD_JOBS`,
   `NEXTEST_TEST_THREADS` and `MAKEFLAGS=-jN`. A smaller lease costs one
   token from a separate GNU make `fifo:` jobserver (default 4 tokens, on top
   of the slots) and gets `CARGO_MAKEFLAGS`. Each kind of work keeps its own
   first-in, first-out queue, so a waiting big build never holds back a small
   job. The implementation treats these as named lanes, each either reserved
   or pooled, so lane sizes and thresholds stay configuration.
3. **Memory is admitted against what the host actually has.** A request must
   fit both its declared budget and the free memory the OS reports, less a
   reserve. A running lease keeps holding the part of its declaration it has
   not yet used, so a build that has not ramped up keeps its claim. On Linux
   new work also waits while memory pressure (PSI) is high. An idle host
   always admits the head of each queue, so nothing can wait forever.
4. **A lease's budget comes back only when its processes are gone.** On
   Linux each lease runs in its own cgroup and is released when the cgroup
   is empty; elsewhere the daemon owns the process group. When cleanup cannot
   be confirmed, the lease stays held and is reported until an operator
   releases it.
5. **Nothing deletes a target dir a lease is using.** Queued and running
   leases hold a shared lock on their checkout; target and cache cleanup takes
   an exclusive lock on the owner before deleting. A build cache that prunes
   target dirs must take the same lock or stay out of leased checkouts.
6. **A work key names one unit of work.** A second request with a key that is
   already queued or running is refused, so two sessions do not run the same
   check twice.

The daemon graduates from `experiments/host-budget` into a crate under
`rsworkspace/crates/platform`, with the lanes as configuration rather than the
experiment's fixed modes.

## Consequences

- Small work can run up to the pool size of jobs beyond the host's CPU
  count while big builds hold every slot. We accept that oversubscription,
  about 10% on big builds' mean finish in the mixed workload, to keep
  edit-and-check loops near one second.
- On a host shared with unmanaged work, managed builds can finish later than
  unmanaged ones, because the budget gives CPU to everything else. The budget
  pays off when it manages all the heavy work on the host, so agent hosts
  route their builds and tests through it.
- Commands must declare CPU and memory, or take a default. A low memory
  declaration only weakens admission; the per-lease memory limit is off by
  default so an underestimate does not slow a build unnoticed.
- `nextest` does not use the jobserver, so test threads stay a per-lease
  setting in both lanes.
- On macOS a descendant that starts its own session escapes the process
  group; only Linux gets full cleanup.
- The daemon is per host. Spreading work across hosts is out of scope.

## Alternatives Considered

- **No budget.** Fastest only while other users' unmanaged work competes for
  the host; otherwise slower on average and three times the memory.
- **Reserved slots only.** Best for big builds, but small work waits for a
  whole wave (35–53 s), or for every queued build (63–71 s) when agents keep
  editing.
- **One shared jobserver for everything.** Small work starts at once, but
  every big build finishes late (24–50% later mean finish than slots).
- **A shared jobserver with a cap on concurrent big builds.** No bad case
  either, and the least memory (about 0.5 GiB less), but each wave of big
  builds ran about 30% slower than with private slots on the quiet host.
- **Backfill on reserved slots.** Never helped: small work rarely fits
  beside big builds that hold every slot.

## References

- Experiment, tests, benchmark rig and raw results: [`experiments/host-budget`](../../experiments/host-budget/README.md)
- GNU make jobserver, `fifo:` form. [POSIX Jobserver](https://www.gnu.org/software/make/manual/html_node/POSIX-Jobserver.html)
- cgroup v2 `cgroup.kill`, `cgroup.events`, `memory.peak`, PSI. [Control Group v2](https://www.kernel.org/doc/Documentation/admin-guide/cgroup-v2.rst)
- The repository's held launch and cleanup receipt. [Supervisor control protocol](../../rsworkspace/crates/platform/sandbox-command-supervisor/README.md)
