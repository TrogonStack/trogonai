# Add an agent to the WASM harness by configuration

This report covers the earlier isolated registration build. The
[registry results](registry-results.md) cover production admission
checks and persistent revisions.

[An external registration](hybrid.json) added a fifth agent without
changing the catalog, rebuilding a component or changing the host. It
uses Pi's opening and file tools, FreeHand's Bash presentation, transcript
hook and fallback history, and TrogonAI's completion check. It changed
`app.conf` once, verified the result and recalled it in a fresh process
with mutation revoked.

## Which settings mattered

The [proof driver](prove.py) ran the same six workloads in both orders.
Each launch used the same linked component. The driver prepared three
plans, ran twenty turns and attempted five invalid launches.

| Change | First visible difference | What stayed the same |
| --- | --- | --- |
| Rename the external agent | The registered identity and plan changed. | All guest observations agreed after excluding identity, plan, checkpoint, receipt and timing. |
| Change only `command` from FreeHand to Pi | On the first request Bash required only `command`. FreeHand also required `description`. | The same four tools were offered. The resulting file bytes and file change records matched. |
| Revoke mutation | The agent could no longer complete the edit. | The completion check still ran and the original workspace survived. |
| Allow a valid transcript edit | The next request used the edited history. | The edit still produced one file change and the restart produced none. |
| Claim completion early | The independent workspace check rejected the claim. | No file changed. |

The [guest](src/admission.rs) rejected a stale revision, appended plan
bytes, substituted settings and the wrong linked component digest. It
also rejected a valid plan for a different configuration on restart.
None returned a model request, tool event, file change or new checkpoint.

### History under pressure

The [history control](pressure.py) used a 32,000-token context window
and four paired seeds. It alternated execution order. Both sides kept
the external agent's Pi opening and tools, FreeHand Bash and transcript
hook. Both disabled the separate edit-task completion check. Only the
`history` setting varied between the two isolated registrations.

The first two requests and both command captures agreed in every pair.
With Pi history, request three still offered tools and finished the turn.
With FreeHand history, request three asked for a summary without tools.
Request four included that summary and restored the original tools.
Both sides produced the same answer and left the workspace unchanged.
The script supplied identical third and fourth replies so either path
could finish. This is a separate control outside the upstream score.

## Regression results

All 60 [composition trials](results.md) met their expected outcomes
across 24 scenarios, 60 plan preparations and 90 guest turns. Thirty
edits reopened read-only. Repeated guest records agreed after removing
elapsed time. Both incomplete links failed before execution.

All 51 [recorded OpenAI Responses scenarios](replay-results.md) matched
on every repeat with paired host inputs. The driver prepared 204 distinct
plans. Each turn, including the eight continuations, reported the expected
plan, settings and revision.

| Observation | FreeHand | Pi |
| --- | ---: | ---: |
| Scenarios matching on all four repeats | 28/28 | 23/23 |
| Critical scenarios matching on all four repeats | 12/12 | 11/11 |
| Paired executions | 112/112 | 92/92 |
| Matching requests | 4,280/4,280 | 236/236 |
| Guest turns | 116 | 96 |

We rechecked each recording's digest and compared 516 request records
directly. The four FreeHand step-limit runs accounted for another 4,000
requests. Those records retained the full body digest, input count and
remaining fields. The request sequences, answers, workspace and recovery
files also agreed with the earlier replay build for all 204 pairs.

## Shared execution and limits

Both workloads now [encode typed settings](src/plan.rs) in Trogon
Proto's `AgentConfiguration` and `SessionExecutionPlan`. Both pass
through the same WASM admission code. The guest verifies the plan against
the registration, session, workspace and artifact before using its
effective settings. Live permissions are independent of the registration.
Old checkpoints with different plan bytes cannot resume.

The linked world exported only `run` and imported nothing. Relinking
the inspected guest, provider and utility reproduced the loaded bytes.
The edit trial exercised the linked WIT provider and utility. Protocol
replay used the guest's Responses adapter, scripted peer and fixture
command interpreter. No host shell or live model supplied a result.

The loader and local registry are trusted. Production admission, durable
revision tracking, stock launches, live providers, other protocols,
general Bash and recovery from an interrupted turn remain unverified.
New combinations can use the [existing settings](README.md#add-an-agent-without-rebuilding).
An entirely new tool or policy still requires an implementation.

## Measurement record

The full runs spanned 09:48:47 to 09:53:52 UTC on 2026-12-19. All 204
pairs completed in one capture. The 212 replay turns took 0.50 to
250.19 seconds each, with a median of 1.40 seconds.

The drivers used Wasmtime 46.0.1 with compiler caching and an 8 MiB
stack. Preparation, composition and registration checks used 800 million
fuel units and a 180-second timeout per invocation. Replay and history
turns used 30 billion units and 180 seconds. The 1,000-step case used
20 trillion units and 1,800 seconds. Replay used six workers and reversed
submission order on even trials. The other drivers ran serially alongside
replay. The machine also ran build checks. Timings include process startup
and do not measure relative performance.

After the full runs we advanced to `10a1fbd68cda1b2080bfa376611a26f985b907aa`
and rebuilt. All four component digests, WIT surfaces and the local
source fingerprint were identical. On that checkout the external edit
and restart passed again. We also reran the first repeat of
`fh.history.fallback-compaction` and `pi.session.print-continue`.
Both matched their recordings and admitted plans.

| Input or private capture | Revision or SHA-256 |
| --- | --- |
| Base | `02bdb80e8881498f3484906b539c22bf1d7cd615` |
| Local source changes | `5b8c9eb2b39e8ab475748df0148289b9192a219190330526b54ff80b51dbd2ae` |
| Catalog | `23d34773316395db71f1d337c7a51829139418c414b89442dbc156e75f3005fc` |
| External registration | `8ff7d7ec0ef75ecf8972c238253e308987a55799818949fae6746877350f3c5a` |
| Guest | `edcab7eea60421a6aaea88c4219d67ee6ca7036e67e6c24760ce976dc1a8e761` |
| Provider | `717b230759d8ed190399670f6ca29a797d6c619a14917e3e502d409dfddf8f4e` |
| Utility | `7f24570eda98508abcc22b838b01c750ee786a7e0231a1700ba4122165e5b542` |
| Linked component | `d76614fea9a0d4bc79ca023526bfbd8ebf3ec9c7d80f221f807c22b87f0e05ab` |
| External registration proof | `59964c7bbc41d0f0cbba1b7d264e1fe3499a7f9f49a5e0a6c0e1cc256c9d0bae` |
| History control | `2e0e015427079a55297f519c86ecdd8f878e88237064910f93da5ea20a74bcfc` |
| Composition | `21cc8e468dfe7e0e1dc941b964000a8df2b06773d7b11a02560888cca877ab07` |
| Protocol replay | `143d2b520f6aaf8db6e06c0f3d900d1d8e947c7addf6c623d5acc7ed1267f119` |
| External agent after rebuilding | `b04e245181905dbcc81fb0da889bdd809b455f653c12651e2ae2e00b9d4a1329` |
| Focused replay after rebuilding | `318a1f152405c9064cc038cc9b6c2dd41f92f8236c93d2d8efbd8b62f6de5193` |
