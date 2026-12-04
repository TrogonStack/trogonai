# Seed-driven fuzzing, a possible alternative

This repository stores fuzz inputs as bytes: committed seeds, a local corpus,
and crash files, all decoded by `arbitrary` into each target's `Input`. See
[How fuzzing works](/architecture/harness/fuzzing). TigerBeetle stores no input files at all. A
fuzzer there is a function of one number, and a failing run is reproduced by
running that number again.

This page describes TigerBeetle's approach, compares it with the current
setup, and records what adopting it would take. It is not adopted. The
TigerBeetle details were read from
[commit `0450c32b`](https://github.com/tigerbeetle/tigerbeetle/tree/0450c32b2c3c3ab6114f3402cc601341cc8192aa)
of their repository in October 2026.

## How TigerBeetle fuzzes

### A fuzzer is a function of a seed

Every fuzzer receives the same arguments, defined in
[`src/testing/fuzz.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/testing/fuzz.zig#L85-L89):

```zig
pub const FuzzArgs = struct {
    io: std.Io,
    seed: u64,
    events_max: ?usize,
};
```

The fuzzer seeds a pseudo-random number generator with `seed` and draws every
decision from it: sizes, values, which operation comes next, and the seeds of
simulated components such as storage. `events_max` caps how many operations a
run performs. The same seed always produces the same run.

They own the generator instead of using the standard library's. The header of
[`src/stdx/prng.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/stdx/prng.zig#L9-L15)
gives the reasons: to "remove floating point from the API, to ensure
determinism; isolate our test suite from stdlib API churn; isolate TigerBeetle
from the churn in the PRNG algorithms".

Generators lean on swarm testing: each run randomly disables some kinds of
operation and gives the rest very different probabilities, so different seeds
explore very different mixes. The
[swarm testing post](https://tigerbeetle.com/blog/2025-04-23-swarm-testing-data-structures/)
puts it as "you should sample the probabilities themselves!"

### No coverage guidance

The fuzzers are ordinary programs. Nothing watches which code an input
reaches, and nothing keeps interesting inputs for later. A
[2025 post on their fuzzers](https://tigerbeetle.com/blog/2025-11-28-tale-of-four-fuzzers/)
says of one case that "it would've been better to use a real coverage-guided
fuzzer like libFuzzer", and suggests as future work that "we can drive a PRNG
through a fuzzer" to combine structured generation with coverage guidance.

### Running and reproducing

- `zig build fuzz -- lsm_tree` picks a random seed and logs `Fuzz seed = <n>`
  before doing anything else
  ([`src/fuzz_tests.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/fuzz_tests.zig#L140-L141)).
- `zig build fuzz -- lsm_tree <n>` replays that exact run.
- `zig build fuzz -- smoke` runs every fuzzer with seed `123` and a
  per-fuzzer event cap, and logs an error when one takes more than 10 seconds
  ([`src/fuzz_tests.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/fuzz_tests.zig#L91-L135)).
  It is part of `zig build ci`
  ([`build.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/build.zig#L624)).
- The same CI step runs the whole-cluster simulator with the Git commit hash
  as its seed, "that way, we run simulator on CI, we run it with different,
  'random' seeds, but the failures remain reproducible just from the commit
  hash!"
  ([`src/testing/fuzz.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/testing/fuzz.zig#L91-L104)).

This only works because the code under test is deterministic.
[`docs/ARCHITECTURE.md`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/docs/ARCHITECTURE.md)
calls determinism a principle above static allocation: "Any test failure can
be reliably reproduced by sharing a seed that led to the failure." The
simulator stubs out the clock, network, and disk.

### Long runs on a fleet

Until August 2026 the repository contained the Continuous Fuzzing
Orchestrator,
[`src/scripts/cfo.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/5d81908983323d8399017f4f9ee3bb4ee911d0de/src/scripts/cfo.zig).
Machines ran it in a loop. It picked a fuzzer by weight and a fresh random
seed for every run, fuzzed `main`, the release branch, and pull requests
labelled `fuzz <fuzzer>`, and pushed results to a Git repository holding a
JSON file. It kept a few seeds per commit and fuzzer, preferring failing
seeds and those that failed fastest. A
[March 2025 newsletter](https://tigerbeetle.com/newsletters/2025-03-05-february-in-tigerland)
describes "multiple servers with a total of 1,000 CPU cores".

Releases soak on that fleet. Their
[changelog](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/CHANGELOG.md)
says a release "is tagged on Friday, spends a weekend on the CFO fleet, and is
published on Monday".

[Commit `34a6d6bd`](https://github.com/tigerbeetle/tigerbeetle/commit/34a6d6bdefcdc469b680d923a57592f838d4d136)
removed the orchestrator from the repository with no stated reason. Where it
runs now is not public.

### Regressions

No stored inputs were found. A fix records the seed in the commit message, for
example `Seed: ./zig/zig build fuzz -- lsm_manifest_log 12640215271813592212`
in
[commit `d74c3ab5`](https://github.com/tigerbeetle/tigerbeetle/commit/d74c3ab5193b442192b5e770219c717e62cbf36d),
and the generator is often improved so that it finds that class of bug
sooner. Hard-coded seeds appear in tests, but to check a generator's
statistics, not to replay a past failure.

## Side by side

| | This repository | TigerBeetle |
| --- | --- | --- |
| Fuzzer input | Bytes, decoded by `arbitrary` | A `u64` seed driving a PRNG |
| Search | Coverage-guided by libFuzzer | Fresh random seeds, no coverage feedback |
| Gating check | Replay the committed seeds (`harness:fuzz-check`) | Smoke run, fixed seed, capped events |
| Stored inputs | Seeds in git, corpus ignored by git in each checkout | None |
| Regression record | A seed file, replayed by `cargo test` | A seed in the commit message |
| What invalidates a stored input | A change to `Input` or to `arbitrary`'s encoding | Any change to the generator or the PRNG |
| Long runs | Local runs, minutes per target; no scheduled run yet | Continuous, on a dedicated fleet |

## What it would gain

- **No input files.** A failure is one number in a log line, and reproducing
  it needs nothing but the code at that commit.
- **Runs that differ every time.** A fixed-seed smoke run gives the stable
  pull request check, and every other run, including the commit-hash trick,
  explores new ground for free.
- **Generators built for the domain.** Swarm weights and edge-biased values
  are written directly into the generator instead of hoping mutation finds
  them.

## What it would cost

- **Coverage guidance.** libFuzzer keeps any input that reaches new code and
  mutates from there, which is how it works its way into deep branches of a
  parser. Random seeds start from nothing every time. TigerBeetle makes up for
  it with a fleet running all week and with hand-tuned generators. This
  repository's targets are mostly byte-level parsers, such as URLs, terminal
  escapes, and protocol frames, where coverage guidance pays off most, and its
  budget is minutes per target, not a fleet.
- **The same fragility, less visible.** A seed means something only through
  the generator, just as a seed file means something only through `Input`.
  Changing a generator reinterprets every recorded seed, and unlike a seed
  file that stops decoding, a number never fails to "decode", so nothing
  reports it.
- **A rewrite of every target's input generation.**
- **Determinism discipline**, for any target that touches time, I/O, or
  iteration order. Most targets here are pure functions, so this is small for
  them.

## A path that keeps libFuzzer

The following is a judgment for this repository, not something TigerBeetle
does.

`arbitrary` already behaves like a seeded generator. Its documentation for
[`Unstructured`](https://docs.rs/arbitrary/latest/arbitrary/struct.Unstructured.html)
describes the raw input as a "DNA string" describing how to build a type, and
when the bytes run out it returns defaults instead of failing. So each target
can be fed from a seed without rewriting it:

1. Expand a `u64` seed into a buffer of bytes with a PRNG whose output is
   stable across versions, such as a ChaCha generator from the `rand_chacha`
   crate or a hand-written SplitMix64. Avoid `rand`'s `StdRng`, whose
   [documentation](https://docs.rs/rand/latest/rand/rngs/struct.StdRng.html)
   says "even with a fixed seed, output is not portable".
2. Decode that buffer into `Input` and call the existing `check`.
3. Add a smoke test per target that runs a fixed seed in `cargo test`, and an
   optional run that picks a random seed and prints a command to reproduce it.

This adds TigerBeetle's cheap random runs alongside libFuzzer's coverage
guidance, and leaves the committed seeds, corpus, and promotion flow as they
are. A seed recorded this way is tied to the PRNG, the buffer size, `Input`,
and `arbitrary` at once, so it is a weaker regression record than a seed
file.

## When to revisit

- Fuzz runs stop finding anything, and the bugs that slip through are
  long sequences of operations rather than malformed bytes.
- Keeping seed files valid across `Input` changes becomes a recurring cost.
- Dedicated machines become available for continuous fuzzing.

## Sources

- TigerBeetle source at `0450c32b`:
  [`src/testing/fuzz.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/testing/fuzz.zig),
  [`src/fuzz_tests.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/fuzz_tests.zig),
  [`src/stdx/prng.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/src/stdx/prng.zig),
  [`build.zig`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/build.zig),
  [`docs/ARCHITECTURE.md`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/docs/ARCHITECTURE.md),
  [`docs/internals/vopr.md`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/docs/internals/vopr.md),
  [`CHANGELOG.md`](https://github.com/tigerbeetle/tigerbeetle/blob/0450c32b2c3c3ab6114f3402cc601341cc8192aa/CHANGELOG.md)
- The orchestrator before its removal:
  [`src/scripts/cfo.zig` at `5d819089`](https://github.com/tigerbeetle/tigerbeetle/blob/5d81908983323d8399017f4f9ee3bb4ee911d0de/src/scripts/cfo.zig)
- [TigerBeetle blog, 2025-11-28, on their fuzzers](https://tigerbeetle.com/blog/2025-11-28-tale-of-four-fuzzers/)
- [TigerBeetle blog, 2025-04-23, on swarm testing](https://tigerbeetle.com/blog/2025-04-23-swarm-testing-data-structures/)
- [TigerBeetle blog, 2025-06-06, on fuzzer blind spots](https://tigerbeetle.com/blog/2025-06-06-fuzzer-blind-spots-meet-jepsen/)
- [TigerBeetle newsletter, March 2025](https://tigerbeetle.com/newsletters/2025-03-05-february-in-tigerland)
