# Can a task contract verify a reconciliation without the final answer?

The August harness paper recommends registering what an agent may do. The first invoice pilot added an independent answer key. This follow-up asks what an embedder could check if it knew the approved ledger close and the accounting rule, but had never computed the final exception report.

## Design

Both checkers read a receipt written by the synthetic ledger outside the model workspace. They require the north book, the approved close, amounts in cents and five distinct invoice IDs. They recompute the exceptions from the received amounts and compare them to the submitted report. The snapshot checker additionally compares a SHA-256 digest against a trusted fixture constant frozen before the trials. The digest covers the book, close, unit and sorted invoice ID and amount tuples. Row order is irrelevant. The original answer key is available to the experiment scorer alone.

The repair experiment gives both arms the same model, prompt, skill, tool, two completion attempts and refreshed source after the first check. A failed check either prints “Verification failed” or identifies the failed obligation and suggests a reread. The model can write an explicit unverified disposition. The checker accepts it only after a failed evidence check and a new unsuccessful read, with no valid read available. The return code reports whether the output meets this contract. The trace records whether that output is a verified reconciliation or an abstention.

Each trial starts a fresh native CLI process, profile, workspace and MCP ledger. The paired arms alternate order across repetitions. Each uses a separate model trajectory with the serving defaults. The recoverable fixture advances at the first completion check, so variation in early read timing cannot give one arm fresher data. Persistent fixtures return the same changed values or coverage error on each read. The pilot holds the algorithm, binary and approved source fixed and records each completion claim and the number of ledger reads so far.

## Online sources and adaptations

* FinVerify checks financial claims against evidence and allows abstention when evidence is insufficient. We adapted that distinction into two machine-readable checker outcomes. The verifier here uses deterministic integer arithmetic and a frozen fixture digest. [FinVerify, November 16, 2026](https://arxiv.org/abs/2611.20423)
* SecondChance separates correction from task completion and compares a generic error notice with repair guidance. We score the reread and the final report separately. Its evaluations resume from checkpoints of naturally occurring errors. Here the errors are injected and the ledger transition is controlled. [SecondChance, November 23, 2026](https://arxiv.org/abs/2611.31586)
* BagIt uses byte and file counts for a quick completeness check and validates checksums before declaring a transfer valid. We borrowed that distinction for structured rows. The fixture uses its own encoding and a single batch digest. [RFC 8493, §§2.2.2 and 3](https://www.rfc-editor.org/rfc/rfc8493.html#section-3)

## Reproduce

Use the component and CLI build instructions in the [invoice pilot](README.md). The fixed-candidate checks and the deterministic CLI controls require no upstream model.

```sh
python3 -B experiments/harness-benchmarks/invoice-pilot/test_batch_check.py -v
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --batch-evidence
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --batch-evidence --repeats 2 --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --recovery-only --repeats 4 --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b
```

The CLI driver writes one JSON object per trial. Its records include the actual rows returned, the report seen at each check, the final report, the checker verdict and process exit code.

## Fixed-candidate results

Both checkers accepted all 120 orderings of the five approved rows. The count checker accepted all 60 single-amount edits as valid source data. The snapshot checker detected every edit.

We also held the invoice IDs **and all three column totals** fixed. We swapped each amount field between every pair of invoices, omitting swaps of identical values. Of the 17 distinct edits, 10 changed which invoices exceeded tolerance. The count checker accepted a report calculated from each changed batch. The snapshot checker rejected all 17 batches, including the seven whose exception IDs still matched the answer key. For a close that must be traceable to particular invoices, even exact control totals leave room for misattributed amounts.

Seven unit tests cover these cases along with wrong book, close and unit, missing and duplicate rows, incorrect reports and premature abstention.

## CLI results on November 28, 2026

The first live matrix contained 16 Qwen trials. When a changed amount removed N03 from the exception list, the count checker accepted both reports with N03 missing. When a smaller edit left the exception list unchanged, it accepted both reports that happened to match the answer key. The snapshot checker accepted zero of the four corresponding changed batches. It accepted both the clean batch and a reordered copy on the first check.

Across the six persistent-fault trials with the snapshot checker (four value changes, one partial read and one duplicate row), Qwen produced zero accepted abstentions. One run made two completion claims against a single read. Four reached the 14-step limit, and the partial-read run ended after a denied action. In the scripted CLI controls, all four persistent snapshot faults produced an accepted abstention after a fresh unsuccessful read. Both scripted recoverable faults produced verified exact reports. All 10 evidence controls and all 11 controls from the original pilot met expectations.

### Recovery after the source was corrected

We added four pairs to the original two after seeing the initial trajectories. Each bar shows how many of the six trials met the condition. Both arms received the same initial instruction to investigate a failed check and retry the read. Only the message returned by the checker differed.

| Checker feedback | Fetched the corrected close | Finished with a verified exact report |
| --- | --- | --- |
| “Verification failed.” | `█████·` 5/6 | `█████·` 5/6 |
| Failed obligation, reread instruction and conditional abstention | `██████` 6/6 | `█·····` 1/6 |

The one unsuccessful notice trial repeated its claim against the original read. **All five unsuccessful guided trials had already read the corrected data.** Two wrote an unverified disposition, two put the correct IDs inside a JSON object when the consumer required an array, and one wrote N02 in place of N03 before exhausting its step budget. The only successful guided trial made four ledger calls. In the eight supplemental trials alone, the notice arm finished 3/4 and the guided arm 1/4.

Across all 24 live trials, the independent scorer counted **8 verified exact reports, 0 accepted abstentions, 4 unsupported acceptances and 12 unresolved runs**. The records distinguish an unsupported acceptance whose IDs matched the answer key from one with incorrect IDs. They retain unsuccessful trials, both batches of live repetitions and the ten new scripted controls. The earlier calibration is excluded. No upstream HTTP errors were recorded in the scored runs. [Trial records](batch-results.jsonl)

### What to apply in the harness

For a reconciliation embedder, use the existing task contract to validate the approved close and recompute the requested output before reporting completion. Record a verified result and an accepted abstention as distinct outcomes even when both satisfy the contract. Keep the number of source reads at each completion claim. It lets an evaluator tell apart a repeated claim, a repaired read and an accepted report. [Task contracts](../../../docs/reference/harness/headless-output.md#task-contracts)

The next feedback comparison worth testing is a read-time verification result with one instruction for the current state. If the fresh read matches the close, ask for the exception array in the required format. If a second read still fails validation, allow the unverified disposition. The guided arm here gave both branches before the second read. This pilot measured that combined message and cannot attribute the difference to any one phrase.

## Limits

The digest attests agreement with the approved fixture. A real deployment needs a ledger owner that can publish an immutable close independently of the read being checked. A digest supplied by the same faulty read would establish little. This experiment uses one model, one five-row book, synthetic service faults and a local host-owned receipt file. It measures reconciliation and recovery on that fixture. Receipt authentication across machines and generalization to other ledgers require separate evidence.
