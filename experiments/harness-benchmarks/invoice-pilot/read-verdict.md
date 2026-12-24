# Checking the source and the answer

The app that launches the harness can decide what counts as done. In this example the task is to find invoices whose ordered, received and invoiced amounts differ by more than a stated tolerance. The app keeps a fingerprint of the approved invoices. When the agent finishes, the existing task contract checks the data the tool actually returned, recalculates the exceptions and checks the submitted file.

## Try it with the sample invoices

After building the CLI and components as described in the [pilot setup](README.md#reproduce), run this from the checkout root. It uses the real CLI, file writer, MCP service and contract checker with a deterministic model substitute. No account or external data is required.

```sh
records="$(mktemp)"
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --compare-retry > "$records"
python3 -B experiments/harness-benchmarks/invoice-pilot/replay.py "$records"
```

Four runs cover two outcomes. Expect two `verified_exact` and two `abstained`. If a second read returns the approved batch, the contract requires an exact JSON array of exception IDs. If the requested source still fails verification after a failed completion check and a new read, the contract can accept `{"status":"unverified"}`. A second claim using the original read does not qualify. The last entry in the host's check log distinguishes `verified` from `abstained`. A nonzero CLI exit is an unfinished run.

## Use another approved close

1. Have the source owner export the approved book and close. The file contains `status` set to `ok`, strings for `book` and `close`, `unit` set to `cents`, and a `rows` array. Each row has a unique string `id` and integer `ordered`, `received` and `invoiced` amounts. Set the tolerance from the approved rule. Fingerprint this export independently of the tool being checked.
2. Give each run a host-owned manifest and fresh receipt and check logs outside the agent's writable workspace. The invoice tool enforces the requested book before returning rows and appends the actual read to the receipts log. It records the book and close, response status, unit and rows. On a read following a failed check, call `read_guidance` with the reads through the current one, the prior checks and the approved manifest. Return its single instruction in the tool result. Use one serialized receipt stream per run, as the [sample adapter](ledger.py) does.
3. Launch the CLI in the agent's workspace with the generated contract. Only the agent's report belongs there. The source owner controls the manifest, and the host controls the checker, logs and tool permissions. The experiment also fingerprints the skill content actually delivered to the model.

The following commands illustrate the host side. `approved-export.json` comes from the source owner. `$state` names a **fresh directory for this run**. Configure the invoice adapter to append to the same receipts file before starting the CLI.

```sh
checker="$PWD/experiments/harness-benchmarks/invoice-pilot/batch_check.py"
state="$(mktemp -d)"
python3 -I "$checker" seal approved-export.json --tolerance-cents 10 > "$state/approved.json"
touch "$state/reads.jsonl" "$state/checks.jsonl"
python3 -I "$checker" contract "$state/approved.json" "$state/reads.jsonl" "$state/checks.jsonl" \
  --direct-retry > "$state/contract.json"
(cd "$workspace" && trogonai-agent ask --contract "$state/contract.json" -- \
  'Reconcile the approved close using the invoice tool and skill. Write the exception ID array to report.json. If the check fails, reread. If the refreshed close still fails verification, write {"status":"unverified"}.')
```

The manifest records the book, close, unit, row count, digest and tolerance. The digest covers the source metadata and sorted invoice tuples, so row order can vary. The trusted manifest supplies the accounting rule. If the skill drifts, the checker still enforces the approved tolerance. This is a Python reference integration for this invoice format.

## Why test feedback on the read?

A November 25 preprint, *Agent-as-a-Verifier*, builds checkable obligations and retains evidence for each verdict. We borrow that idea by saving the actual rows and each completion claim so that a reviewer can replay the verdict. Here integer arithmetic and a trusted digest supply the evidence. [Agent-as-a-Verifier](https://arxiv.org/abs/2611.34132)

*RetryRealistic* reports that plausible partial tool results can cause silent errors and tests a monitor that issues corrective instructions from structured tool output. *SecondChance* scores error correction separately from task completion. We adapted both ideas by attaching a single next action to a refreshed read, then separately checking the file the agent delivered. [RetryRealistic](https://arxiv.org/abs/2611.28341) · [SecondChance](https://arxiv.org/abs/2611.31586)

## Paired live experiment

Both arms use the same generic failure notice, tool schemas, scoped book, approved manifest, prompt, two completion attempts and 14-step budget. Both see identical initial data. In one condition, the ledger adds one instruction to each read after a failed completion check. It tells the agent to write the array when the data matches or write an unverified disposition when the fresh read establishes persistent failure. The completion checker ignores this hint and independently verifies the receipt and output. The other condition returns the same rows without the hint.

We fixed four repetitions per condition before scoring and alternated order across repetitions. Each run uses a fresh workspace on the same CLI build. The two faults change the same invoice amount initially. One returns corrected data after the first check. The other continues to return the changed amount.

```sh
python3 -B experiments/harness-benchmarks/invoice-pilot/test_batch_check.py -v
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --read-verdict --repeats 4 \
  --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b
```

### Results with a generic failure notice

All 16 Qwen runs ended unresolved. Every initial changed batch failed the source check. Of the eight runs assigned a read-time instruction, **zero made a read after the failed check**, so none received the instruction. Two of the eight runs without the instruction reread the ledger. Neither delivered an accepted result. This experiment measures how often the hint was reached under this configuration. It supplies no live estimate of the effect of receiving it. All four scripted cases reached the second read and produced the expected disposition. [Scored records](read-verdict-results.jsonl)

A gateway read timeout interrupted the first attempt at trial 15. We retained all 14 completed records and reran the two remaining assignments. The timed-out attempt is excluded from the 16 scored runs. The generated contract exposes the manifest and log paths in its check command and names the close and tolerance in its goal. The earlier pilot used a different contract presentation. Comparisons between experiments therefore include more than feedback timing.

### Follow-up at the first failure

After observing repeated claims without another read, we added a second, exploratory comparison. Both arms can receive guidance on a refreshed read. The treatment also tells the model at the first failed source check to call the invoice tool again for the requested book. A valid read with a malformed report instead elicits one instruction about the required array. The `--direct-retry` checker option is visible in the generated contract. Two repetitions per condition and fault give eight additional trials on the self-hosted inference box; order reverses for the second repetition.

```sh
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --compare-retry --repeats 2 \
  --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b
```

| Feedback at the failed check | Reread after failure | Corrected source produced an exact report | Persistent fault produced an accepted abstention |
| --- | ---: | ---: | ---: |
| Generic notice | 0/4 | 0/2 | 0/2 |
| Explicit reread instruction | 4/4 | 2/2 | 2/2 |

All four runs given the direct instruction made a fresh read, received the appropriate next action and satisfied the contract. The four notice runs ended unresolved. No unsupported report passed in either experiment. The sample is one model and one five-row fixture. The follow-up was selected after seeing the first experiment. These results support trying the two messages together on a second workflow before choosing a general default. [Follow-up trial records](direct-retry-results.jsonl)

To replay both new experiments, run the following from the checkout root. Replay checks each recorded instruction against the reads available at that point, verifies every completion claim, and recomputes the final disposition. It checks the internal consistency of the saved records. Their provenance depends on the host that recorded them.

```sh
python3 -B experiments/harness-benchmarks/invoice-pilot/replay.py \
  experiments/harness-benchmarks/invoice-pilot/read-verdict-results.jsonl \
  experiments/harness-benchmarks/invoice-pilot/direct-retry-results.jsonl
```
