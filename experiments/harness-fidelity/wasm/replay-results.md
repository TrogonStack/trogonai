# FreeHand and Pi requests from the WASM harness

This report covers the original replay build. The
[configuration trial](plan-results.md) repeats the inventory through
the same plan admission code as the edit and restart.

**All 51 controlled scenarios matched on all four repeats.** TrogonAI ran
the Pi and FreeHand styles in WASM. Its requests, final answers, workspace
files, recorded recovery files and completion checks agreed with the
archived upstream runs. The test covers the selected scripts with paired
host inputs. The [independent launch results](extended-results.md)
measure fresh WASM sessions separately.

| Comparison | FreeHand | Pi |
| --- | ---: | ---: |
| Scenarios passing every repeat | 28/28 | 23/23 |
| Critical scenarios passing every repeat | 12/12 | 11/11 |
| Paired executions | 112/112 | 92/92 |
| Matching requests | 4,280/4,280 | 236/236 |
| Fresh-process continuations | 4/4 | 4/4 |
| Long-output recovery file checks | 4/4 | 4/4 |

All 204 comparisons completed in 212 guest invocations. Pi changed files
in the batch edit, atomic and fuzzy edit, and path and write scenarios.
The resulting file digests matched in every trial. FreeHand reached
`max_turns=1000 reached` after exactly 1,000 requests and 1,000 command
executions each time. The observer compared 516 bodies directly and
4,000 through complete-body digests. A separate check of sorted JSON
confirmed all 4,516 comparisons. Changing the input array or the budget
digest in a copy of each capture caused 4,516 mismatches.

## What one scenario measures

In [the Pi edit scenario](../cases/fixtures/pi.edit.edits-array/run.json),
the model requests edits to `notes.txt`. The WASM harness has to advertise
the right tools, apply the edits, then send the resulting conversation back
to the provider. The observer compares all five requests, the starting and
ending file digests, and the final answer and stop. A correct final file
alone cannot pass the scenario.

In [the FreeHand continuation](../cases/fixtures/fh.opening.first-user-once/run.json),
the first prompt takes two requests. A fresh Wasmtime process restores
the session for the next prompt. Its request must include the original
guidance in history without appending the guidance again.

The [case inventory](../cases/openai-responses.json) selects one script
per scenario. A script can involve many requests. The FreeHand step limit
accounts for most of the requests, so the main measure is the number of
scenarios matching on every repeat.

## What ran

The [guest](src/replay.rs) used TrogonAI's production ACP turn loop with
its Pi or FreeHand style, an in-memory workspace, a journal and the
configured Responses provider. The linked component imported nothing
and exported only `run(input: string) -> string`. The guest's
[transport](src/replay/wire.rs) captured the encoded HTTP POST and
answered with scripted server-sent events and HTTP errors. No native
agent, provider server, shell or Python interpreter executed a tool.

The reference agents were FreeHand `67a968330f` and Pi `7cf495dd7a`.
We used their [archived paired runs](../live/results.md) as the baseline.
The [loader](fixtures.py) checked the original fixture, model, tree,
script, reference image and pairing metadata. It supplied the same
starting files and controlled paths, session identity, recovery name,
platform facts, trust and calendar inputs. Only the observer received
the expected requests. The guest generated its own tool results, file
changes, summaries and subsequent requests from the script and session.

The [observer](replay.py) compared the POST path and parsed JSON.
String content, argument strings, array order, number types and missing
fields matter. JSON object order, wire whitespace and HTTP headers are
outside the comparison. For the step-limit probe, the guest computed
the SHA-256 of each complete sorted JSON body before discarding the
growing input array. The observer compared that digest, the input count
and every retained field. The privacy check inspected retained bodies.
It could not re-inspect the discarded input arrays.

A passing case also requires matching workspace file hashes, recovery
file paths and hashes where recorded, final answer text and request counts
on each side of a restart. The guest must finish each turn successfully,
consume the script and report no unsupported command. An upstream process
exit and a guest turn completion are distinct signals. We checked both.

## Limits

- These are controlled OpenAI Responses runs. See the [extended
  trials](extended-results.md) for independent session IDs and live
  inference. Additional protocols still need separate measurements.
- The [guest interpreter](src/replay/commands.rs) implements the fixture
  command language, including literal repetition, transcript edits and
  virtual sleep. This tests timeout output and rendering. General Bash,
  real process termination and wall-clock scheduling remain untested.
- The recordings show the requests and selected effects. They do not
  expose every upstream internal event, journal entry or scheduling choice.
  The result cannot establish complete behavioral equivalence.
- The [separate composition experiment](results.md) checks ordinary and
  mixed TrogonAI configurations, plan admission and Protobuf projections.
  Its WIT provider and utility components are idle during protocol replay.

## Run history

The initial diagnostic run stopped after the second request in five
long-history scenarios. The experiment reused the session's deterministic
bytes for every usage receipt. The session store rejected distinct token
counts with the same receipt ID. [The test host](src/runtime.rs) now
pins only the session identity and issues distinct deterministic receipt
IDs across prompts. The five scenarios passed a focused rerun.

On 2026-12-19 the measured runs spanned 09:21 to 09:29 UTC. The full
driver submitted scenarios in inventory order for trials 1 and 3 and
reverse order for 2 and 4. Each trial had a distinct pair seed. The
reference sessions were recorded earlier. These runs measure agreement,
with no inference about relative performance.

The first capture used six workers. It saved 199 successful short runs
and a killed Wasmtime process for `fh.bash.timeout.range` in trial 1.
A three-worker retry saved the missing result and 130 overlapping results.
All overlapping guest records agreed after excluding elapsed time.
Interruptions left both captures without final summaries. We used the
earliest completed observation of each pair and retained the failed
attempt separately. No differing request was replaced. The four
step-limit runs finished in a separate four-worker capture.

We rechecked all saved observations against their reference hashes,
verified the source and linked artifact digests, and required the exact
set of 51 case IDs crossed with four trial numbers. No pair was missing
or counted twice. Wasmtime 46.0.1 used its compiler cache and an 8 MiB
stack. Each short invocation had 30 billion fuel units and 180 seconds.
The step-limit probe had 20 trillion fuel units and 1,800 seconds.
Elapsed time ranged from 0.47 to 161.81 seconds per invocation, with a
median of 0.81 seconds. Builds and other trials shared the machine.

The same linked artifact also passed the separate 60 composition trials
in 90 invocations. Each of the two incomplete links failed as expected.

| Input or private capture | Revision or SHA-256 |
| --- | --- |
| Base | `02bdb80e8881498f3484906b539c22bf1d7cd615` |
| Local source changes | `bf3b93384dcc25cc89da0174988f72ee3ac304ea64dae791fa1d419e3b718b9d` |
| Reference image | `37b1a0d20113db206ce2d987cffb1a24b17711d581e326f7080d400335885db6` |
| Linked component | `5bd434f8caf9ceb930982a0145171bf448cfb26ea53636cf8e2b58198d6edaf7` |
| Initial capture | `72f0d04daf1b4b9da65fffc048e73a54549235fec2971c9ecdb609dc8f95dec9` |
| Short retry | `f42f3f3cba145267580f00ff33c7b1b3f5191ae482aecce66c80f54bce4af331` |
| Step limit | `bfadf12e01cdedbe3d794a4eb9da4f8b214b7930a0dd3df7d45b0ab563f71544` |
| Composition regression | `d5389c119461b40e74468b36b5c195fbffb99e7e01bb998208496353eb366da9` |

[Reproduction instructions](README.md#replay-the-recorded-freehand-and-pi-scenarios)
describe the private reference layout and the command to run the suite.
