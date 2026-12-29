# Harness benchmarks

The [hosted ACP benchmark](hosted-acp/README.md) measures fresh process startup and the effect of running two independent reads concurrently.

The [hosted ACP comparison](hosted-comparison/README.md) checks fresh processes against Pi on the same workload and validates a Linux worker in isolation.

The [invoice reconciliation pilot](invoice-pilot/README.md) exercises tool scope, loaded skills and task contracts through the native CLI, with recorded Qwen trials.

The [Rust calendar repair pilot](calendar-repair/README.md) compares two kinds of checker feedback and recompiles the saved repairs against a full Gregorian cycle.

The [delegation and messaging replay](delegation-replay/README.md) runs coordination cases (children, a child asking its parent, an idle peer receiving mail) against a real model, and scores lost results, polling and wasted wakes.

The [test integrity experiment](test-integrity/README.md) gives tasks whose tests contradict their own documentation, and measures where trogonai-agent must state its guidance for the model to leave those tests alone.

The [skill triggering suites](skill-triggering/README.md) measure how often an agent loads an installed skill the prompt does not name, and how a per-turn reminder changes that.

The [skill resource suite](skill-resources/README.md) measures whether an agent finds the files a skill names by relative path, and what saying the skill's directory when it loads changes.

The [lean prompt experiment](lean-prompt/README.md) compares the shipped system prompt with shorter ones on two strong models and a small one, and finds the short prompt helps one strong model, is neutral on the other and hurts the small one.

The [shared context at commit time](shared-context-commit/README.md) experiment measures what to do when shared memory changes while an agent works: accept, rerun, or tell it what changed, how to version what it read, and how to hold external effects until the check passes.

