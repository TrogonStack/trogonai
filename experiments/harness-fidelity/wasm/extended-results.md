# What changes outside paired replay

The [original replay](replay-results.md) controls the launch inputs of
both agents. A separate stock run tests what happens when those inputs
differ. Keep the two scores separate. The [run guide](README.md)
describes each command and the required private recordings.

## Paired and independent launches

All 51 scenarios finished in both modes. Independent launches reproduced
answers, workspace bytes and tool declarations in all 204 executions.
**No independent scenario matched every request.** The first request of
every independent execution differed in `prompt_cache_key`. All 200 first
requests with retained input differences included distinct launch roots.
The four compacted first requests expose the digest and omit input.
The 112 FreeHand first requests also included distinct roots in instructions.

| Strict check across four repeats | Paired | Independent FreeHand | Independent Pi |
| --- | ---: | ---: | ---: |
| Completed scenarios | 51/51 | 28/28 | 23/23 |
| Scenarios matching every request | 51/51 | 0/28 | 0/23 |
| Exact requests | 4,516/4,516 | 0/4,280 | 12/236 |
| Same final answer and workspace | 51/51 | 28/28 | 23/23 |
| Same effects including recovery names | 51/51 | 27/28 | 22/23 |
| Critical scenarios passing every check | 23/23 | 0/12 | 0/11 |

Across all independent requests, 4,504 cache keys, 4,272 instruction
fields and 472 retained inputs differed. These counts overlap. The
request comparison preserves every field and counts every unmatched
request. The twelve identical requests occurred inside Pi scenarios
that also had unequal requests.

Of the scenarios with observable tool output in later requests, 16 of
18 FreeHand and 13 of 15 Pi cases matched every output item. The exceptions
were FreeHand login shell and output recovery, and Pi session environment
and tail recovery.

A separate inspection of each of those 16 pairs found one output item
per run. All fields outside its output text matched. These checks leave
the strict score unchanged.

- Both recovery cases named different files in all four repeats. Each
  path pointed to the expected content digest in its own capture. The
  text surrounding the path matched exactly. These eight pairs account
  for every difference in the effects check.
- Both session cases passed the [session checks](../live/observations.py)
  on each side. Paths were under each launch's home. FreeHand's exit
  footer matched. Pi's reported ID occurred in its session path, and
  the six other environment values and variable order matched. The
  guest paths contained the launch ID. The stock archives lack an
  independent record of the shell session, so they establish only what
  the shell reported.

Run `stock.py` to reproduce the comparison against independent upstream
CLI archives. It returns status 1 on any strict difference. No execution
failed in this run. Reusing archived roots or session IDs to turn the
stock score green would turn it back into a paired test.

## Execution boundaries

The closed component exports only `run`. It links the scripted provider
and shell utility and has no imports. The hosted component has the same
export and links the same two components. Its one imported interface,
[`host-io`](wit/trial.wit), exposes a fresh challenge, clock, policy
bytes, one history frame at a time and a single HTTP POST. No WASI,
host command or native agent is available to either component.

The [loader](hosted.py) compares the linked bytes with a fresh link,
checks the imports, pins the digest and instantiates a fresh store per
request. Registry invocations have no HTTP binding with network access.
The live transport has no registry, signer, storage or policy access.

## What the tests can establish

| Test | Input that changes | Evidence required |
| --- | --- | --- |
| [Stock launches](stock.py) | Each launch gets fresh roots, session entropy and recovery names. Pi uses the Linux fixture’s default shell path. | Compare the unmodified requests, outputs, files, recovery and stop conditions against independent CLI recordings. |
| [Shell](shell_proof.py) | Pipes, control flow, literal arguments, permissions and resource limits. | Execute commands against guest memory and check output, status and writes. Refuse unsupported operations. |
| [Recovery](recovery.py) | Interrupt the final provider call after the read, edit and verification. | Reopen the saved journal under write denial, complete the same turn with one claim, and reject a settled checkpoint. |
| [Registry](registry.py) | Caller, agent, approval, settings, policy generation, history and restart. | Reject a substituted signer, expired grant or withdrawn policy. Require exact original settings on restart. |
| [Live Responses](live.py) | Replace the scripted HTTP peer with a model server. | Send a synthetic prompt, receive a streamed answer through the production gateway and leave the workspace empty. |

## Limits

Independent launches retain the fixture platform, grants, command timing
and scripted peer. The upstream agents run only when recording references.
The comparison covers one provider protocol. Scripts with compacted
request bodies compare their recorded digests. Those records cannot
identify a differing field inside a compacted input.

