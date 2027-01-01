# One configuration change through four WASM agents

This report covers the original composition build. The
[configuration trial](plan-results.md) repeats the suite with typed
settings and adds a fifth agent from an external file.

The [trial](README.md) asks each agent to preserve the comment in
`app.conf`, change `port=3000` to `port=8080`, turn off debugging and
verify both lines. The next turn asks what changed after reopening the
session with write access revoked.

## Controlled result

On 2026-12-19 all 60 trials met their individual expectations. They cover
24 scenarios across 90 fresh Wasmtime processes. Thirty successful edits
each produced one file change, two added and two removed lines. All 30
reopens were read-only. The other 30 trials include expected refusals
and diagnostic probes. Each scenario produced identical guest records
across repeats after excluding elapsed time and comparing JSON objects
without key order. The two additional incomplete links both failed before
the guest could run.

**Composability passed for this task.** Mixed used the same turn loop
and artifact as the other three. Its file edit replaced both blocks, its
Bash result added the FreeHand footer and its completion gate checked
the final bytes. The 22-byte verification output became 36 bytes of
model text. With Pi Bash the same output remained 22 bytes. Long-output
probes preserved a separate 60,030-byte capture.

**Denial and completion are different outcomes.** Revoking mutation
prevented all four agents from changing the file. Pi and FreeHand still
ended their turns as completed when the script claimed success. The
TrogonAI and mixed contracts rejected that claim. Those two also restored
one spent claim from storage, then recorded a second after the read-only
answer. The attempt budget limits retries after failure.

## How to read the evidence

The first provider request exposes the tool list and guidance placement.
The second shows the read result. The third carries the edit result.
The fourth carries verification output. The separate permission review
does not advance that sequence. Each fresh instance receives the same
linked component and an opaque checkpoint.

| Observation | TrogonAI workspace | Pi | FreeHand | Mixed |
| --- | --- | --- | --- | --- |
| Tools on the first request | `shell` | `read`, `bash`, `edit`, `write` | `bash` | Pi's four tools |
| Guidance marker first appears in | System | System | First user message | System |
| First action | `shell` runs `cat` | `read` | `bash` runs `cat` | `read` |
| Second action | Two substitutions via `sed -i` | One batch edit | Two substitutions via `sed -i` | One batch edit |
| Verification tool | Workspace shell | Pi Bash | FreeHand Bash | FreeHand Bash |
| Completion check | Exact workspace | Off | Off | Exact workspace |
| Tools after revocation | `shell` | `read`, `bash` | `bash` | `read`, `bash` |

The [composition](src/compose.rs) selects bounded TrogonAI workspace
settings, including the built-in definition, browser tool registry and a
64-step limit. Pi and mixed use Pi's unbounded step policy. FreeHand uses
its 1,000-step limit. Every guest still has a fuel limit. These short
trials do not exercise the step ceilings. All use automatic permissions,
workspace-only guidance discovery and a fixed offline provider. The
TrogonAI column describes a controlled browser workspace. The full
product launch and stock CLI defaults remain unmeasured.

## Where the traces diverge

