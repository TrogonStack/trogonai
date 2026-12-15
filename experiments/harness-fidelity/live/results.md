# Paired FreeHand and Pi runs

## Complete requests with paired host inputs

Do the native styles send the same OpenAI Responses requests as the
pinned agents when given matching host inputs? At `e85df4745a` every
case matched on all four repeats with
[paired host inputs v2](README.md#run-with-paired-host-inputs).

| Exact comparison | FreeHand | Pi |
| --- | ---: | ---: |
| Cases matching the entire sequence in every trial | 28/28 | 23/23 |
| Critical cases completed in every trial | 12/12 | 11/11 |
| Requests across four trials | 4,280/4,280 | 236/236 |
| Cases matching every retained tool output | 18/18 | 15/15 |
| Cases matching workspace contents, answers and exit codes | 28/28 | 23/23 |

Each pair includes the POST path and parsed JSON body. This preserves
array order, argument strings, omitted fields, message roles, clocks,
cache keys, prompts and tool schemas. HTTP headers, encoding whitespace
and JSON object key order are outside the measurement. We compared
516 retained bodies directly. For 4,000 calls in the FreeHand step-limit
case we compared a SHA-256 digest of each complete sorted JSON body,
the input count and the remaining fields. Both recorders checked all
9,032 bodies before redaction or compaction and blocked none.

We independently compared sorted JSON for each pair and checked all
204 session partitions against their fixture inputs. The 4,504 keyed
requests used the expected partition, including after resume. The 12
Pi summary requests omitted the key. Every new trial changed every
case's full request sequence on both sides. In memory, changing one
input array or budget digest failed equality in all 4,516 pairs.
Changing or adding a cache key separately failed all 4,516 comparisons.

### Conditions and limits

The experiment ran on 2026-12-15 from 06:17:39 to 06:37:32 UTC. FreeHand
`67a968330f` and Pi `7cf495dd7a` ran in an offline Linux arm64 container.
The native examples ran in a macOS arm64 sandbox. Each case used a
fresh tree, the same synthetic model and scripted loopback replies.
The references ran first for trials 1 and 3, followed by four concurrent
native collectors, then the references for trials 2 and 4. Each collector
ran its cases serially. Builds and a separate stock check overlapped.
A diagnostic build also passed the short cases and the budget case
separately. Its captures are excluded from the reported totals.

| Build | SHA-256 |
| --- | --- |
| Reference image | `37b1a0d20113db206ce2d987cffb1a24b17711d581e326f7080d400335885db6` |
| FreeHand example | `8cf8193cd023d0c13d38dba9907a11fd5bed1ef42c807c81c6e77e3a6584b729` |
| Pi example | `4f3a431d30f2a474ddaee1d0dce8132cd491feaaf5798f917bb4d69009d41ccc` |

The experiment controls session and recovery paths, platform facts,
trust, grants, documentation locations, Bash family and timing. The
reference bootstrap supplies FreeHand's agent UUID and a test loader
changes the routing ID at Pi SDK construction. Both receive the cache
partition derived from the same fixture session ID before execution.
The candidate uses its normal partition function. No emitted request
is rewritten. These controls isolate the resulting requests from
independent ID generation. The result covers the combined settings.
It cannot establish equivalent defaults, actual tool scheduling,
persistence in every restart scenario or behavior on other protocols.

### Independent stock sessions at the same revision

A separate stock trial ran from 06:33:57 to 06:38:18 UTC. The native
binaries and the pinned CLIs ran concurrently without paired controls.
All 51 scripts completed with equal request counts, tool declarations,
answers, exits and workspace files. All 2,258 request bodies passed the
recorder checks. No complete request sequence matched.

| Exact stock comparison | FreeHand | Pi |
| --- | ---: | ---: |
| Individual requests | 0/1,070 | 3/59 |
| Cases with matching tool outputs | 12/18 | 13/15 |
| Cases passing the separate run-dependent checks | 17/18 | 15/15 |

All three Pi summaries matched, including their history. The remaining
1,126 pairs used different session partitions. Every mismatch also
differed in `instructions` or `input`. Sharing a cache key alone would
leave all 1,126 mismatches.

| Other differing fields | FreeHand | Pi |
| --- | ---: | ---: |
| Both `instructions` and `input` | 60 | 0 |
| Only `instructions` | 8 | 0 |
| Only `input` | 2 | 56 |
| `instructions` differ, `input` retained only in the full-body digest | 1,000 | 0 |

Paths and platform facts appeared in instructions and input messages.
Stock runs give the candidate workspace-only grants. The reference
receives the fixture trust decision. Output differences included session
and recovery paths, Pi environment order and FreeHand elapsed time.
The FreeHand output recovery probe reported 0.0 and 0.2 seconds,
outside the separate one-tenth tolerance. A single stock run under
concurrent load cannot establish a timing distribution.

Stock FreeHand binary SHA-256 was
`cc35a1fc67e194824c15f093fa5e7849797aa2e0b9426ef2815bf5402c76d1a1`.
Stock Pi binary SHA-256 was
`ee8fd82550aeb143db9f6f6bdd163b70582a7cfcd6a5625bd05c9a08f25776ce`.

## Exact tool outputs with paired host inputs

When both hosts supply the same names, clock resolution and shell
family, do the agents send the same ordered tool results? At
`e95a23d57e` on 2026-12-15 from 05:32 to 05:36 UTC, all 33 cases
with observable tool results matched in all four trials.

| Exact comparison across four controlled trials | FreeHand | Pi |
| --- | ---: | ---: |
| Cases matching every time | 18/18 | 15/15 |
| Paired runs with equal tool results | 72/72 | 60/60 |
| Matching output items, including repeated history | 420/420 | 236/236 |
| Matching complete request sequences | 0/18 | 0/15 |

We checked each request's ordered `function_call_output` items again
from the captures, including empty positions, call IDs, paths, durations,
line endings and image data. The comparison ignores JSON object key
order. It makes no substitutions in the output. All 264 runs completed.
The 16 recovery files contained the expected bytes. The recorders
checked 872 JSON bodies before redaction and blocked none. Headers
are outside that check. The provider was a loopback script.

As a negative control, we changed one candidate item at a time in
memory, appending a character to a string or a text part to an array.
The exact check rejected all 656 changes. Restoring each original
result restored equality. No capture files changed.

We used the [paired host inputs](README.md#run-with-paired-host-inputs)
with one collector at a time and alternated which side ran first.
Each repeat had a fresh label. Each case started with separate
filesystems, matching absolute paths and a new session identity.
The FreeHand test bootstrap and candidate example used completed
whole seconds for each command's footer. This hides differences
shorter than a second within the same interval. It leaves real process
deadlines in place. Pi used Bash 5.2.15 on Linux and 5.3.20 on macOS.
The test launchers also controlled recovery filenames before execution.
Neither agent received the other's result.

### Stock check on the same revision

One fresh stock trial at `e95a23d57e` from 05:43 to 05:44 UTC
matched 15/18 FreeHand and 13/15 Pi cases. The earlier stock attempt
stopped before completing a pair and contributes no observations.
All 66 runs in the fresh trial completed, and all 218 request bodies
passed the recorder check. FreeHand printed its own session and
recovery paths. The recovery and transcript write probes also differed
in elapsed time. Pi printed its own session ID, session and recovery
paths, and a different environment order. All 33 passed the separate
run-dependent checks.

The controlled result measures the combined settings. It cannot
establish fractional timing accuracy, default filename or session
layout equivalence, or the effect of any single setting. Host load
varied and a build overlapped the stock trial. Use the four-trial
stock baseline below for repeatability. The other 18 inventory cases
have no retained follow-up outputs and are outside both measurements.

Both runs used the pinned references, fixtures, model settings and
architecture pair below. The Linux reference image ID was
`sha256:37b1a0d20113db206ce2d987cffb1a24b17711d581e326f7080d400335885db6`.

| macOS arm64 locked debug build at `e95a23d57e` | SHA-256 |
| --- | --- |
| FreeHand example | `c6e3caacb2bd0f6daddfae92869ad1c97bd40f83ae3840fdfd2c2b53b557b22e` |
| Pi example | `b0c94dbaf70cd88f99181a46bb61b96620fa8df088b6a6160322766a3e138065` |
| Stock FreeHand | `10346831a15c0ba706ee7d677f54c552f6cb200b0e25786a3ad3152440067233` |
| Stock Pi | `f0a8f7fb70109a12737e645a90088358fad7d4a5ff84a02f595fe575c47ae700` |

### Repeat after recovery retention changed

At `40b1872f7d` from 05:45 to 05:49 UTC on the same date, we
rebuilt both examples and repeated all four controlled trials with
fresh labels. The table above held again, including all 656 output
items. The negative control rejected every change. All 872 request
bodies passed the recorder check and all 16 recovery files matched
the expected bytes. Other builds shared the machine. The cases only
need one recovery file per session. A separate Rust regression test
exercised the eight-file limit with and without a pre-existing file
at the preferred path.

| Rebuilt example | SHA-256 |
| --- | --- |
| FreeHand | `04b462da1b1565435135e9fc9118e795e235f35b0da734c7a6cbeb30ca679960` |
| Pi | `f5916d9047ee55d72e75bc67da3782ca48ff6d3a6e78651ac9acfef60283b2dd` |

## Follow-up tool outputs at `e94166ad72`

Do the stock agents return the same ordered tool results to the model?
On 2026-12-15 from 05:06 to 05:16 UTC, we ran the 33 scripts
with observable follow-up results four times per side. We alternated
which side ran first, with one collector at a time and a fresh home
per case. The other 18 scripts have no retained tool results. This
includes the budget case, whose input the recorder hashes and discards.

| Across all four repeats | FreeHand | Pi |
| --- | ---: | ---: |
| Exact output items | 13/18 | 13/15 |
| Output items with run-dependent values checked separately | 18/18 | 15/15 |
| Reference repeated its own exact output | 15/18 | 13/15 |
| Candidate repeated its own exact output | 14/18 | 13/15 |

The [comparison rules](README.md#compare-follow-up-tool-outputs) keep
the two measures separate. A case passes only if every repeat passes.
Of 132 trial pairs, 112 matched exactly and 132 passed the second
check. All 264 runs finished their scripts. The recorders checked
872 request bodies before redaction and blocked none. The checks cover
known patterns in JSON bodies and exclude headers. No external model ran.

Four cases differed on every repeat. Both styles printed their own
session and recovery locations. Some FreeHand footers also differed
in those cases. Three other FreeHand cases differed only in elapsed
time. The timeout range and notes probes differed once each, and the
transcript write probe differed twice. No probe changed its exit code,
tool call order or other output text.

The shell environment probes used the actual session records in each
disposable home. Pi printed the same six fixed settings in a different
order alongside its own session ID and file. All 16 advertised recovery
files had the expected bytes. A recorded interval bounds the duration
in FreeHand's exit footer but cannot establish the precise elapsed time.
The comparison leaves every original output intact.

### Controls and limits

We used the same Linux arm64 reference image, macOS arm64 locked debug
build procedure, fixture digests, synthetic login, loopback Responses
endpoint and model settings as the full sweep below. Other builds shared
the machine. These observations cannot attribute timing differences to
a particular implementation.

| Stock binary | SHA-256 |
| --- | --- |
| FreeHand | `c74df698325ca626bd07c793e6c1a8790cd42af52c31727ff3141665bca67863` |
| Pi | `67aab99888828f80f0b6cb5e922d84c72383b7902cb4c2401c40bde559e428e7` |

From 05:00 to 05:05 UTC, we ran the same focused procedure as a
control with the saved binaries from `3929a8c33d`. Exact matches were 15/18
and 13/15. All 33 passed the separate checks. One repeat of the
FreeHand image rejection probe differed only in the elapsed footer.
The earlier full sweep used concurrent collectors. Its lower exact
count alone cannot show a runtime improvement.

Two fixes have separate evidence outside the 33 scripts. The pinned
FreeHand Bash method returned `-15` when the shell terminated itself
with SIGTERM. Pi's pinned output accumulator and formatter reported
`50.3KB` for 51,456 bytes, `0B` after a terminating newline and
`1.3MB` for 1,310,720 bytes. These isolated component probes and
the corresponding Rust regression tests do not add cases to the table.

## Opening and summary requests at `3929a8c33d`

On 2026-12-15 from 02:12 to 02:16 UTC, four collectors per
side ran concurrently. Each ran all 51 cases serially. The question was
whether the stock binaries now send the same entire requests as the
pinned references, including follow-ups and summaries. Each case must
match in all four trials. No paths, cache keys, text, roles, numbers or
timestamps were rewritten.

| Exact comparison across four trials | FreeHand | Pi |
| --- | ---: | ---: |
| Both completed the script | 28/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same workspace files, final answer, exit and request count | 28/28 | 23/23 |
| Same ordered tool declarations on every request | 28/28 | 23/23 |
| Same follow-up tool output items | 13/18 | 13/15 |
| Same entire request sequence | 0/28 | 0/23 |

Of 4,516 aligned requests, **zero matched exactly**. The ordered
declarations matched on all 4,280 FreeHand and 236 Pi request pairs.
Both recorders checked complete JSON bodies before redaction. All
9,032 passed the configured checks, including 8,000 budget requests
whose input arrays were then discarded. These checks cover known
patterns in JSON. They cannot rule out every disclosure or assess HTTP
headers.

### Where the requests diverge

- In 4,504 pairs the agents sent different session cache keys. Each side
  used 204 distinct keys, with no overlap. Neither reference reproduced
  its own request sequence on any case in four fresh sessions. The
  remaining 12 pairs were Pi summaries without cache keys. Their input
  still differed.
- The FreeHand status probe matched the entire developer item on all
  four trials. A difference in elapsed Bash time can still change the
  preceding tool result. Imported transcript text remains user content.
- All 20 summary pairs matched on system instructions, active checkpoint
  instructions and output ceiling. The quoted history and subsequent
  handoff still differ. In the preceding sweep at `48b38ba243fcd73db7c2ef352c01305b78f58fc1`, all 20
  used completed-history instructions for an active turn. The additional
  check compares the task after the conversation delimiter, separately
  from the source text. It never changes the exact request comparison.
- The 32,000-token fallback fixture now advertises a candidate ceiling of
  16,384. An isolated old/new/new/old probe with the same binary changed
  the summary ceiling from 15,616 to 16,384 and preserved the lower
  per-request limits where required. In the final sweep one follow-up
  per trial still included a reduced output bound that FreeHand omitted.
- The stock launchers use workspace-only grants. Both missed user and
  repository guidance in the nested probes. FreeHand also read workspace
  guidance in the untrusted probe because its launcher received no trust
  decision. Pi omitted the reference installation's documentation paths.
  Environment facts, session directories and retained messages also differ.

### Output and history details

Three FreeHand cases differed only in elapsed Bash seconds in at least
one repeat. These covered parallel calls, notes and the status line. The
session and recovery paths differed in both styles. All 16 recovery
files matched the expected bytes. These diagnostics leave the table
unchanged.

Across the 50 cases with retained input, five FreeHand cases differed
in message role or item order during notes, image rejection, cutoff,
tool-pair repair and transcript restore. All three Pi compaction and
overflow probes also differed. The budget digest cannot locate an
individual message difference.

### Reproduction

The Linux arm64 reference image was
`sha256:37b1a0d20113db206ce2d987cffb1a24b17711d581e326f7080d400335885db6`.
The macOS arm64 candidates used a locked debug build. Each pair used the
same fixture digest, scripted replies, synthetic login and loopback
Responses protocol. No external model ran. Builds shared the machine,
so elapsed times provide no performance estimate. See the
[run instructions](README.md) for isolation and model settings.

| Stock binary | SHA-256 |
| --- | --- |
| FreeHand | `4e8f94a38cad838052d8b6a45c288ac3a1541c6038797ee3a830d0b761d4a67c` |
| Pi | `739647ac1cf0e6e188eed4cdd1dd75264400677f7ea0958a2a4afcf6665134f1` |

## Earlier runs on 2026-12-14

## Audited rerun with collector `2fbbe11f14`

From 23:42 to 23:47 UTC, four concurrent collectors per side each ran
the same 51 cases serially. The question was whether the stock agents
still matched their references when the reference container received
one fixture over standard input and both recorders checked full request
bodies before redaction. The runner removed its staging directory before
agent launch. An unprivileged child probe confirmed that the old mount,
staging directory and case records were absent.

All 204 pairs used the same image, stock binaries at `a6f7fc270d`,
script digests, model settings and starting files as the previous sweep
below. Linux references and macOS candidates used disposable workspaces
and a local scripted Responses provider. Each side sent 1,129 requests
per trial. We verified the [audit counts](README.md#verify-request-coverage)
against every capture. All 9,032 request bodies passed the checks,
including the 8,000 whose input arrays were subsequently discarded.
The checks cover known patterns in decoded JSON. They do not inspect
HTTP headers or prove the absence of every possible sensitive value.

| Exact comparison across four trials | FreeHand | Pi |
| --- | ---: | ---: |
| Both completed the script | 28/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same workspace files, final answer, exit and request count | 28/28 | 23/23 |
| Same ordered tool declarations on every request | 28/28 | 23/23 |
| Same follow-up tool output items | 8/18 | 13/15 |
| Same entire request sequence | 0/28 | 0/23 |

All 4,280 FreeHand and 236 Pi request pairs matched on declarations.
FreeHand matched 12, 11, 13 and 11 output cases in individual trials.
Only eight matched in every trial. Eight other cases differed solely
in the Bash duration. We checked this separately by ignoring just the
elapsed time in exit footers. The table keeps every mismatch. Pi matched
the same 13 output cases each time. Each style differed on its session
and recovery path probes, although all 16 recovery files matched their
expected hashes. Neither reference reproduced a full request sequence
across its own repeats. Timing and session data vary between sweeps,
so the change in raw output counts cannot be attributed to the guard.

## Stock declarations and recovery at `a6f7fc270d`

All 4,280 FreeHand and 236 Pi requests matched the reference tool
declarations. This includes parameter descriptions, array order, every
other function field and the presence or absence of the list. The
1,000-step case and the tool-free summary calls are included. A script
can finish even when the model would have seen different messages.

| Exact comparison across four trials | FreeHand | Pi |
| --- | ---: | ---: |
| Both completed the script | 28/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same workspace files, final answer, exit and request count | 28/28 | 23/23 |
| Same ordered tool declarations on every request | 28/28 | 23/23 |
| Same follow-up tool output items | 5/18 | 13/15 |
| Same entire request sequence | 0/28 | 0/23 |

The first stock sweep at `d31f053e97` also matched all declarations.
Its exact outputs matched 14/18 and 13/15 cases. A separate four-trial
check at `164025173b` captured the advertised recovery files on both
sides and revealed that FreeHand includes the command line in the file.
The previous output-only check missed the header. The current check
requires it. Each of the eight reference files and eight native files
matched its expected SHA-256, including the final newline. The absolute
paths remain distinct in the raw output comparison.

### Measurement conditions

From 19:27 to 19:33 UTC we ran four collectors per side
concurrently. Each worked through the inventory serially in fresh
workspaces. The Linux arm64 references ran in the pinned image below.
The macOS arm64 candidates came from a locked debug build. Both used
the same synthetic login label, loopback Responses endpoint protocol
and scripted replies. Other builds shared the machine. No external
model ran. A case counts only if all four pairs match. The output
denominator includes every case with a reference output item.

| Stock binary | SHA-256 |
| --- | --- |
| FreeHand | `fae153119e3d29c115f3c5fa243611f2c09a5f5398fbcb62d4bcde3770532beb` |
| Pi | `3544fed8200afe34f8ce3573ec68d9232b02e59c7f7148dcabdf30622f042f9c` |

### Differences that remain

Eleven FreeHand cases differed only in the elapsed seconds in a Bash
footer. These were the parallel calls, timeout range, fallback summary,
image rejection, notes, overflow retry, status line, transcript write,
tool-pair repair, first-user continuation and transcript restore probes.
We checked this by removing only the final duration for diagnosis and
comparing all output items again. The table retains each mismatch.

The two recovery paths and both shell session probes differed on every
trial. The session paths lay under their respective disposable homes.
Pi reported the same six fixed environment values on both sides. Its
session ID, log path and the order printed by the shell differed. These
are real differences in what the model receives. Host load, concurrent
collectors and fresh reference captures varied between the two stock
series, so changes in the exact count cannot be attributed to the fix.

Every fresh session had a distinct cache key. The references also
matched zero full sequences against their own repeats. All 50 cases
retaining input showed different input. The budget probe retains its
body digest instead. All 28 FreeHand cases differed on instructions.
Prompt content, paths, trust context, message roles and compaction
remain distinct. In `fh.history.fallback-compaction`, the host
reduced normal output limits near the context window and capped the
summary at 15,616 tokens. FreeHand requested 16,384 for the summary.

## Every Responses request at `e028783ff9`

The stock binaries differed from the reference tool declarations only
in description strings. The [local wording build](README.md#compare-descriptions-from-local-source-trees)
matched the ordered declarations on all 4,516 requests across four
sweeps. Neither build matched a complete request sequence.

| Observation across all repeats | Stock FreeHand | Local wording FreeHand | Stock Pi | Local wording Pi |
| --- | ---: | ---: | ---: | ---: |
| Both completed the script | 28/28 | 28/28 | 23/23 | 23/23 |
| Both completed the critical script | 12/12 | 12/12 | 11/11 | 11/11 |
| Same initial declarations | 0/28 | 28/28 | 0/23 | 23/23 |
| Same declarations on every request | 0/28 | 28/28 | 0/23 | 23/23 |
| Same follow-up output items | 14/18 | 15/18 | 13/15 | 13/15 |
| Same entire request sequence | 0/28 | 0/28 | 0/23 | 0/23 |

All cases matched on request count, initial reasoning effort, initial tool
order, workspace file hashes, final answer and exit status. Each case
counts once and must match in all four trials. The declaration comparison
checks presence, array order, names, descriptions, parameter schemas and
all other function fields. It includes tool-free summaries and every
request in the 1,000-step case.

### Conditions

From 18:14 to 18:24 UTC, we ran two batches of four native collectors.
Each batch contained two stock runs and two local wording runs. Each
collector ran one case at a time in a fresh home and workspace. Both
conditions used the same four corrected reference sweeps, fixtures,
scripts and loopback endpoint described under [conditions and limits](#conditions-and-limits).
The shared host also ran builds. The stock binaries came from a locked
debug build. The local Cargo examples use the same command entry points
and tool factories with description strings read from digest-checked
source files. The account name supplied to the FreeHand template was
the one in the reference container. No trace was used to construct a
tool. Binary SHA-256 prefixes identify each build.

| Build | FreeHand | Pi |
| --- | --- | --- |
| Stock | `876c1c764f2d` | `c28cd7d553a0` |
| Local wording | `8918f52b9d7d` | `4c3e44619093` |

### Remaining differences

- All 51 reference request sequences also differed from themselves on
  repeat. Each side produced 204 distinct cache partitions across 204
  case runs. A partition stayed the same within each session, including
  continuation. Only Pi omitted it for summaries. The comparator keeps
  every value.
- The local wording build still differed on `input` in all 50 cases
  retaining that field. The long budget case retains the body digest
  instead. Top-level `instructions` differed in all 28 FreeHand cases.
  Differences include prompt text, paths, guidance, status roles and
  the messages retained after compaction. Session variability cannot
  explain all of them.
- `fh.history.fallback-compaction` also differed on `max_output_tokens`
  starting with request two. The native runtime lowers a limit near a
  full window and caps the summary at the fixture model's 15,616 tokens.
  The reference omitted normal limits and requested 16,384 for the summary.
- The two shell environment and two recovery-path cases differed on
  both builds. The only other output differences were elapsed seconds in
  `fh.history.notes` on both builds and `fh.history.image-rejection`
  on stock. These durations vary with host load. The extra output match
  cannot be attributed to wording.

These observations cover scripted OpenAI Responses traffic. An exact
tool list says nothing about whether a real model chooses the same call
or whether an implementation provides all the described capabilities.

## Earlier full sweeps

At `9f8a30a483`, both sides finished all 51 scripts, including all 23
critical cases, and produced the same final workspace hashes. Exact
follow-up tool items agreed in 24 of 33 cases. Initial tool declarations
and full request sequences differed in all 51. A scripted provider
continues independently of request equality.

## Turn limits, recovery and tool results

From 15:47 to 16:03 UTC we ran four native sweeps, two at a time,
with each collector running one case at a time. Each used a fresh
workspace and home and one of the four corrected upstream captures
from 08:19 to 08:29 UTC. The [conditions and limits](#conditions-and-limits)
and inventory still apply. The native driver now selects the same
`loopback` provider name and Pi offline setting as the reference and
declares the fixture's image support on the configured Responses model.
The build, configuration, host load and concurrency changed together.
We cannot attribute the change in counts to a single factor.

| Observation | FreeHand | Pi |
| --- | ---: | ---: |
| Paired captures | 28/28 | 23/23 |
| Both completed the script | 28/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same number of requests | 28/28 | 23/23 |
| Same initial reasoning effort | 28/28 | 23/23 |
| Same initial tool order | 28/28 | 23/23 |
| Same full initial declarations | 0/28 | 0/23 |
| Same follow-up tool output items | 11/18 | 13/15 |
| Same workspace file hashes | 28/28 | 23/23 |
| Same final answer | 28/28 | 23/23 |
| Same initial exit status | 28/28 | 23/23 |
| Same entire request sequence | 0/28 | 0/23 |

A case counts once and must agree in all four trials. The output
denominator includes every case with a reference output item.
The comparison retains call IDs, values, ordering, paths and durations.

### What changed since the previous full sweep

- FreeHand finished four more scripts. For the repeated Bash command,
  every run made exactly 1,000 requests, returned `max_turns=1000 reached`
  and exited zero within the existing 600-second guard. The empty reply
  and cutoff probe made three requests. In the image case the four
  requests carried zero, one, one and zero images. In the detached call
  case the four requests carried zero, one, two and three results.
  The last request placed the missing-result error between the two
  live results. A refused fresh edit returned to the original task.
- Both native Bash tools saved truncated output under the session home.
  The recorder checked the exact advertised path in the separate
  recovery snapshot. All eight candidate files matched the expected
  bytes, including the trailing newline. The existing upstream snapshots
  lack these out-of-workspace hashes. Both timeout results kept the
  partial output and matched the reference without an extra error label.
- Pi matched both edit probes and both read probes, including the
  overlap error, the empty read and the image on the next request.

### Where the exact output comparison failed

| Cases | Difference in the four full trials |
| --- | --- |
| `fh.bash.timeout.range`, `fh.bash.empty-command`, `fh.bash.parallel-serial`, `fh.history.notes`, `fh.history.overflow-retry` | Only the elapsed seconds in the exit footer changed. |
| `fh.bash.login-shell`, `pi.bash.session-env` | Each run reports its own session path. Pi also reports its session ID and prints environment entries in a different order. |
| `fh.bash.output-recovery`, `pi.bash.tail-recovery` | The path to the saved output changes with each run. FreeHand also reports elapsed seconds. |

The two shell and two recovery cases varied across the upstream
captures themselves. The native session paths were under each run's
home. Pi's ID appeared in its log path and the six fixed settings
matched. To diagnose the other five cases, we compared every item
again after removing only the elapsed field from the final Bash
footer. The original verdicts above still count all nine differences.

Both styles missed guidance outside the workspace grant. FreeHand
included project guidance in the untrusted case and put status and
refusal notices on a different role. Configuration, instruction text
and declaration differences remain observable on the wire.

### Serial check of all 33 output cases

From 16:03 to 16:05 UTC we ran the same binaries against the same four
reference sweeps, selecting every case with reference tool output.
One collector ran at a time. All 33 scripts finished with matching
workspace files in all four trials. Exact outputs matched on 12/18
FreeHand and 13/15 Pi cases. The same four session and recovery cases
differed. The timing-only misses were now `fh.bash.parallel-serial`,
`fh.history.fallback-compaction`, `fh.recovery.transcript-restore`
and `fh.history.image-rejection`. Host load varied during both series.
This check cannot isolate the effect of concurrency, and it does not
replace any observation in the full sweeps.

From 16:30 to 16:32 UTC we repeated the full 33-case serial check with
the same binaries and captures after the build queue eased. The host
remained shared. All 33 scripts again finished with matching workspace
files. Exact outputs matched on 15/18 FreeHand and 13/15 Pi cases.
Only `fh.bash.empty-command` differed on elapsed time alone, in trial
two. The same four session and recovery cases still differed. We keep
all three series separate because choosing a best trial per case
would hide the timing differences.

## Long turns and continuation

From 14:44 to 14:46 UTC, four fresh native sweeps used the same four corrected reference sweeps
as the [Bash recovery runs](#full-sweeps-with-recovery-enabled).
Each case counts once and must meet the criterion in all four trials.
The follow-up row includes only cases with reference tool output.
Raw comparisons retain volatile paths, timestamps and IDs. In trial
four, `fh.history.notes` reported 0.1 seconds on the first Bash call
where the reference reported 0.0. This case matched on tool output
in the first three trials and stays outside the exact output count.

| Observation at `92b6050a1e` | FreeHand | Pi |
| --- | ---: | ---: |
| Paired captures | 28/28 | 23/23 |
| Both completed the script | 24/28 | 23/23 |
| Both completed the critical script | 12/12 | 11/11 |
| Same number of requests | 24/28 | 23/23 |
| Same initial reasoning effort | 28/28 | 23/23 |
| Same initial tool order | 28/28 | 23/23 |
| Same full initial declarations | 0/28 | 0/23 |
| Same follow-up tool output items | 10/18 | 7/15 |
| Same workspace file hashes | 27/28 | 22/23 |
| Same final answer | 24/28 | 23/23 |
| Same initial exit status | 24/28 | 23/23 |
| Same entire request sequence | 0/28 | 0/23 |

### What changed in the history probes

Each focused run started in a fresh home with identical reply scripts.
We ran two trials per build for five long turns. Each tool step included
45,600 characters of synthetic conversation. The recorded usage was
scripted independently of text length. A summary request had no tools.
The next request had to carry one handoff, the expected part numbers
and the two newest call IDs paired with their results in order.

| Candidate change | FreeHand history probes completed | Pi history probes completed |
| --- | ---: | ---: |
| Bash recovery at `d994626e98` | 0/2 | 0/3 |
| Completed turns at `70101d6277` | 0/2 | 0/3 |
| Active steps at `07b2892ef5` | 1/2 | 3/3 |
| Fallback and resume at `92b6050a1e` | 2/2 | 3/3 |

The completed-turn policy had no prior turn to summarize. After active
step support, both overflow probes made six requests. The fourth hit
HTTP 400, the fifth summarized part 1, and the sixth retained parts 2
and 3. Both Pi pre-call probes used five requests without an overflow.
Separate Rust tests append one character per Bash execution and verify
the resulting file. Repeated call IDs alone cannot prove execution counts.

FreeHand's 32,000-token case stopped after one request at `07b2892ef5`.
The initial answer reservation left 16,384 tokens for input. The fallback
policy now reduces the answer cap when input needs more space, and
counts the latest assistant text before checking the threshold. With
both exchanges inside the recent region, the third call summarized
the original task. The fourth retained parts 1 and 2. Across the two
focused trials the candidate requested output caps of 15,616, 6,047,
2,048 and 7,146 tokens. The reference only capped its summary, at
16,384. These are different provider settings despite the matching cut.

The four full sweeps at `07b2892ef5` completed 22/28 FreeHand and 22/23
Pi cases. The final build added two explicit continuations and the
small-window fallback. The changes were tested together. No timing
comparison or individual performance effect follows from these runs.

### What survived the second process

Two additional fresh trials per side recorded the request count at
process exit. FreeHand sent two requests before continuation and one
after. Pi sent one in each process. Both candidates carried the prior
answer, the opening task once and the new prompt. Both sides retained
high effort for FreeHand and medium for Pi in the resumed request
across both focused trials and all four full sweeps. FreeHand included
workspace guidance once but omitted home guidance. The Pi continuation
fixture supplied no guidance files. The older full reference sweeps infer
the boundary from the last exchange. The reference selected the most
recent session and the candidate used its explicit ID.

### Four unfinished FreeHand scripts

- `fh.history.image-rejection` and `fh.loop.tool-pair-repair` stopped after
  three requests. The local transcript reader rejected the array of image
  parts and the standalone function call before the scripted HTTP 400.
  Neither case exercised a carried edit of the same shape as the reference.
- `fh.loop.empty-and-cutoff` stopped on the first empty reply. The reference
  continued through a partial answer and made three requests.
- `fh.loop.max-turns` stopped at nine requests in the first three trials and
  twelve in the fourth. All four exited with an error. See the
  [separate step-limit probe](#separate-freehand-step-limit-probe).

| Native build | Revision | Binary SHA-256 |
| --- | --- | --- |
| FreeHand, Completed turns | `70101d62773c4e6b72f085ca55945a457cb291bc` | `279e9058bea8581dbcc8ac79c1de6b6bce3fe57edd4b6f3aa8896a19fc9b9ca8` |
| Pi, Completed turns | `70101d62773c4e6b72f085ca55945a457cb291bc` | `552e122e31b7209c9beafc863b2d49499e42b7968714b7e92367da1e4288746c` |
| FreeHand, Active steps | `07b2892ef5c059b07799a9f7915de638c3ec0c59` | `103603656dddccc1a4f192a10fac1167de91e187a73fac11ca6867ebcd1ff67b` |
| Pi, Active steps | `07b2892ef5c059b07799a9f7915de638c3ec0c59` | `a35b8504e242737b4ec178b60183ebb969f92156d7bd8867c0a6d7a02dd97510` |
| FreeHand, Fallback and resume | `92b6050a1ebfdfa11699b7d80153ae3a9a3ac5d6` | `56b15707bbdbc77aab30bb8d3e6c69f3fe0e2101a9677fe8a0abd8fdb48e89f6` |
| Pi, Fallback and resume | `92b6050a1ebfdfa11699b7d80153ae3a9a3ac5d6` | `b8b8bea847b918d1437850167577fa6979a03dc2a6cbd3c651dda7ac842089e3` |

## Earlier builds across four trials

Each cell counts cases where the observation held in **every** trial.
Each trial pairs one reference run with each TrogonAI revision. A case
can complete with a failed tool or a different answer. No strict score
was assigned.

Before is `bc876f33d3`. Ordered is `a9a11fe93b`, with registration order,
inline results and the write receipt. Combined is `bee3683f28`, which adds
batch edits and the new opening context.

### FreeHand

| Observation | Before | Ordered | Combined |
| --- | ---: | ---: | ---: |
| Paired captures | 28/28 | 28/28 | 28/28 |
| Both completed the script | 21/28 | 21/28 | 21/28 |
| Both completed the critical script | 9/12 | 9/12 | 9/12 |
| Same number of requests | 21/28 | 21/28 | 21/28 |
| Same initial reasoning effort | 28/28 | 28/28 | 28/28 |
| Same initial tool order | 28/28 | 28/28 | 28/28 |
| Same full initial declarations | 0/28 | 0/28 | 0/28 |
| Same follow-up tool output items | 7/18 | 7/18 | 6/18 |
| Same workspace file hashes | 28/28 | 28/28 | 28/28 |
| Same final answer | 22/28 | 22/28 | 22/28 |
| Same initial process exit status | 22/28 | 22/28 | 22/28 |
| Same entire request sequence | 0/28 | 0/28 | 0/28 |

### Pi

| Observation | Before | Ordered | Combined |
| --- | ---: | ---: | ---: |
| Paired captures | 23/23 | 23/23 | 23/23 |
| Both completed the script | 19/23 | 19/23 | 19/23 |
| Both completed the critical script | 9/11 | 9/11 | 9/11 |
| Same number of requests | 19/23 | 19/23 | 19/23 |
| Same initial reasoning effort | 23/23 | 23/23 | 23/23 |
| Same initial tool order | 0/23 | 23/23 | 23/23 |
| Same full initial declarations | 0/23 | 0/23 | 0/23 |
| Same follow-up tool output items | 2/15 | 4/15 | 4/15 |
| Same workspace file hashes | 21/23 | 21/23 | 23/23 |
| Same final answer | 20/23 | 20/23 | 20/23 |
| Same initial process exit status | 20/23 | 20/23 | 20/23 |
| Same entire request sequence | 0/23 | 0/23 | 0/23 |

Only the follow-up row restricts the sample to cases where the reference
sent tool output. The comparison keeps elapsed time and temporary paths.
Four reference cases varied in tool output across runs, including
session paths and recovery files. All 51 reference request sequences
varied on repeat. Within each condition, request counts, exit status,
answers and workspace hashes repeated across all cases.

The original FreeHand setup left `FREEHAND_HOME` at its default one
level below the restored user guidance. Those runs missed that guidance.
We corrected the mapping and recollected all four reference sweeps.
The earlier follow-up count was 6/18. The transcript-write footer differed
by 0.1 seconds in one superseded trial. It matched in every corrected
trial of the first two builds. In the combined build, the no-approvals
case varied by 0.1 seconds in its fourth trial. This accounts for its
6/18 instead of 7/18. Timing variation cannot establish a change in
permission behavior.

### Both sides completed the script

All three TrogonAI revisions had identical completion counts by family.
A blank cell indicates that the inventory has no case in that family.

| Family | FreeHand | Pi |
| --- | ---: | ---: |
| Bash | 9/9 | 6/6 |
| Edit | | 2/2 |
| Files | | 1/1 |
| History | 3/5 | 0/2 |
| Loop | 0/3 | |
| Opening | 5/6 | |
| Permissions | 1/1 | |
| Prompt | 1/1 | 5/5 |
| Read | | 2/2 |
| Recovery | 1/2 | 0/1 |
| Request | 1/1 | 1/1 |
| Session | | 0/1 |
| Tools | | 2/2 |

### Which tool fields differed

Comparing by name gave the same changed fields in all four trials of
each build. The parameter details below describe the combined build.
TrogonAI added `strict: false` to every tool and used different tool
descriptions. The full comparison counts both differences.

| Tool | Differences inside the parameter schema |
| --- | --- |
| FreeHand Bash | Only the help text for the `description` argument differed. |
| Pi Bash | None. |
| Pi read | TrogonAI constrained `offset` and `limit` to integers with a minimum. Pi declared numbers. TrogonAI also excluded additional properties and used different parameter descriptions. |
| Pi edit | TrogonAI excluded additional properties on the outer object and each edit. Parameter descriptions differed. The required names matched at both levels. |
| Pi write | TrogonAI excluded additional properties and used different parameter descriptions. |

### Which guidance reached the model

At 08:48 UTC we repeated the opening cases below twice with the same
reference image and combined binaries. We ran the references first,
then reversed the order for the second pair. The restored text appeared
in the same places as in the four full trials. All processes in the
focused runs exited successfully. These additional pairs stay outside
the full-inventory counts.

| Case | Pinned agent | Combined build |
| --- | --- | --- |
| `fh.opening.untrusted` | User guidance only | Project guidance only |
| `fh.opening.user-and-project` | User, project and package guidance | Package guidance only |
| `pi.prompt.guidance` | Agent directory, project and package guidance | Package guidance only |

FreeHand puts guidance in the first user message. Pi uses the developer
message. In the untrusted fixture the reference excluded both project
files from the entire opening request. The stock candidate received no
trust decision and included the workspace file. Completing the script
does not demonstrate that the host enforced trust.

### Other differences

- The first difference was `requests[0].body.input[0].content` in 50 cases.
  The budget probe hashes input to bound storage. Its first reported
  difference was `requests[0].body.instructions`. FreeHand put instructions
  in that field while TrogonAI supplied a developer message. Pi and its
  TrogonAI counterpart both used developer messages with different content.
- Both upstream agents sent a prompt cache key and left tool choice
  unspecified. TrogonAI omitted the key and sent automatic tool choice.
  FreeHand requested parallel tool calls without a token cap or reasoning
  summary setting. TrogonAI omitted the parallel flag, capped output and
  requested automatic summaries. Both Pi requests specified automatic
  summaries and 64,000 output tokens.
- Pi now offers `read`, `bash`, `edit`, `write` in order. It returns the
  first 2,000 lines and the next offset, and confirms the path after a
  write. Both follow-up items matched exactly. Descriptions still differ
  and TrogonAI sends `strict: false` where the references omit the field.
  Pi's Bash parameter schema matched. The combined build advertises
  `path` and `edits` for edits. The first two required `old_text` and
  `new_text` instead of the array.
- The first two builds left different files in both Pi edit cases.
  The combined build applied the array and alternate input forms, kept
  the BOM and CRLF, applied fuzzy matches, and rejected overlapping edits
  without changing the target. Final workspace hashes matched in 23/23
  Pi cases. Edit result text still differed. Image delivery still failed
  with the text-only synthetic model in TrogonAI.
- The combined build included the working directory in the first user
  message for all 27 FreeHand cases with stored inputs and in the developer
  message for all 23 Pi cases. Both references placed it the same way.
  The earlier builds omitted it. Pi's workspace replacement and append
  files appeared in both agents' system instructions in all four repeats.
- At `bee3683f28`, both styles reported timeouts but lost the preceding output. Neither
  advertised a recovery file for truncated output. FreeHand's developer
  status message was missing. Both restored the original user task after
  a rejected edit, but only upstream sent the refusal as a developer
  message. TrogonAI included it in the tool result.
- Three critical FreeHand scripts fell short on fallback compaction,
  overflow retry and continuation. Four other scripts fell short on image
  rejection, an unpaired tool call, an empty or cut-off reply, and the
  step budget. The last stopped with an error after 9 requests versus
  1,000 upstream. The exit diagnostic did not establish the cause.
- Two critical Pi scripts fell short on pre-call compaction and overflow
  retry. Summary shape and continuation also fell short. Both references
  issued a tool-free summary and retried with tools on overflow. Neither
  candidate did. The style CLIs lack the second invocation with `-c -p`.
- Requests per sweep were 1,070 versus 69 for FreeHand and 59 versus 52
  for Pi. The shorter runs include early failures. They cannot establish
  lower cost or better performance.

## FreeHand step status and replay

Can the next request show the status without changing Bash output?
At `5e59cca47e` the model could see the status inside the tool result.
At `f5d1e6fbf2` the result and the note occupy separate messages.
The reference uses the developer role for the note. The corrected
build uses the user role and a context envelope. Neither the role nor
the wording matches.

We paired two fresh reference runs at 09:06 UTC with both native builds
at 09:21 to 09:22 UTC. Each pair started with restored inputs. We ran
the corrected binary first, then reversed the native order. The image,
model, platform split and recording limits were the same as below.
The focused cases were `fh.history.status-line`,
`fh.opening.first-user-once`, `fh.recovery.transcript-restore` and
`pi.bash.render`.

| Status probe | Initial integration | Corrected build | Reference |
| --- | ---: | ---: | ---: |
| Status inside Bash output | 2/2 | 0/2 | 0/2 |
| Separate status immediately after result | 0/2 | 2/2 | 2/2 |
| Developer status immediately after result | 0/2 | 0/2 | 2/2 |
| Exact Bash result compared with reference | 0/2 | 2/2 | N/A |

The HTTP 400 case restored the original task on both builds. The native
CLI still lacked continuation. A separate Rust session test loaded an
adopted transcript after deleting the editable copy and checked the
entire serialized request prefix, the answer, its status and the next
prompt in order. The new hook starts a fresh meter on reopen.

From 09:22 to 09:24 UTC we also ran four full sweeps of the corrected
build against the four mapped reference captures used above. The same
21/28 FreeHand and 19/23 Pi scripts finished on both sides. Workspace
hashes matched in every case. No Pi capture contained the FreeHand step
marker. Exact follow-up output items matched in 7/18 FreeHand and 4/15
Pi cases. The increase from 6/18 at `bee3683f28` came from the variable
elapsed time in `fh.permissions.no-approvals`. The status probe already
had matching tool output before the status feature. Full initial
declarations and complete request sequences still matched in zero cases.

| Native build | Revision | Binary SHA-256 |
| --- | --- | --- |
| FreeHand initial integration | `5e59cca47e4704a2fd7d5c96e7c1cd1c0105af04` | `0b8ddd58dbfbb047358fb4baf3bd58d8621c372595c921b870ed34fb2443034a` |
| Pi initial integration | `5e59cca47e4704a2fd7d5c96e7c1cd1c0105af04` | `188f98ff1e52b2d8e50955c2dc2d715a6b079ce91cdddcd6555964b1e65d591e` |
| FreeHand corrected | `f5d1e6fbf2d9f389e668e9a75511492df87b4206` | `bd219bc6ad36b43619f8c8f5961670c676c2a37f0804e6202f3dad5854f9ba21` |
| Pi corrected | `f5d1e6fbf2d9f389e668e9a75511492df87b4206` | `fc8f2fe042716ac8c0fbf8b2137712d5d30777d1e0a461c3766c53490b7604ff` |

## Bash timeouts and saved output

Does the native Bash tool preserve the text printed before a timeout
and name a file with the expected bytes when it cuts long output? We compared
`f5d1e6fbf2` with `d994626e98` using the same restored fixtures, scripts,
model, endpoint and platform split as the earlier runs. The change
includes host capture, tool rendering and recovery storage together.

We ran the reference, earlier build and recovery build in that order,
then reversed the order. The reference and earlier build started at
12:34 UTC. Compilation separated those runs from the remaining runs at
13:12 to 13:13 UTC. Compare the returned text and file hashes only.
The table counts trials per style. Both styles gave the same counts.

| Observation | Earlier build | Recovery build | Reference |
| --- | ---: | ---: | ---: |
| Returned `before` without `after` on timeout | 0/2 | 2/2 | 2/2 |
| Reported the timeout | 2/2 | 2/2 | 2/2 |
| Named a saved file for long output | 0/2 | 2/2 | 2/2 |
| Advertised workspace file matched expected SHA-256 | No path | 2/2 | Outside snapshot |

The timeout cases were `fh.bash.timeout-partial` and
`pi.bash.timeout-partial`. The recovery build returned the expected
text and footer with an extra `Tool error: ` prefix in both styles.
Neither reference sent the prefix. The complete output items still differ.

In `fh.bash.output-recovery`, both sides reported 10,001 omitted
characters. In `pi.bash.tail-recovery`, both reported lines 502 through
2,501. The recovery build advertised a relative path under
`.bash-output/<session>/`. Its workspace entry matched all 50,001 bytes
for FreeHand and 12,501 bytes for Pi, including the trailing newline.
The references advertised absolute paths outside the workspace snapshot.
We could verify their markers but could not compare the saved bytes.
These probes stay below the native file cap. They do not exercise a
second tool call to reopen the path.

### Full sweeps with recovery enabled

From 13:13 to 13:15 UTC, we paired four full sweeps at `d994626e98`
with the same four mapped reference captures used for the earlier builds.
The comparator at `107e734e6b` counted every scenario once, requiring
the observation to hold in every trial. All four repeats reproduced the
timeout and recovery observations above.

| Observation | FreeHand | Pi |
| --- | ---: | ---: |
| Both completed the script | 21/28 | 19/23 |
| Both completed the critical script | 9/12 | 9/11 |
| Same workspace file hashes | 27/28 | 22/23 |
| Same follow-up tool output items | 5/18 | 4/15 |
| Same entire request sequence | 0/28 | 0/23 |

Only the long-output probes changed workspace agreement. Each gained
a recovery file in the candidate workspace. FreeHand's exact follow-up
count fell from 7/18 to 5/18. In trial three the exit footers for
`fh.bash.description.required` and `fh.bash.parallel-serial` differed
only in elapsed time. The counts retain both differences. No additional
script finished on both sides and no critical case changed status.

| Native build | Revision | Binary SHA-256 |
| --- | --- | --- |
| FreeHand recovery | `d994626e9890461571e47bc912af89a1fcbb833e` | `180b723908021817abfeed99033211f858eeab05bbe141497d56871fffd9c52d` |
| Pi recovery | `d994626e9890461571e47bc912af89a1fcbb833e` | `d172af6edb3e5671c3a965071aaae66d8b8b9e1b9a4b04be2c86bc6d75e7a092` |

## Separate FreeHand step-limit probe

Does the repeated command explain an early stop? At 07:04 UTC we
started a separate experiment with the same budget fixture, image and
ordered binary at `a9a11fe93b`. We left the inventory and the counts above unchanged.
The command was always `printf ok`. Each script ended with a synthetic
completion available if the agent requested one more reply.

| Calls scripted | Description | Reference requests and exit | TrogonAI requests and exit |
| ---: | --- | --- | --- |
| 12 | Identical | 13, exit 0 | 9, exit 1 |
| 12 | Numbered | 13, exit 0 | 13, exit 0 |
| 1,000 | Numbered | 1,000, exit 0 | 1,000, exit 1 |

Each result repeated twice. Run the short pair with identical descriptions,
then numbered ones, then reverse the order. For the long script, run
upstream first, then reverse the order. All workspaces were unchanged.
Both short numbered runs returned the scripted completion. At 1,000
calls only upstream named the limit in its answer. Neither issued a
request for the extra completion.

To reproduce the reply sequence in a separate copy of the driver, use
this function for the budget case in `script_for` on both sides. Use
`count=12` with both values of `numbered`, then `count=1000` with
`numbered=True`. Keep these outputs outside the baseline directories.

```python
def budget_probe(count, numbered):
    replies = []
    for n in range(1, count + 1):
        arguments = dict(BUDGET_CALL["arguments"])
        if numbered:
            arguments["description"] = f"Print ok {n}"
        replies.append(dict(BUDGET_CALL, arguments=arguments))
    return [*replies, COMPLETION]
```

The shared harness includes arguments in its evidence fingerprint.
After an initial result, eight rounds without new evidence can stop
the turn. That rule is consistent with the nine-request stop. The
experiment changed no progress or permission settings. The exit message
alone did not identify the internal stop reason.

## Conditions and limits

Use the [collection procedure](README.md) and
[OpenAI Responses inventory](../cases/openai-responses.json) version
1.1.0. Each process ran in a restored workspace with a synthetic key and
a streaming loopback endpoint. No external model ran. The model was
`synthetic-reasoner` with 200,000 context tokens except for the 32,000
token FreeHand fallback case. The candidate capped output at 64,000 or
the context window minus 16,384, whichever was smaller.

| Build | Revision | SHA-256 of image or binary |
| --- | --- | --- |
| FreeHand headless | `67a968330f376e5b3791e2778caf27cd908c5781` | `37b1a0d20113db206ce2d987cffb1a24b17711d581e326f7080d400335885db6` |
| Pi print, default tools, extensions off | `7cf495dd7a90b837afe3ca5eaf35180f561e4b8f` | Same image |
| FreeHand turn and recovery changes | `9f8a30a4838916eaa90760433162d4adcd216e3c` | `a3b56adf63d0521d0b04af37fcb5b1ef4647d8e7904c0918ecc868246caab841` |
| Pi turn and recovery changes | `9f8a30a4838916eaa90760433162d4adcd216e3c` | `50416c279ebc1e40d287ac2c5674d6bda1012db92ca341f59a80e6bd49a946c3` |
| FreeHand before | `bc876f33d3b321d94a8ecc393d399b1cd3b29bac` | `ea5d109cfee10aefb775fb23c4b4b9bf762811666e4571324b0bc813a80f5172` |
| FreeHand ordered | `a9a11fe93b17824d27be91cf6d7a02df0ccb3394` | `ba823eb168057243244534c8d07b291f71cf9b65216b3c2fbf90ea0764f02f64` |
| Pi before | `bc876f33d3b321d94a8ecc393d399b1cd3b29bac` | `d3ca3092beac72a78d3e44199f1163fef9a34b0f01c872f01bf702414d8a42d3` |
| Pi ordered | `a9a11fe93b17824d27be91cf6d7a02df0ccb3394` | `879c57c981f736644c1586c73528634cddac4b17cce85cc80243ea5328d5debf` |
| FreeHand combined | `bee3683f2880c043df6d907b523316d13cf034ca` | `078ff8336e0e1d1a58451bae827540c9cf994073be6d319bac97c13640fe5548` |
| Pi combined | `bee3683f2880c043df6d907b523316d13cf034ca` | `3e0deda3203e096243727a68e1352fdd411281e06879a61448c498a17ea2a4ad` |

The first two native builds ran between 06:42 and 07:01 UTC. Their
last pair reversed the order of the builds. After correcting the home
mapping, we collected four independent reference sweeps from 08:19
to 08:29 UTC with driver `b1f4db6673`. We paired the same four captures
per case with each native build. The combined build ran four times
between 08:41 and 08:44 UTC. The new reference sweeps also reproduced
the separate step-limit observations with the corrected home. Each
collector ran one case at a time. Other builds shared the host. The runs
do not support a timing comparison.

Earlier pilots with an invalid Responses vision field, an excessive
token cap for the small context, blocked private storage or a shell
interpreter error were superseded. The table uses corrected inputs for
all three revisions.

The references used Linux arm64 containers without external networking.
The binaries used macOS arm64 with outbound access limited to the recorder
port. Clocks, paths, shell utilities, trust enforcement and image support
differed. Interpret the table as a comparison of these configurations.
It cannot isolate a single code change. Selected inputs leave boundary
values, actual concurrency and some persisted state untested. Three other
inventory entries cover host credential routing, optional tools and
Anthropic caching. None is part of these 51 cases.
