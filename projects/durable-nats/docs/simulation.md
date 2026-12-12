# Deterministic simulation

The simulator is an integration test that explores bounded fault schedules
against the real engine request handler. It replaces storage, publishing, and
the clock with deterministic in-memory implementations, then drives the same
`execute_request_with_io` entry point the production transports use. The
engine's handlers, outbox, lease fencing, timer expiry, and recovery logic are
the production code, not a model of it.

It is a model of workers and the broker. It does not exercise real storage
latency, CAS contention between concurrent requests, network failures, or
broker retention and delivery behavior. Those paths have separate tests.

## Model world

One run has one origin state, a controllable clock, three simulated worker
processes, and one client. Workers issue the same requests a real worker
issues: acquire, heartbeat, fence a child create, suspend, release, fulfill,
and read. Each request carries the task version the worker believes it owns.
A worker that crashes forgets its local attempt and stops. A replacement is a
new process that takes over the lease recorded in durable state. A replacement
can also leave the old process running. That zombie worker keeps its local
attempt and continues to send heartbeat, fence, suspend, release, and fulfill
requests for its old task version after the replacement has acquired the task.

The broker model keeps an execute queue, a duplicate of the last execute
delivery, and scheduled timer deliveries. Published outbox messages become
queued deliveries. Timer deliveries are held until their deadline, rounded up
to the broker's one-second scheduling precision. Delivered task timeout
requests are retained so the schedule can deliver one early, deliver it twice,
or deliver it after a later acquisition has replaced the acquisition it was
armed for.

## Workloads

Each seed selects one workload:

- `sequential_2` or `sequential_3`: a root creates and awaits two or three
  child steps in order.
- `timer_wait`: the root waits on a timer promise.
- `external_wait`: the root waits on an external promise that the client may
  settle.
- `non_idempotent`: the root's step is not safe to repeat. The worker creates
  `<task>/inflight/N` markers before running the effect and closes the marker
  only after the result is acknowledged.

## Events

A schedule is a bounded list of these events:

- `deliver`: move the next execute delivery to a worker slot.
- `worker_request`: let a worker advance its current attempt.
- `crash`: stop a worker and discard its local state.
- `replace`: start a replacement worker in a slot and take over its lease.
- `replace_keep_old`: start a replacement but leave the old process alive
  with its old attempt. The old process is then a zombie.
- `duplicate`: redeliver the last execute message.
- `drop_reply`: commit the worker's next request but discard its reply, then
  let the worker read back the durable record.
- `advance_clock`: move the simulated clock by a chosen step.
- `timer_sweep`: deliver due timer and lease messages, then run the expiry
  projection.
- `recovery_sweep`: run the outbox recovery flush.
- `settle_external`: settle the external wait from the client.
- `release`: release the worker's current acquisition.
- `zombie_request`: advance the most recent zombie in a slot.
- `zombie_release`: release using the zombie's old task version, or its last
  attempt if it already stopped.
- `zombie_fence`: send a fenced action with the zombie's old task version.
- `early_timeout`: deliver a scheduled lease or retry timeout before its
  deadline.
- `duplicate_timeout`: deliver a previously delivered lease or retry timeout
  again.
- `stale_timeout`: deliver a retained lease or retry timeout after the task
  has been acquired or armed again.
- `stale_acquire`: present an old execute version for a pending task.
- `foreign_heartbeat`: heartbeat an acquired task with the current version
  and a pid that does not own it.
- `owner_heartbeat`: heartbeat an acquired task with the owner's pid and the
  previous task version.
- `expired_promise_acquire`: create and release a short-lived targeted task,
  advance past its promise deadline without a timer sweep, then attempt the
  acquisition. The acquire must return 409 after the pipeline's pre-dispatch
  timeout projection.
- `timeout_state_probe`: arm a lease whose TTL equals the retry TTL, deliver
  that lease timeout early, release at the same clock value so the pending
  task keeps the same version and deadline, then redeliver the old lease
  timeout.

Schedule generation uses a seeded generator from the `rand` crate. The
simulation itself never reads the wall clock.

## Fairness and quiescing

The random prefix injects faults for a bounded number of events. Liveness
assertions apply only after a separate quiesce phase:

1. No more faults are injected.
2. One healthy worker takes every queued delivery until nothing is eligible.
3. Timer and recovery sweeps run after each round of work.
4. The clock advances to each relevant lease or timer deadline until no
   deadline within the bounded window remains.

The phase is bounded by `quiesce_rounds` and `quiesce_window_ms`. A run that
cannot settle within those bounds fails the progress invariant.

## Invariants

The suite checks these after every engine call and again after quiescing:

- Terminal outcome: a promise that became terminal never changes or returns
  to pending. A later settle attempt returns the first settlement, and
  `promise.get`, `promise.search`, `task.get`, `task.search`, `run.inspect`,
  and `schedule.search` agree with durable state.