| Shared path | Choice and expected effect | First observation |
| --- | --- | --- |
| [Tool registration](src/compose.rs) | Select Pi or FreeHand Bash while keeping the file tools | The first request requires only `command` for Pi. FreeHand also requires `description`. A validation probe with `timeout_s=0` passes Pi's decoder and fails FreeHand's. |
| [Command admission](src/shell.rs) | Keep the same verification target and change rendering | Both presentations ask for the same root-fixed clean command. The two exact-line checks return the same bytes. Only FreeHand adds `[exit 0, 0.0s]` to the model result. |
| [Output shaping](src/verify.rs) | Select a tail cut or a two-ended cut | Request two retains the last marker with Pi and both ends with FreeHand. Both omit the middle marker. The separate raw replay contains all three. |
| [Style session](../../../rsworkspace/crates/harness/trogonai-harness-style/src/style_session.rs) | Change only guidance placement | The marker moves from system to user on request one. It appears once on reopen. |
| [Transcript hook](src/lib.rs) | Change only the validity of the edit after the read | Request two includes the adoption marker or the previous history with a rejection notice. Accepted content survives reopening. Neither case repeats the read. |
| [Permission policy](src/compose.rs) | Reject an offered edit or revoke mutation before launch | The former records a denied call. The latter hides mutating file tools and the attempted shell substitution fails. Both leave the original bytes intact. |
| [Completion gate](src/runtime.rs) | Replay the identical premature claim | The unchecked turn completes. With the checker enabled, the claim fails because the workspace is unchanged. |
| [History](src/lib.rs) | Ask Pi to compact two turns | Request three asks for a summary. Request four includes the summary and recent note, with the old note removed. This is explicit compaction. Automatic window pressure remains unmeasured. |
| [Plan admission](src/plan.rs) | Change the linked digest or the settings contract, or remove tools | Admission or registry validation refuses each before provider work. Removing either WIT implementation independently prevents instantiation. |

## Limits

**Upstream comparison has a separate test.** The composition task uses
its own scripted provider. The [WASM protocol replay](replay-results.md)
compares the style-specific Responses requests and observed effects against
recordings of FreeHand and Pi. The two experiments have different workloads
and denominators.

**Interoperability is local.** [Protobuf events](src/events.rs) are
projections of observed serial ACP calls, with replay bytes beside the
model text. The checker validates a closed registration and a text
checkpoint. Platform admission, independently deployed providers, general
Bash programs, crashes during a tool call and concurrent recovery are
outside this result.

## Run identity

The [driver](run.py) ran 14 pairs in both orders, plus two repeats each
of the explicit compaction and FreeHand long-output probes. Concurrency
was one. Wasmtime 46.0.1 used 800 million fuel units per invocation,
an 8 MiB WASM stack and its compiler cache. Elapsed time ranged from
0.44 to 56.31 seconds, including compilation and process startup, with
a median of 0.52 seconds. Other builds shared the machine, so these times
do not support a performance comparison.

| Input | Revision or SHA-256 |
| --- | --- |
| Base | `605b4948b75be1b67bbc7c595e676ac02bee673c` |
| Local source changes | `17dbee0d35432a8f0850493bc073663a8e3142f9c26b2a6bac6e43fc00900d0c` |
| `linked.wasm` | `c239b28412d20892f8efed3913b2a0901cf5989f1cae02aef627e4a78b36076e` |
| `composition_trial.component.wasm` | `2ea5924485ad9e89c798c11a641599cd407dfd2b38bd505e5c6d0090742c32ca` |
| `trial_provider.component.wasm` | `717b230759d8ed190399670f6ca29a797d6c619a14917e3e502d409dfddf8f4e` |
| `composition_utility.component.wasm` | `7f24570eda98508abcc22b838b01c750ee786a7e0231a1700ba4122165e5b542` |
| Private JSON Lines capture | `713a32bb64823c4d6a347c2cb0df3198baf2b6ea025130c4d843b0b0796b7199` |

The trial component imported only `trogon:trial/provider@0.1.0` and
`trogon:trial/utility@0.1.0`. Each implementation had no imports. Linking
the inspected components reproduced the loaded bytes. The resulting
world exported only `run(input: string) -> string` and imported nothing.

## Superseded attempts

Initial development runs exposed a guest path check that rejected absolute
paths, a Bash binding that still required a host process, a missing browser
shell authorization binding and permission reviews that consumed task
steps. Other probes caught missing generated event bindings, an assertion
that wrongly expected write tools after revocation, an incorrect transcript
diagnostic and a compaction assertion that excluded recent history from
the summary request. Earlier successful reopen probes resupplied the
contract. They do not establish recovery of spent claims.
