# Invoice reconciliation pilot

The pilot runs the native `trogonai-agent ask` command with a disposable profile and workspace. A read-only MCP ledger supplies three integer amounts per invoice. An installed skill states the tolerance. The agent writes a JSON array of exception IDs. A task contract asks the WebAssembly checker to compare that file with an independently authored answer key. The checker rejects missing, extra and duplicate IDs and accepts any ordering.

The [closed-batch verification and recovery experiment](batch-evidence.md) tests what the host can verify when it has an approved source snapshot and no precomputed answer.

The [worked integration](read-verdict.md) generates a task contract from an independently approved export and tests giving Qwen a single instruction when it rereads the invoices.

## Results on November 28, 2026

Qwen `qwen3.6-35b-a3b` on a local inference host ran 14 live trials. All 11 scripted controls also met their expected outcomes. Every scored run used the same binary. An earlier calibration found a denied report write. An interim batch encountered a gateway 503. The scored matrix was run afresh after correcting the fixture and preserving upstream status codes for normal retries.

| Complete-data live trials | Exact reports | Backend reads | All tool calls | Provider requests |
| --- | ---: | ---: | ---: | ---: |
| Generic GET request | 4/4 | 4 | 22 | 22 |
| Typed invoice list | 4/4 | 4 | 22 | 21 |

* **Completeness mattered more than tool shape here.** Both interfaces returned a plausible empty exception list after three of five rows were omitted. Both contracts failed. In a separate live pair, the unchecked run exited 0 with `[]`. The checked run wrote the same `[]` and exited 7. Each read returned a success response. Checking caught the missing business outcome after the read.
* **The loaded instructions identified a behavior change.** On the same five rows, changing only the skill tolerance from 10 to 11 cents changed Qwen’s report from `["N03","N04","N05"]` to `["N04"]`. The skill-content digest changed. The catalog location, CLI binary, permission policy, offered schemas and contract digests stayed equal in the pair. The unchanged contract rejected the second report. The checker command was visible to the model in both runs.
* **A credential and a requested scope answered different questions.** In the scripted cases, the unentitled identity saw no ledger tool. A north-only credential returned no south rows. A two-book credential returned both south rows during a north-only task. The requested-book check then refused the same request before returning any rows. The contract caught the wrong report in both cases. Only the adapter scope check prevented the authorized-but-unrequested read.

The two invoice books contain seven synthetic lines in total. Repetitions reuse those books and the same model. The results establish the observed outcomes on this fixture. The ledger serves a simulated GET route over real MCP stdio. OAuth, production HTTP egress, and model-based intent extraction are outside the experiment. The partial-data check has an independent answer key. A production reconciliation would need an independent source of completeness, such as a closed-batch record count or control total.

The [trial records](results.jsonl) retain each report, backend receipt, process exit, call counts and digests. Temporary skill locations are rendered relative to the trial workspace. The live comparison and its additional controls are separate batches.

## Reproduce

From the checkout root, build the CLI, file tools and checker. The driver uses Python 3.9 or newer and the standard library.

```sh
mise run harness:components
cargo build --manifest-path rsworkspace/Cargo.toml -p trogonai-harness-cli --bin trogonai-agent
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py
```

The default run exercises eleven deterministic cases. A scripted Chat Completions provider consumes the real skill and tool responses. It uses the same dispatcher, MCP server, report writer and contract checker as the live run. The headless profile denies tools by default and allows skill loading, discovery, selection, the chosen ledger tool and workspace file writes. The contract protects the skill tree, and the answer key lives outside the disposable workspace. The fixture credentials are synthetic. Each admits one book, both books, or no tool. The optional requested-book check is enforced in the ledger adapter with a scope supplied by the driver.

To run a live comparison, supply a harness settings file selecting an HTTPS Chat Completions provider and set its configured bearer environment variable if required. The loopback relay records the model-visible calls and keeps the upstream credential out of the CLI environment. Each output line is a JSON trial record.

```sh
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b --repeats 2
python3 -B experiments/harness-benchmarks/invoice-pilot/run.py --profile "$HARNESS_PROVIDER_SETTINGS" --model qwen3.6-35b-a3b --live-controls
```

The first command alternates tool order across books and repetitions, then runs a successful partial read against each interface. The second holds the model and generic tool fixed for two further comparisons. One edits the loaded skill from 10 to 11 cents with the original contract in force. The other withholds three rows and toggles the contract. Each trial starts a fresh CLI process and clears the previous report. One completion claim is allowed so the exit code captures the first submitted answer.

The driver fingerprints the CLI binary, ordered permission rules, contract document, set of tool schemas actually sent, and the skill-content block delivered to the provider. The skill digest covers its model-visible markup. The run record is an experimental observer. It does not change the harness session or wire formats.

## Research behind the cases

* Salapa proposes one generic request tool per credential-scoped backend, shared deployment governance and reviewable instructions. The two ledger interfaces exercise that proposal over identical rows and host-side grants. [Harness Paradigm for Knowledge Work, August 2026](https://arxiv.org/abs/2608.20622)
* IntentFlow distinguishes an accessible target from the target the user requested. The auditor case deliberately requests a second book its credential can read, then repeats with a trusted requested-book check. This isolates enforcement given a known scope. Inferring that scope from conversation is a separate question. [IntentFlow, November 2026](https://arxiv.org/abs/2611.30745)
* RetryRealistic reports confident errors after successful partial tool responses. The ledger fault returns two valid invoices and a success status. The independent answer key still covers the complete book. [RetryRealistic, November 2026](https://arxiv.org/abs/2611.28341)
* ShellBench reports small harness differences on its everyday-task workload. The comparison here fixes the model, data, skill and checker and alternates interface order. The sample supports a decision about this fixture only. [ShellBench, November 2026](https://arxiv.org/abs/2611.32946)