- Stale fencing: a worker request that no longer matches the durable task
  version or owner is rejected, and it does not change durable state. Stale
  heartbeats are checked for no state change even though their response is
  always a success. The check covers heartbeat, fence, suspend, release,
  fulfill, and acquire requests from zombies and redeliveries. Two heartbeat
  probes isolate the version and owner checks: one uses the owner pid with a
  stale version, the other uses the current version with a foreign pid.
- Timers: no timeout settles a promise before its deadline on the simulated
  clock, and after quiescing every due timer has been processed.
- Task timeouts: a task timeout that arrives before its deadline does not
  release the acquisition (`timeout_early`). A timeout whose state, version,
  or deadline no longer matches the armed task does not change the task
  (`timeout_stale`). A timeout armed for one acquisition therefore cannot end
  a later one, and a retry timeout cannot be applied twice. A state-only
  mismatch also must not change execute or timer deliveries, because an early
  lease timeout can otherwise re-arm the wrong timeout type while leaving the
  task fields unchanged.
- Expired-promise acquires: an acquire attempted after the promise deadline
  returns 409 and changes no durable state beyond the pre-dispatch timeout
  projection (`acquire_expired_promise`). The simulated worker does not run
  user code for the rejected acquisition.
- Interrupted effects: a non-idempotent effect runs at most once. A
  replacement that finds a pending in-flight marker settles the step as
  interrupted instead of running the effect again. Effect invocations are
  counted in the simulated worker, including effects attempted by zombie
  workers on the non-idempotent workload.
- Progress: after quiescing, every root is terminal or is suspended on a
  legitimately pending external wait.

The suite also requires the faults to actually happen. Across the default
seed range, crashes, duplicates, lost replies, clock advances, and stale
requests must each occur and each coincide with in-flight work. Timer wakes,
recovery sweeps, and lease replacements must also occur. Zombie replacements
must occur on the non-idempotent workload, and zombie heartbeat, fence,
suspend, release, and fulfill requests must each be sent after a newer
acquisition exists. Stale acquires, foreign heartbeats, and owner-pid stale
version heartbeats must occur. Lease and retry timeouts must each be delivered
early, twice, and after a later acquisition. Expired-promise acquire attempts
and lease timeouts addressed to a pending task with the same version and
deadline must also occur.

## Running

Run the deterministic suite from the repository root:

```sh
mise exec -- cargo test --locked --test simulation_test
```

The test prints a digest of every trace and aggregate fault counters. The
default range is 24 seeds of 64 events each.

Environment variables read only by this test:

- `DURABLE_SIM_SEED`: run one seed.
- `DURABLE_SIM_SEEDS`: run a count, or an explicit range such as `100..200`.
- `DURABLE_SIM_SEED_START`: start of the default range.
- `DURABLE_SIM_EVENTS`: override the event bound.
- `DURABLE_SIM_CASE`: replay one stored case by file path.
- `DURABLE_SIM_WRITE_SELF_CHECK=1`: regenerate the minimized self-check
  fixture.

Examples:

```sh
DURABLE_SIM_SEED=29 mise exec -- cargo test --locked --test simulation_test -- --nocapture
DURABLE_SIM_SEEDS=100..200 DURABLE_SIM_EVENTS=96 mise exec -- cargo test --locked --test simulation_test
DURABLE_SIM_CASE=tests/fixtures/simulation/self_check_broken_worker.json mise exec -- cargo test --locked --test simulation_test replay_stored_cases -- --nocapture
```

## Failures and minimization

A failure prints the seed, bounds, invariant, a replay command for the seed,
and the minimized schedule. The minimizer delta-debugs the event list while
the same invariant keeps failing, then writes a JSON case under
`tests/fixtures/simulation/` with the replay command.

Stored cases are replayed by `replay_stored_cases` on every default run. A
case whose name starts with `known_defect_` is skipped by the normal replay
test and is run only by the ignored `replay_known_defect_cases` test. That is
where a real engine invariant violation is kept, with its reason and replay
command.

The self-check case is named `self_check_broken_worker`. It uses a
deliberately broken simulated worker that ignores a pending in-flight marker
and runs the effect again. The suite asserts that this defect is found,
minimized, and reproduced by replaying the stored case. It is a test of the
simulator, not an engine defect.

## Guard mutation checks

Each row was tested in a scratch clone containing the last commit plus these
simulator files. One guard was changed at a time, the default seed range was
run, and `src/` was restored before the next row. The seed is the first
default-range failure. The full `handle_task_timeout` stale guard is
`if task.state != armed_state || task.version != data.version || task.timeout_at != Some(data.timeout_at)`.