The [shell grammar](utility/src/parse.rs) accepts a bounded set of literal
commands and pipelines. Its workspace is in memory. Redirection, expansion,
arbitrary executables and a general Bash interpreter are outside the trial.
The protocol fixtures continue to use their own guest command interpreter.

The [recovery check](src/recovery.rs) requires one unambiguous journal
with three successful tool results. It exercises loss of a pending reply
after a controlled checkpoint. It does not establish safety under power
loss before persistence or simultaneous consumption of a stale checkpoint.

The trusted owner reads protected JetStream history and binds its position
to the request. The native storage adapter still materializes a bounded
history. It sends individual frames across the process and WASM boundaries.
Large-history controls inject valid annotation events after real genesis to
test guest limits independently of JetStream retention and network latency.

The [guest](src/authority.rs) checks the caller on every operation, the
agent key on provisioning and an independent approval on activation.
The owner must secure the signing sockets, control the policy path and
hold the sole storage capability. The local lease lasts at most 60 seconds.
Policy replacement blocks result release and subsequent guarded actions.
An already committed storage write is durable. This local experiment
does not implement a distributed Broker Ready lease, remote identity
service or deployment.

## Observations on December 20, 2026

Both components were built from main revision
`7e0f1c2095ce0b799682cc4fac55dce9d5cb7df9` with local changes. The
[driver](run.py) identified the changed sources by SHA-256
`a0ab200cfcb462f4013a39186cf1326d87d11da022d357ddfd4d4c3fc3ffe7f7`.
The closed component digest was
`b141f96463bfb6ffa2c1d9a04956454f2e18551e3570be007039837bc97a9b5f`
and the hosted digest was
`37e3ad5f1a575fa5cba413d2a68c8c2372e0096079afa489c760f360420d023d`.
Both runtimes used Wasmtime 46.0.1. Timing includes host load and JIT
caching. No latency comparison is implied.

The disposable JetStream proof registered revision 1, activated revision 2
and resumed both original sessions under write denial. The guest rejected
the wrong caller and agent keys, replayed signatures, missing or self
approval, another project or artifact, missing operations, expiry, and a
withdrawal after dispatch. The owner refused an append on changed policy.
The history controls admitted 4,096 events and a separate 257-event
history with exactly 64 MiB of payloads, including 262,144-byte events.
Excess count, individual size, total size, truncated history and extra
frames all failed.

The shell passed all 14 cases. In both orders the interrupted and
uninterrupted edits emitted the same requests, effects and final bytes.
Dropping a pending prompt signaled an interrupted outcome to the observer
while the journal retained an open turn. A fresh process completed that
turn without another tool call. Both paths spent one completion claim.
The five refusals covered missing state, a missing receipt, corruption,
a different plan and a settled turn.

The live peer was llama-server build 12977 on loopback with Qwen3 0.6B
Q8_0, a 16,384-token context, one slot and reasoning disabled. The model
file digest was
`9465e63a22add5354d9bb4b99e90117043c7124007664907259bd16d043bb031`.
The first diagnostic prompt put a sentence-ending period after the
requested word. All four calls completed but none returned exactly
`OK`. Two follow-up checks observed an extra period. Moving the target
to its own line produced four exact answers in Pi, FreeHand, FreeHand,
Pi order on the final build. No call executed a tool or changed a file.
The live trial measures Responses transport and a small instruction
following control. It provides no hosted vendor or live editing score.

An earlier run on `8233b88021` still used the private Bash alias in both
launch modes. It exposed a fifth output difference in `pi.bash.nonlogin`.
The independent guest now reports the Linux fixture's `/bin/bash` for
`$0`, while the paired fixture keeps its private alias. Both paths run
the same guest interpreter. Neither invokes a system executable.

## Closed component controls

All 51 paired OpenAI Responses scenarios matched in each of four repeats
with four concurrent workers. The 204 comparisons included 212 guest
turns. The 4,516 requests comprised 516 fully retained bodies and 4,000
complete-body digest comparisons. Every comparison also checked plan
identity, the stop boundary, answer, workspace and recorded recovery files.

The composition suite passed 60 trials with 90 turns and 30 read-only
restarts. Both incomplete links refused to run. The external registration
control passed in both orders, including five invalid plan or restart
inputs. The history pressure control passed four alternating trials.
Initial cold-cache attempts timed out during shell and missing-import
checks under machine load. Warming the same Wasmtime cache allowed the
unchanged timeouts to pass. The first probe of interruption incorrectly
expected no terminal notification. The final probe requires an explicit
interrupted outcome, verifies the open journal and rejects a settled one.