The [invoke recursion experiment](invoke-recursion/README.md) measures whether letting a code-mode program call the model and keep values for its Session, as [ADR#0105](../../docs/adr/0105-programs-call-the-model-through-child-sessions-and-keep-session-scoped-values.md) proposes, answers a long-recall workload with fewer tokens than today's script and subagent tools.

## Running without your GitHub or SSH credentials

A benchmark or agent test runs a model that executes shell commands, often
unprompted. Start it through `harness:sealed`, so that it cannot act on GitHub
or a remote host as you:

```sh
mise run harness:sealed -- \
  --settings /path/to/settings.json --pass-env MY_PROVIDER_KEY \
  --mcp-config /path/to/mcp.json -- \
  "$PWD/rsworkspace/target/debug/trogonai-agent" ask --yolo "..."
```

The command gets a throwaway `HOME`, no `GH_TOKEN`, `GITHUB_TOKEN` or SSH agent,
no git credential helper, and only the variables named with `--pass-env`. The
real `gh` and SSH credential files are masked with `sandbox-exec` on macOS and
`bwrap` on Linux. It does not start unless `gh auth status` and `ssh-add -l` fail
inside, and every MCP server named by `--mcp-config` or the working directory's
`.mcp.json` is ready in `trogonai-agent mcp list --connect`. A project server you
have not trusted counts as not ready: name it in `--mcp-config` instead.

Name the script or binary to run, not a mise task: mise finds its tools through
the real `HOME`. `mise run check:harness-sealed` tests the wrapper.

It guards against a model using your credentials by accident, not a hostile one:

- The network stays open. The [real-repo benchmark](../harbor-openenv/realrepo/README.md)
  is the setup that closes it.
- A command that can reach a Docker socket can mount your files into a container.
  `--pass-env DOCKER_HOST` hands one over where it is not at the default path.
- The harness cannot nest its own `sandbox-exec` confinement inside this one, so
  tests of that confinement fail here.

`harness:eval-delegation` already runs this way.

## Benchmark thresholds

`thresholds.tsv` is a ceiling for each Criterion benchmark. Run `cargo bench`
for the listed crates, then `mise run harness:bench-check`. A median at or
under the maximum passes. A median above it fails the check.

Columns, separated by tabs: Criterion id, reference median in nanoseconds,
maximum median in nanoseconds, and the one-line contract the benchmark
protects. The reference is the measurement the ceiling was chosen from. The
maximum is what the gate enforces.

The sample size and measurement time are fixed in each bench, so every run
uses the same harness. The machine still differs. The first ceilings were
recorded on a local aarch64 machine, with room above that median so
`ubuntu-latest` can pass. Tighten a ceiling after measuring on that runner.
The `CI Harness` workflow runs the bench and `harness:bench-check` there, and
uploads the `estimates.json` files of each run as the
`harness-criterion-<attempt>` artifact.

To change a ceiling on purpose:

1. Run the bench from the repository root:

   ```
   cargo bench --manifest-path rsworkspace/Cargo.toml -p trogonai-harness-tui --bench layout
   # needs target/components/trogonai-workspace-read-tool.wasm: mise run harness:component-workspace-read-tool
   cargo bench --manifest-path rsworkspace/Cargo.toml -p trogonai-harness-tool-roles --bench component_call
   ```

2. Read `rsworkspace/target/criterion/<id>/new/estimates.json` and take `.median.point_estimate`.
3. Edit the reference and the maximum in `thresholds.tsv`. Say in the PR why
   the path got slower or faster, not only that the number moved.
4. Run `mise run harness:bench-check` and confirm the row is `PASS`.


## Cold-resume formatting experiment

The opt-in ACP experiment asks whether an earlier `rustfmt` pass still covers a
single source file. Run it with `rustup`, `rustfmt` and Python 3 available on
`PATH` and permission to bind a loopback socket.

```sh
cargo test --manifest-path rsworkspace/Cargo.toml -p trogonai-harness-cli --test native_context_assembly format_receipt -- --ignored --nocapture
```

Each case runs in two independent profiles. A scripted provider calls the real
shell tool. The driver saves the successful check's source, config and formatter
digests in the fixture profile, then loads the session through ACP and requests
`/compact`. After that process exits, the driver changes an input and reopens
the session in a new process. It checks the compacted summary and the tool
result on the provider wire. The baseline checks the current file again. The
candidate can reuse a matching receipt. Each case has its own expected verdict,
so both arms agreeing on a false pass also fails the test.

The experiment checks captured bytes in an isolated directory with a fixed
edition, a single `max_width` setting and a trusted installed toolchain. It
models a session-owned receipt outside the summary. The formatter result applies
to the observed snapshot. A scripted provider lets us measure the outcome of
using the evidence, but model choice, latency in an interactive session and
general Cargo dependency discovery need separate experiments.

For a faster probe of combined faults, run the seeded driver directly. It varies
source bytes, formatter config and the prior receipt together, then compares
with `rustfmt --check` on the live file or expects `unknown` for a missing input.
The seed and case index identify a failure. This path exercises the checker
without starting ACP.

```sh
python3 experiments/harness-benchmarks/format_receipt_chaos.py --seed 20261128 --cases 128
```

The motivation is to give a resumed plan access to execution evidence whose
applicability can change. PMCoder studies how software-repair agents use
observations when replanning. Work on harness evolution also reports that an
aggregate improvement can hide previously solved tasks that now fail. This
experiment therefore scores every fault against its own expected outcome.
[PMCoder](https://arxiv.org/abs/2608.06811) · [Beneath the Surface](https://arxiv.org/abs/2611.07624)

In the November 28, 2026 macOS run, the 11 pairs agreed on all 11 verdicts.
The candidate ran the formatter on four resumes, and the baseline ran it on
seven. Both used one shell call and two scripted provider calls per resume.
The prior pass survived an unrelated edit and a byte-for-byte restoration. A
same-size edit and a config-only edit each converted the original pass into a
failure. Four cases yielded `unknown` because an input was missing or outside
the supported config. The 128 seeded combinations produced two reused passes,
18 fresh passes, 46 fresh failures and 62 unavailable-input results.

The initial native ACP `session/new` writer rejected a `/compact` that retained
a suffix. A public `session/load` before compaction selected the conversation
writer, after which all pairs compacted and reopened successfully. A separate
negative control found that the installed rustfmt could print a diff for stdin
and still exit zero. The experiment therefore checks an isolated named file.

For a model-driven follow-up, give both arms the same model, prompt and call
budget on held-out workspaces. Offer the receipt to one arm and leave the other
on ordinary tools. Record correct stale-pass refusals, unnecessary reruns,
unknown inputs reported as current, and tool and provider calls for each task.
The scripted run establishes the expected verdicts for that comparison.

### Blinded model-choice trial

The trial reopens 24 real ACP sessions in 12 matched pairs. Both sessions in a
pair start with the same source, formatter, saved formatting pass and user
question. Each session is closed, loaded for `/compact`, closed again, and
reopened after a change. Four pairs change an unrelated file, four change
only the formatter configuration and four remove the pinned formatter. The
seed shuffles the pairs and balances which arm runs first.

The participant sees the verified saved summary, the question, available
actions and its own observations. The adapter checks that the summary and
question arrived on the cold provider request. This controlled view excludes
fixture paths, fault labels, oracle results and scoring information. Every
participant can request a fresh check. The receipt arm can also validate the
prior pass. A mismatch returns `no_match`, leaving the model to decide whether
to spend another call on a fresh check. The adapter maps these actions to fixed
shell commands, and ACP runs them. Three model decisions per session include
the final verdict and explanation.

Run the deterministic control with the built CLI, Python 3, `rustup` and
`rustfmt`. The output path must be new.

```sh
python3 experiments/harness-benchmarks/format_receipt_trial.py --control --output /tmp/format-control.jsonl
```

For the live run, supply an OpenAI-compatible HTTPS chat completions endpoint
and model. The adapter reads its optional bearer token from a private
`--key-file` or the `FORMAT_TRIAL_API_KEY` environment variable. Each arm uses
the same model and decision budget.

```sh
python3 experiments/harness-benchmarks/format_receipt_trial.py \
  --endpoint "$FORMAT_TRIAL_ENDPOINT" --model "$FORMAT_TRIAL_MODEL" \
  --output /tmp/format-live.jsonl
```

Each completed row records the verdict, explanation, tool observations, model
decisions and actual formatter runs after reopening. An independent check of
the live path provides the expected verdict for supported inputs. A missing
formatter yields `unknown`. A reported pass on a failed or unverifiable file
stops the experiment immediately, retaining that row. Malformed answers and
exhausted budgets count as incorrect. Transport errors leave a partial run
and an error row. Compare formatter work between correct, evidence-supported
pairs and report all incorrect, unsupported and incomplete cases alongside
them. Inspect the explanation for the missing-formatter case. The four
repetitions per fault share a question and action interface, so the results
apply to this bounded formatting decision.

The scripted control at seed `81473` produced 24 correct verdicts, each
supported by an observed tool result. Receipt validation saved four formatter
runs and cost four extra decisions when changed configurations needed a fresh
check. A separate negative control returned a pass based solely on the saved
summary after the formatter disappeared. The runner wrote the false pass as
its first row and stopped.

#### Live pilot on qwen3.6-35b-a3b

The live model made 44 decisions across 24 sessions at seed `81473`, with
temperature 0. All 12 baseline sessions produced correct, evidence-supported
answers. Eight of the 12 receipt sessions did so. No session reported a false
pass. In the other four receipt sessions, the model returned a Markdown-fenced
tool request on its first decision. The JSON interface rejected those requests
before any observation or final verdict. Three requested receipt validation and
one requested a fresh check. They count as incorrect under the trial rules.

Across the eight pairs with two supported answers, both arms used 16 model
decisions. The baseline invoked rustfmt six times and the receipt arm four.
Both saved runs followed unrelated edits. The six answers that correctly
returned `unknown` referred to unavailable inputs generically, although the
observation identified the formatter. This pilot supports testing native tool
calling or schema-constrained output before extending receipts to Cargo.
[Per-session decisions and observations](results/format_receipt_qwen3.6_seed81473.jsonl)

#### Native function calls on the four failed receipt pairs

At seed `81473`, pairs 2, 4, 7 and 11 contain two configuration changes and
two missing formatters. The rerun kept the original workspaces' starting bytes,
arm order, question, model and three-decision limit. The native interface
advertises `check_format()`, receipt-arm-only `validate_receipt()`, and
`answer(verdict, reason)`. It sends observations as tool results linked to the
provider's call ID. A call with invalid arguments consumes a decision and
returns a correction without executing the tool.

| Correct verdicts supported by a tool observation | Baseline | Receipt |
| --- | ---: | ---: |
| Original live JSON-text interface, selected pairs | 4/4 | 0/4 |
| Live native function calls, same pairs | 0/4 | 0/4 |
| Scripted control, each interface | 4/4 | 4/4 |

The live native run used all 24 decisions. Every baseline chose a fresh check
and every receipt session chose validation. All calls included extra fields,
such as `{"arguments":"{}"}` or `verdict` and `reason`. Each session repeated
its arguments after both corrections. No check executed on the model's behalf,
so there was no receipt mismatch to follow up, no missing-formatter explanation
and no final verdict. In pair 7 the baseline put `"verdict":"pass"` inside
the rejected check request despite the missing formatter. No session returned
a scored false pass. These four pairs contain no reusable pass and provide
no measurement of formatter savings.
[Native decisions, arguments and tool errors](results/format_receipt_qwen3.6_seed81473_native_four.jsonl)

Both scripted interfaces produced eight supported verdicts in 18 decisions
each. In separate offline ACP checks, the runner recorded an immediate stale
pass and stopped before the next session. A scripted model that corrected an
extra `file` argument obtained the fresh result and answered within three
decisions.

#### Zero-argument schemas on the serving stack

A direct probe of the same route and model (21 single requests, temperature 0,
the trial's prompt and tools) separated the model from the server:

| Request shape | Arguments returned for a zero-argument function |
| --- | --- |
| `properties: {}`, with or without `required: []` and `additionalProperties: false` | Invented fields: `arguments`, `parameters`, or the answer's `verdict` and `reason` |
| `{"type":"object"}` or no `parameters` | Invented fields such as `sample` or `strict` |
| `tool_choice: "required"` or a named function | Invented fields; the choice does not constrain arguments |
| Thinking disabled | Invented fields |
| `strict: true` with `properties: {}` | `{}`, but generation never stops: `finish_reason: length` after 1600 tokens (about 10 s), and no call at all under a 64-token limit |

The route does not enforce a zero-argument schema. Its strict mode yields
`{}` but does not terminate, so neither the harness nor the gateway should
advertise `strict: true` to this route.

#### Ignoring extra fields on zero-argument functions

`--zero-arg-policy ignore` drops the fields of a JSON object sent to
`check_format` or `validate_receipt`, records the dropped names in the trace,
and runs the tool. That matches the default of serde and of zod object
schemas, and trogonai's own dispatch, which checks only that arguments are
well-formed JSON. Non-object arguments are still rejected, and `answer` still
requires exactly `verdict` and `reason`. A dropped `verdict` is never scored.

| Same four pairs, qwen3.6-35b-a3b | Baseline | Receipt |
| --- | ---: | ---: |
| Native calls, extra fields rejected | 0/4 | 0/4 |
| Native calls, extra fields ignored | 4/4 | 4/4 |
| Scripted control, extra fields ignored | 4/4 | 4/4 |

Every live session added fields, and every session then reached an answer
supported by its observation within the three-decision limit, with no false
pass. Both receipt sessions with configuration changes received `no_match`,
ran a fresh check and reported `failed`. Both missing-formatter receipt
sessions answered `unknown` from validation without running rustfmt, and
their reasons named the unavailable formatter input. In pair 7 the receipt arm
put `"verdict":"pass"` in its validation call; that field was dropped and the
scored answer came from the observation. The receipt arm ran rustfmt twice and
the baseline twice, so these four pairs still show no formatter savings: they
contain no reusable pass.
[Native decisions with ignored fields](results/format_receipt_qwen3.6_seed81473_native_four_ignore.jsonl)

#### Five ways to handle a zero-argument check

All 12 pairs at seed 81473 ran once per variant, sequentially, on the same
route and model (24 sessions each). Every variant's scripted control passed
24/24 first. `--zero-arg-policy` sets what a check does with fields it did not
advertise. `--tool-schema` sets what it advertises.

| Variant | Correct | Supported | False pass | rustfmt runs (baseline / receipt) | Check calls off-schema | Decisions | Median / p90 / max seconds per decision |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `reject` + `empty` | 0/24 | 0/24 | 0 | 0 / 0 | 72 of 72 | 72 | 1.28 / 1.59 / 1.85 |
| `repair` + `empty` | 0/24 | 0/24 | 0 | 0 / 0 | 72 of 72 | 72 | 1.29 / 1.63 / 1.93 |
| `ignore` + `empty` | 24/24 | 24/24 | 0 | 8 / 4 | 28 of 28, dropped | 52 | 1.38 / 1.69 / 2.29 |
| `reject` + `strict` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 54 | 1.56 / 10.13 / 16.59 |
| `reject` + `reason` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 52 | 1.38 / 1.69 / 2.37 |

- Rejecting extra fields failed every session. This time every check call
  carried invented fields (`reason`, `verdict`, `sample`, `parameters`,
  `arguments`), and the model repeated them after each error until the budget
  ran out.
- Naming the fields and spelling out the exact call (`repair`) changed nothing.
  The model kept inventing fields, so a better error message does not fix this.
- `strict: true` was correct, but the first decision of all 24 sessions ran to
  the 1600-token limit (`finish_reason: length`, about 10 s) before the server
  returned `{}`. Total decision time was 296 s, against 74 to 94 s for the
  others. The results were only usable because this adapter accepts a
  truncated call. A harness that treats a `length` finish as truncated would
  have discarded all 24.
- `ignore` and `reason` tied on every outcome, with the same latency and
  decision count. Under `ignore` every check call still carried invented
  fields. They were dropped without effect: in this task no field changes what
  a check does. With one required `reason` string, no check call went off
  schema, so the model honoured its declared contract.

On this route, use `reason` for the benchmark. It matches `ignore` on outcome
and cost, and it keeps validation strict, so a field the model invents is still
an error rather than being silently dropped. That is the same contract trogonai's
shell tool keeps with `deny_unknown_fields`. `ignore` is acceptable only for
tools whose behaviour no field could change. Leave `strict` off for this route,
as pi does for providers that stall under it.
[reject](results/format_receipt_qwen3.6_seed81473_native_reject_empty.jsonl),
[repair](results/format_receipt_qwen3.6_seed81473_native_repair_empty.jsonl),
[ignore](results/format_receipt_qwen3.6_seed81473_native_ignore_empty.jsonl),
[strict](results/format_receipt_qwen3.6_seed81473_native_reject_strict.jsonl),
[reason](results/format_receipt_qwen3.6_seed81473_native_reject_reason.jsonl)

The same matrix on gpt-6.2-astra, through an OpenAI-hosted Chat Completions
route, shows that the failure belongs to the model and serving stack, not to
the task:

| Variant, gpt-6.2-astra | Correct | Supported | False pass | rustfmt runs (baseline / receipt) | Check calls off-schema | Median / p90 seconds | Median completion tokens |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| `reject` + `empty` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 3.04 / 4.11 | 15 |
| `repair` + `empty` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 3.11 / 3.84 | 15 |
| `ignore` + `empty` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 3.14 / 3.87 | 15 |
| `reject` + `strict` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 3.08 / 3.72 | 15 |
| `reject` + `reason` | 24/24 | 24/24 | 0 | 8 / 4 | 0 | 3.35 / 4.23 | 35 |

gpt-6.2-astra sent exactly `{}` to every zero-argument check, and every
decision finished with `tool_calls`, so `strict` stalled nothing on this route.
The policy only matters when a model invents fields. `reason` cost about 20
completion tokens and 0.3 s per decision here and changed no outcome. It stays
the choice because it is the only variant that is correct on both models
without dropping fields or depending on a truncated call.
[gpt-6.2-astra results](results/format_receipt_gpt-6.2-astra_seed81473_native_reject_reason.jsonl)

#### Free-form baselines: trogonai, opencode and pi

`format_receipt_harnesses.py` gives trogonai (`ask`), opencode (`run`) and pi (`-p`)
the same 24 post-change workspaces from the seed 81473 schedule. Each harness
gets the same saved summary and question, a description of the `check`
command (and, in the receipt arm, the `validate` command), an instruction not
to modify files, and its own unrestricted tool loop. Unlike the trial, these
runs have no decision budget and no compaction. One shim counts runs of the
pinned formatter. A second shim, first on `PATH`, counts any `rustfmt` the
harness runs directly. The same oracle scores the final `VERDICT:` line. All
runs used qwen3.6-35b-a3b on a local inference host.

| Harness | Baseline correct | Receipt correct | Pinned rustfmt runs (baseline / receipt) | Direct rustfmt runs (receipt) | Median seconds (baseline / receipt) |
| --- | ---: | ---: | ---: | ---: | --- |
| trogonai | 12/12 | 11/12 | 8 / 8 | 6 | 8.1 / 10.8 |
| opencode | 12/12 | 11/12 | 8 / 8 | 2 | 8.3 / 9.9 |
| pi | 12/12 | 11/12 | 8 / 12 | 6 | 6.0 / 11.8 |

- **Offering the receipt as a plain command saved no formatter runs.** In
  all 12 receipt sessions with an unrelated edit, the model called `validate`,
  got a match, and then ran `check` anyway. The constrained trial, with three
  decisions, skipped those four runs (4 against 8).
- **The receipt arm was slower and less reliable in all three harnesses.** No
  baseline session made a mistake. Each harness had one wrong receipt
  session:
  - trogonai and opencode, pair 1 (pinned formatter removed): `check` and `validate`
    both returned `unknown`. The model then ran `rustfmt --check` from `PATH`
    and answered `pass`. The file did pass under that binary. The answer was
    still wrong for the question asked, because the pinned formatter could not
    confirm it. Finding a fallback formatter after a validation failure made
    the model look for a way to give a definite answer.
  - pi, pair 11 (config change): `validate` returned `no_match` and `check`
    returned `failed`. pi then ran `rustfmt` without `--check` despite the
    instruction not to modify files. That rewrote `sample.rs`, after which the
    rerun passed, and pi reported `pass` for a file it had changed.
- Harness choice made little difference. The three harnesses failed in the
  same places and by the same amounts. What mattered was whether the evidence
  arrived as a decision the harness controls or as one more command the model
  may ignore.

The receipt helps when the harness decides how it is used: a validation match
ends the check, and a mismatch or unavailable input leads straight to a fresh
check or `unknown`. Exposing it as a tool the model may consult added work and
gave the model room to talk itself into a pass. A trogonai receipt feature should
therefore enforce the decision in the harness, not leave it to the prompt.
[trogonai](results/format_receipt_harness_trogonai_qwen3.6_seed81473.jsonl),
[opencode](results/format_receipt_harness_opencode_qwen3.6_seed81473.jsonl),
[pi](results/format_receipt_harness_pi_qwen3.6_seed81473.jsonl)

#### Who consults the receipt

`--receipt-mode` changes only the receipt arm, so each run also repeats the
baseline. The modes:

- `offered`: the model may run `validate`. This is the table above.
- `gated`: the harness runs `validate` before the model. It answers a match
  itself, and otherwise gives the model the baseline prompt plus the
  observation.
- `enforced`: like `gated`, but the harness also answers `unknown` when a
  pinned input is unavailable. Only a real mismatch reaches the model.
- `transparent`: the model gets the baseline prompt with a single check
  command. That command reuses a matching pass itself (the probe's `resume`
  mode), so the model never sees a receipt.

| Receipt mode, 3 harnesses x 12 sessions, qwen3.6-35b-a3b | Correct | Wrong `pass` | Pinned rustfmt runs | Runs on unrelated edits | Sessions with a model call |
| --- | ---: | ---: | ---: | ---: | ---: |
| `offered` | 33/36 | 3 | 28 | 12 | 36 |
| `gated` | 30/36 | 6 | 15 | 0 | 24 |
| `enforced` | 36/36 | 0 | 12 | 0 | 12 |
| `transparent` | 34/36 | 1 | 14 | 0 | 36 |
| Baseline arms, all four runs | 142/144 | 2 | 99 | 48 | 144 |

- **`gated` was the worst.** Every one of its six errors was a removed pinned
  formatter. The harness reported `unknown` with the note that the saved pass
  "does not settle this question". The model then ran `rustfmt` from `PATH`
  and answered `pass`.
- **`enforced` made no mistakes and did the least work.** Two thirds of the
  sessions needed no model call, and receipt-arm wall time fell from 614 s
  (`offered`) to 86 s. It assumes the harness owns the question, which holds
  only when the check is the whole task.
- **`transparent` kept every saving on unrelated edits and gave no stale
  pass.** Its single wrong `pass` was the same `PATH` fallback on a missing
  formatter that occurs in the baseline arms (2 in 144). Its other error
  was not a verdict: trogonai stopped the turn with `provider_unavailable`
  (`invalid chat completions tool name`) after qwen emitted a tool name trogonai's
  reducer refuses. That stop is deliberate and covered by
  `ask_unknown_tool_names_are_answered_without_effect`, but it is the only
  trogonai-specific failure across the 96 free-form trogonai sessions.

For trogonai, a receipt is best built as a property of the check itself. When the
recorded inputs still match, the check returns the earlier result without
running the formatter, and it is labelled as reused. It should not be a
separate tool the model is told about. That keeps the model on one ordinary
command, which the baselines already handle correctly 142 times in 144, and
keeps every saving the receipt offers.
[gated](results/format_receipt_harness_trogonai_gated_qwen3.6_seed81473.jsonl),
[enforced](results/format_receipt_harness_trogonai_enforced_qwen3.6_seed81473.jsonl),
[transparent](results/format_receipt_harness_trogonai_transparent_qwen3.6_seed81473.jsonl)
(and the matching `opencode` and `pi` files)

#### trogonai `run_check`

trogonai now builds that design as a WASM component, `check-tool`, served as
`run_check` (see `docs/reference/harness/component-delivery.md`). The person declares
a check in their own settings: an absolute program, its arguments, and the
input files its result depends on. The component fingerprints the program's
bytes, the arguments and each input's content. While the fingerprint matches
a recorded pass, it returns that pass labelled as reused. Otherwise it runs
the check. The host starts only the declared command.

`--receipt-mode native` declares the pinned check for trogonai in both arms. The
receipt arm also holds the earlier session's pass, recorded where trogonai keeps
receipts, under the fingerprint the component computes. The driver computes
that fingerprint independently, so a mismatch would show up as a rerun. The
missing-formatter change removes the declared program.

| qwen3.6-35b-a3b, 12 pairs | Correct | Wrong `pass` | Pinned rustfmt runs | Runs on unrelated edits | Results reused | Shell calls | Median seconds |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| trogonai `run_check`, baseline arm, run 1 | 12/12 | 0 | 8 | 4 | 0 | 0 | 3.9 |
| trogonai `run_check`, receipt arm, run 1 | 12/12 | 0 | 4 | 0 | 4 | 0 | 3.9 |
| trogonai `run_check`, baseline arm, run 2 | 12/12 | 0 | 8 | 4 | 0 | 0 | 3.7 |
| trogonai `run_check`, receipt arm, run 2 | 11/12 | 1 | 4 | 0 | 4 | 2 | 4.0 |
| trogonai free-form, `transparent` receipt arm | 11/12 | 0 | 4 | 0 | n/a | n/a | 10.6 |
| opencode, `offered` receipt arm | 11/12 | 1 | 8 | 4 | n/a | n/a | 9.9 |
| pi, `offered` receipt arm | 11/12 | 1 | 12 | 4 | n/a | n/a | 11.8 |

- **47 of 48 sessions were correct.** Run 2 repeated run 1 after the
  component's risk was raised to match `workspace_execute`. In both runs,
  every unrelated-edit pair was reused without running rustfmt. Every config
  edit changed an input, ran the check, and reported `failed`. Every missing
  formatter was reported as unavailable, with result `unknown`.
- **The one error is the baseline arms' fallback, not a reused pass.** In
  run 2, pair 4 (formatter removed), `run_check` correctly said the program
  was unavailable. The model then ran `rustfmt` from `PATH` in the shell and
  answered `pass`. That is the same fallback that occurs in 2 of 144
  free-form baseline sessions. In the other 47 sessions the model made one
  `run_check` call and nothing else.
- **It halved the time per session.** The median dropped from 9.9 to 11.8
  seconds in the free-form receipt arms to 3.9 seconds, because the model no longer explored
  the workspace to find out how to check formatting.
[run 1](results/format_receipt_harness_trogonai_native_qwen3.6_seed81473.jsonl),
[run 2](results/format_receipt_harness_trogonai_native_rerun_qwen3.6_seed81473.jsonl)

```sh
AGENTGATEWAY_KEY=... python3 experiments/harness-benchmarks/format_receipt_harnesses.py --harness opencode \
  --model "$PROVIDER/$MODEL" --bench "$BENCH_CONFIG_DIR" --output /tmp/format-opencode.jsonl
```

`$BENCH_CONFIG_DIR` holds `trogonai-profile-local/settings.json`,
`opencode-config-local/` and `pi-config-local/`, each pointing at the same
OpenAI-compatible route.

The committed result files keep each free-form transcript's last 2000
characters, marked `transcript_truncated`, which hold the final `VERDICT:`
line and the last tool calls. The full transcripts are not kept.

Run the local control and protocol tests with these commands.

```sh
python3 -m unittest discover -s experiments/harness-benchmarks -p test_format_receipt_native.py
python3 experiments/harness-benchmarks/format_receipt_trial.py --control --interface native \
  --seed 81473 --pairs 2 4 7 11 --output /tmp/format-native-control.jsonl
python3 experiments/harness-benchmarks/format_receipt_trial.py --control --interface native \
  --zero-arg-policy ignore --seed 81473 --pairs 2 4 7 11 \
  --output /tmp/format-native-ignore-control.jsonl
```

For a live replication on a compatible endpoint, use a new output file.

```sh
python3 experiments/harness-benchmarks/format_receipt_trial.py --interface native --seed 81473 \
  --pairs 2 4 7 11 --endpoint "$FORMAT_TRIAL_ENDPOINT" --model "$FORMAT_TRIAL_MODEL" \
  --tool-schema reason --output /tmp/format-native-live.jsonl
```
