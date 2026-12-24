# Can a failing test help the agent finish a Rust repair?

This experiment applies the invoice pilot's feedback pattern to code. It copies the Gregorian month-length function used by the harness session timestamps into a disposable `calendar.rs`. One injected change treats 1900 as a leap year. Another makes September 31 days long. The production date function supplies the starting implementation. Python's standard-library calendar supplies the expected answers. [Source function](../../../rsworkspace/crates/harness/trogonai-harness-acp/src/sessions.rs)

## Results

| Feedback | Final file passed all 4,800 months | CLI finished with a verified repair |
| --- | ---: | ---: |
| Generic failure notice | 1/4 | 0/4 |
| Failing input, expected value and edit instruction | 2/4 | 1/4 |

The one completed repair fixed September. Two other runs, one in each arm, left a correct leap-year implementation on disk but reached the ten-step limit before submitting it for a second check. Counting only successful exits would miss those edits. Counting correct files alone would overstate the number of completed runs. No incorrect file received a successful exit. All four scripted repairs passed both checks. The eight Qwen trials cover one function and two seeded defects, with two repetitions of each feedback condition per defect. They offer limited evidence for a general feedback policy. [Final source and check records](results.jsonl)

## Use the contract

From the checkout root, generate the contract outside the editable workspace. The command below assumes `$workspace/calendar.rs` already contains the candidate function with signature `pub const fn days_in_month(year: u32, month: u32) -> u32`.

```sh
contract="$(mktemp)"
python3 -B experiments/harness-benchmarks/calendar-repair/verify.py --rustc "$(rustup which rustc)" --print-contract > "$contract"
(cd "$workspace" && trogonai-agent ask --json --contract "$contract" -- \
  'Repair the Gregorian month lengths in calendar.rs. Preserve the signature.')
```

The generated contract opts into final verification at the step limit. With `ask --json`, exit 6 includes the verdict from checking the file left on disk. The generated contract checks the twelve sample dates first so it can name a failing example. Before accepting the file it also requires the full 400-year cycle to pass. A patch limited to the disclosed year 1900 passes the sample dates and fails this final check. In the paired experiment, the cycle was reserved for independent scoring.

We also ran this generated contract through two ordinary Qwen prompts on a local inference host, with no scripted opening response. Both final files passed the full cycle. The leap-year repair finished with exit 0. The September repair reached the ten-step limit with exit 6 after writing a correct file. These are separate workflow checks and are excluded from the paired comparison. [Ordinary run records](ordinary-results.jsonl)

With a four-step budget and final verification enabled, both runs reached exit 6. The leap-year file passed. The September file still returned 31 days and failed. Each run made four provider requests. Recompiling the saved files against all 4,800 months reproduced both verdicts. [Step-limit run records](step-limit-results.jsonl)

## Experimental design

Both arms start with the same prompt, defective source, file tools, ten-step budget and two permitted completion claims. A fixed first assistant response submits the defective code to the **real CLI contract checker**. Qwen takes over at the resulting failure, with one completion claim left. This measures recovery from a known error. It does not measure how often Qwen would introduce the error itself.

The generic message says “Calendar verification failed.” The other names the file to edit, a failing year and month, its expected value, and asks for a general fix. The checker evaluates twelve cases in the Rust compiler. After the CLI exits, the scorer independently checks the final source against all 4,800 months from 2000 through 2399, including February in three non-leap century years. Rust constant evaluation exercises the submitted function without executing a native binary.

A **verified repair** requires a successful CLI exit, a passing completion check on the final file, and a full-cycle pass. An **unsupported acceptance** is a successful CLI exit whose final file fails the independent cycle. An **unresolved** run may still have written correct code. The saved source lets a reviewer check that separately.

This distinction follows recent work on coding-agent feedback. *Fixed or Deleted?* counts a repair only when the code compiles and the feature remains. *SecondChance* distinguishes correcting an error from completing the task after the correction. Here, preserving the function signature and checking the whole calendar cycle catch changes that only silence a single failing case. [Fixed or Deleted?](https://arxiv.org/abs/2611.29162) · [SecondChance](https://arxiv.org/abs/2611.31586)

## Reproduce

Use the same native CLI and file-tool components as the [invoice pilot](../invoice-pilot/README.md#reproduce). The checker also requires the Rust compiler and its `wasm32-unknown-unknown` standard library. Pass the actual compiler path so the checker works in a disposable home directory.

```sh
compiler="$(rustup which rustc)"
python3 -B experiments/harness-benchmarks/calendar-repair/experiment.py --rustc "$compiler"
python3 -B experiments/harness-benchmarks/calendar-repair/experiment.py --rustc "$compiler" \
  --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b --repeats 2
python3 -B experiments/harness-benchmarks/calendar-repair/validate.py --rustc "$compiler" \
  experiments/harness-benchmarks/calendar-repair/results.jsonl benchmarks/calendar-repair/ordinary-results.jsonl \
  experiments/harness-benchmarks/calendar-repair/step-limit-results.jsonl
```

The first command uses a scripted repair through the native dispatcher for each fault and feedback condition. The second alternates arm order by fault and repetition. Each run uses a fresh workspace, a fresh profile and the same model settings. A loopback provider supplies the identical first completion claim and relays the subsequent model requests. Only the relay receives the provider credential. The validation command also tries a syntax error and a patch that fixes 1900 alone. That patch passes the twelve-case gate and fails the full cycle.