| Guard | Exact edit | Result | Invariant | Seed |
| --- | --- | --- | --- | --- |
| `handle_task_fulfill` version | `if task.state != "acquired" \|\| task.version != version` becomes `if task.state != "acquired"` | caught | `stale_fence` | 4 |
| `handle_task_timeout` not-before | `if data.timeout_at > now` becomes `if false && data.timeout_at > now` | caught | `timeout_early` | 0 |
| `handle_task_timeout` stale acquisition | the state, version, and deadline guard becomes `if task.state != armed_state` | caught | `timeout_stale` | 0 |
| `handle_task_suspend` version | `if task.state != "acquired" \|\| task.version != version` becomes `if task.state != "acquired"` | caught | `stale_fence` | 1 |
| `handle_task_release` version | `if task.state != "acquired" \|\| task.version != version` becomes `if task.state != "acquired"` | caught | `stale_fence` | 19 |
| `handle_task_acquire` version | `if task.state != "pending" \|\| task.version != version` becomes `if task.state != "pending"` | caught | `stale_fence` | 0 |
| `handle_task_fence` version | `if task.state != "acquired" \|\| task.version != version` becomes `if task.state != "acquired"` | caught | `stale_fence` | 5 |
| `handle_task_heartbeat` version | remove `&& task.version == version` | caught | `stale_fence` | 15 |
| `handle_task_heartbeat` owner | remove `&& task.pid.as_deref() == Some(data.pid.as_str())` | caught | `stale_fence` | 0 |
| `apply_promise_settle` settle-once | `if state.promises.get(&data.id).map(\|p\| p.is_settled()).unwrap_or(false)` becomes `if false && state.promises.get(&data.id).map(\|p\| p.is_settled()).unwrap_or(false)` | caught | `terminal_outcome` | 0 |
| `handle_task_timeout` state | the state, version, and deadline guard becomes `if task.version != data.version \|\| task.timeout_at != Some(data.timeout_at)` | caught | `timeout_stale` | 0 |
| `handle_task_timeout` version | the state, version, and deadline guard becomes `if task.state != armed_state \|\| task.timeout_at != Some(data.timeout_at)` | caught | `timeout_stale` | 11 |
| `handle_task_timeout` deadline | the state, version, and deadline guard becomes `if task.state != armed_state \|\| task.version != data.version` | caught | `timeout_stale` | 4 |
| `handle_task_acquire` promise liveness | `if !promise_ok` becomes `if false && !promise_ok` | equivalent: `dispatch_with_schedule_limit` calls `apply_timeouts` before every handler, and `settle_promise` marks the task fulfilled when the due promise settles. The handler therefore never sees a pending task with a due pending promise. Missing or settled promises also imply no pending task because requests never remove promises or tasks. The generated expired-deadline acquire returns 409 in both versions | none | none |

The state-only timeout case is reachable without changing version or
deadline. `handle_task_create` arms a lease with `timeout_at = now + ttl`.
Choosing `ttl == retry_ttl` and calling `handle_task_release` at that same
`now` leaves the task pending with the same version and
`timeout_at = now + retry_ttl`, which equals the old lease deadline. The old
lease timeout is a valid request with a matching version and deadline but the
other armed state. The simulator observes the mutant by the extra broker timer
it publishes, not by a task-field change.

## Adding a workload

Add a `Workload` variant in `tests/simulation/model.rs`, give it a stable
name, map seeds to it in `config_for_seed`, and teach `child_create_action`
and the root worker phases how to create and await it. Keep every child ID
under `root` so preload and inspection stay within one branch. If the
workload waits on something external, make the wait promise external and give
it a deadline beyond the quiesce window. Add any new effect accounting to
`effect_counts` and to the final checks.

## Broker drift check

Two ignored tests run a fixed schedule through the simulator with the real
storage and publishing edges against a real broker in a container, then
compare the final promise states with the in-memory prediction. One covers a
worker crash during a non-idempotent step followed by replacement. The other
covers duplicate delivery after completion.

Run them with Docker available:

```sh
mise exec -- cargo test --locked --test simulation_test -- --ignored --test-threads=1
```

The same command also runs the ignored real-defect replay test. A broker
fixture used by these tests is removed when the test process ends.

## Faults left out

The simulator does not inject outbox publish failures, save failures, or CAS
conflicts. The `PipelineIo` seam supports them, but they are not part of the
schedule generator yet. It also does not model broker acknowledgement loss,
consumer redelivery timing, multiple origins, cron schedules, or concurrent
requests racing inside one origin. Losing a reply after commit is injected at
the test boundary by discarding the reply returned after the engine commits,
so no extra engine seam is needed.

A replaced worker can now keep running and send stale requests, and task
timeouts can be delivered early, twice, or after a later acquisition. The
state-only `handle_task_timeout` case is covered by `timeout_state_probe`.
The `handle_task_acquire` promise-liveness guard is equivalent for reachable
request sequences because `dispatch_with_schedule_limit` calls
`apply_timeouts` before routing, and `settle_promise` fulfills the task when
its due promise settles. The `expired_promise_acquire` probe still drives the
expired-deadline attempt and verifies the 409 response and the exact timeout
projection. Malformed requests, unknown timeout types, a settled promise on a
pending task, real broker acknowledgement loss, consumer redelivery timing,
multiple origins, cron schedules, and concurrent requests racing inside one
origin remain outside the model; the ignored drift tests compare a few fixed
schedules against a real broker.
