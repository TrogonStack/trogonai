# How fuzzing works

Fuzzing here means checking a property against inputs a machine invents. Each
fuzz target pairs a property, such as "an admitted URL reads back the same way",
with an input type that `arbitrary` can build from raw bytes. libFuzzer feeds
the target bytes, watches which code each input reaches, and keeps mutating the
inputs that reach new code. When the property fails, the input that broke it
is a bug report.

The exact files, tasks, and settings are listed in the
[fuzzing reference](/reference/harness/fuzzing). This page explains how the parts
fit together and why each kind of input lives where it does. Paths on this page
are relative to the fuzz crate, `rsworkspace/fuzz/trogonai-harness-fuzz`.

## One property, three ways to run it

A target's property lives once, in `src/<target>.rs`, as a `check`
function. The same function runs in three settings:

- **Under the fuzzer.** `fuzz_targets/<target>.rs` is a thin libFuzzer
  binary that decodes bytes into the target's `Input` and calls `check`. This
  is how new bugs are found.
- **As a normal test.** The target's `seeds_pass_every_property` test decodes
  every committed seed into an `Input` and calls `check`. There is no fuzzer
  and no randomness: the same files give the same result every time.
- **As example tests.** Hand-written `#[test]` cases next to the property call
  it on inputs someone thought to write down.

Keeping a single `check` means a seed that once crashed the fuzzer fails the
normal test in the same way.

## The life of an input

```mermaid
flowchart LR
    seeds["Committed seeds<br/>seeds/&lt;target&gt;/"]
    corpus["Corpus<br/>corpus/&lt;target&gt;/<br/>(local, ignored by git)"]
    fuzzer(("libFuzzer"))
    crash["Crash file<br/>artifacts/&lt;target&gt;/"]
    test["seeds_pass_every_property<br/>(cargo test, and harness:fuzz-check)"]

    seeds -- starting inputs --> fuzzer
    corpus -- starting inputs --> fuzzer
    fuzzer -- new coverage --> corpus
    fuzzer -- property fails --> crash
    crash -- "mise run harness:fuzz-promote" --> seeds
    seeds -- replayed by --> test
```

A run starts from the committed seeds and from the corpus that
earlier runs built in the same checkout. libFuzzer mutates those inputs. An input that reaches
code no earlier input reached is written into the corpus directory. The seeds
directory is never written to: the run passes the corpus directory first, and
the [libFuzzer documentation](https://llvm.org/docs/LibFuzzer.html) states
that "any new test inputs that are generated will be written back to the first
corpus directory".

When an input breaks the property, libFuzzer stops and writes that input to
`artifacts/<target>/`. A person then promotes
it into `seeds/<target>/`, fixes the bug, and commits both. From then on
the bug is a normal test that runs with every seed replay, without any fuzzing.

After a clean run, the corpus is minimized to the inputs that still add
coverage by `harness:fuzz-minimize` for the next run. After a failing run
it is better left as it is: minimizing replays every input, and each one that also
fails would land in `artifacts/<target>/` next to the real crash.

## What runs when

| When | What runs | What it can catch |
| --- | --- | --- |
| `harness:fuzz-check` | Seed replay and example tests in the fuzz crate, plus a short run of the Markdown targets from their seeds | A change that breaks a known input |
| `harness:fuzz` or `harness:fuzz-run` | Each property target fuzzed from its seeds and local corpus, or one target for as long as you like | Inputs nobody has seen yet |

The `CI Harness` workflow runs `harness:fuzz-check` on pull requests and on
`main`, which includes a bounded 30 second `harness:fuzz-run` of each Markdown
target. Nothing runs `harness:fuzz`, or a longer `harness:fuzz-run`, on a
schedule yet, so open ended runs happen locally. The split is deliberate. A
check that gates a change has to give the same answer every time it runs, so
for the property targets it only replays inputs already on disk. Searching
for new inputs is open ended and sometimes finds a bug in code nobody touched,
so it belongs on a schedule where a failure becomes a crash file to look at,
not a blocked pull request.

The Markdown targets follow the same model. `harness:fuzz-check` also runs
each one for a short, bounded time from its committed seeds, and `harness:fuzz`
fuzzes them like the rest.

## Why seeds are in git and the corpus is not

Seeds and corpus files are both just inputs, and libFuzzer treats them the
same way. They differ in who chose them and how long they should live.

A seed is chosen by a person. It is small, it was reviewed with the change
that added it, and it stands for something: a shape the input should cover, or
a bug that must not come back. The
[guide to writing a good fuzz target](https://github.com/google/fuzzing/blob/master/docs/good-fuzz-target.md)
asks for a seed corpus that runs "as part of the usual testing process" and
says that inputs that trigger bugs "are added to the seed corpus as a form of
regression testing". That is the role `seeds/` plays.

The corpus is chosen by the fuzzer. It grows on every run, much of it is
redundant until minimized, and what counts as "new coverage" changes whenever
the code changes. Committing it would turn every run into a large diff
nobody can review. cargo-fuzz's own project template ignores `corpus/` and
`artifacts/`, and `.gitignore` does the same.

The corpus still matters: without it every run would start from the seeds
and spend its time rediscovering earlier coverage. So it is kept outside
git, in each checkout's ignored `corpus/` directory. The
[ClusterFuzzLite documentation](https://google.github.io/clusterfuzzlite/running-clusterfuzzlite/github-actions/)
stores its corpus outside the source repository for the same reason, and adds:
"If batch fuzzing is running, you must also run corpus pruning." `harness:fuzz-minimize`
minimizes the corpus with `cargo fuzz cmin`.

Losing the corpus costs coverage time and nothing else. Every correctness
check lives in the committed seeds.

## Why a crash is promoted instead of kept

A crash file on its own is evidence, not protection. A file under `artifacts/` is
ignored by git, and nothing replays it. Copying it into `seeds/<target>/` turns it into a
test that runs on every change, so the fix stays fixed. The steps are in
[Turn a fuzz crash into a seed](/how-to/harness/turn-a-fuzz-crash-into-a-seed).

## Why a seed can go stale

A seed file is raw bytes. It means something only through the `Input` type
and the `arbitrary` crate that decode it. Change the `Input` type, or upgrade
`arbitrary` across a change to its encoding, and the same bytes decode into a
different value or fail to decode at all.

A seed that fails to decode fails `seeds_pass_every_property` and names the
file. Skipping it instead would quietly turn a regression test into a test
that checks nothing. A seed that still decodes, but into a different value, is
not caught: the test passes, while the original input is no longer exercised.
After changing an `Input` type, review the seeds for that target with that in
mind. [Fix a seed that no longer decodes](/how-to/harness/fix-a-stale-fuzz-seed)
covers both cases.

This coupling between stored bytes and the code that reads them is the main
weakness of a byte-based setup. It is also the main reason to look at
[seed-driven fuzzing](/architecture/harness/fuzzing-seed-driven-alternative), where a test input
is a number instead of a file.
