# Hosted ACP v2 and Pi on Linux ARM64

On a shared ARM64 development machine, the precompiled guest delivered its
first text in 46 ms at the median with four concurrent clients over 120 rounds.
The native launcher took 8 ms and Pi took 265 ms. These measurements include
fresh process startup and a scripted loopback response. They cannot predict
provider latency, cache hits, billing or production throughput.

## Results

Each round includes four text cases, a refusal, a disconnected stream and
cancellation after one chunk. All 11,214 trials met their expected outcome.
The provider saw one request per trial. Only the extended history preserved
the complete initial request. No worker processes remained after cleanup.

The time columns show milliseconds. The range spans the smallest and
largest per-round medians for first text. The p95 uses all correct text
responses. The rate counts correct text responses per active batch second,
including driver overhead and process exit.

| Clients | Rounds | Launcher | Passed | Text samples | Median | p95 | Round range | Median to exit | Answers/s |
| ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 6 | Native | 42/42 | 24 | 5.5 | 10.8 | 4.2 to 9.7 | 7.6 | 54.6 |
| 1 | 6 | Pi | 42/42 | 24 | 165.7 | 272.5 | 125.7 to 269.8 | 177.1 | 5.2 |
| 1 | 6 | Embedded WASM | 42/42 | 24 | 28.8 | 60.7 | 27.0 to 45.0 | 36.8 | 20.3 |
| 4 | 12 | Native | 336/336 | 192 | 7.1 | 12.9 | 3.9 to 13.0 | 9.2 | 190.2 |
| 4 | 12 | Pi | 336/336 | 192 | 223.4 | 397.1 | 134.6 to 352.6 | 236.8 | 14.8 |
| 4 | 12 | Embedded WASM | 336/336 | 192 | 41.3 | 61.6 | 34.7 to 46.4 | 49.7 | 62.7 |
| 4 | 120 | Native | 3360/3360 | 1920 | 8.0 | 19.5 | 3.2 to 19.7 | 10.5 | 172.9 |
| 4 | 120 | Pi | 3360/3360 | 1920 | 265.4 | 596.7 | 110.7 to 1032.1 | 278.4 | 12.0 |
| 4 | 120 | Embedded WASM | 3360/3360 | 1920 | 45.6 | 74.9 | 27.7 to 67.9 | 56.5 | 54.2 |

In the 120-round run, the median ACP initialization time was 37.5 ms in
the guest and 3.6 ms in the native launcher. Pi has no ACP handshake.
Median time from the first chunk to the cancellation event was 0.71 ms
for the guest, 0.34 ms for native and 2.74 ms for Pi. Every cancellation
also closed the provider connection.

## Conditions

- The local builds came from the working tree leading to
  `9b13ab024ce20abd3b05ed9dfc0b9530157fdd32`. The digests below identify
  the measured artifacts. A subsequent guest build had different bytes
  and passed 50 hosted protocol tests separately. Its results do not
  contribute to these timings.
- Runs started at 00:50:38, 00:50:51, 00:51:31 UTC on 30 December 2026.
  OrbStack ran Linux 7.3.7 on ARM64 with glibc 2.41. Concurrent builds
  and other workloads shared the machine. The large variation between
  rounds limits comparisons between separate runs.
- Rust 1.100.1 built the release launcher for `aarch64-unknown-linux-gnu`
  with Zig targeting glibc 2.36. The local linker omitted the unsupported
  Cortex-A53 workaround. The binary includes precompiled file tools, the
  check tool and the hosted guest. It is a benchmark build.
- Node v26.15.1 loaded Pi agent core and Pi AI 1.5.2. Every
  process had an empty home and a fresh loopback route. The driver rotated
  launch order, kept the model, inputs and 128-token output limit fixed,
  and included round zero. See the [runner instructions](README.md).
- All six isolation checks and the 100 ms supervisor probes passed.
  The probes observed exit code 124 in 116 to 117 ms.
- An earlier pilot with a different native binary failed before dispatch
  in seven of seven cases. Pi passed all seven. The pilot exposed an
  incompatible launcher and is excluded from the table.

| Artifact | SHA-256 |
| --- | --- |
| Launcher | `667bfdd37ca000f494467327db5a2e1d124a2fb13d60215ac9687c477d839ec0` |
| Hosted guest | `28985f276360bcb68fc74e5876585195f255f724f6a4ba3ec8e034b04d61964d` |
| Container image | `a88c50361ba6461c9483a2111a016703a7db5a20aee89140c4b271b6b2a7b071` |

## Cost of compiling the guest at startup

A separate run at 01:11:16 UTC used the same guest file and container
with one client over three rounds. The release launcher recognized its
bundled guest and used precompiled code. The baseline launcher carried no
precompiled components and compiled the file at startup. The launcher
sizes also differ. Each condition passed 21 trials, including 12 text
responses. The median time to first text fell by 98.6% with precompilation.
Almost the entire difference appeared before the ACP handshake completed.

| Launcher | Median handshake | Median first text | First text p95 | Round median range |
| --- | ---: | ---: | ---: | ---: |
| Runtime compilation | 2,805.6 ms | 2,812.9 ms | 3,147.9 ms | 2,710.7 to 2,896.6 ms |
| Precompiled guest file | 33.4 ms | 39.9 ms | 61.9 ms | 38.7 to 44.8 ms |
| Native control | 2.6 ms | 5.6 ms | 9.4 ms | 4.5 to 6.1 ms |

The baseline launcher SHA-256 was
`87bc19311121c9c357940ba279807619c998ca9cb22e131df261fd01166c7ddb`.

## Linux x86-64 compatibility

A separate release-mode cross-build ran under x86-64 emulation on the
ARM64 host. Both native and embedded hosted ACP passed all seven scenarios.
Each trial made one request and left no worker process. All six isolation
checks passed. The 100 ms supervisor probe exited with status 124 before
protocol output. This run verifies the two hosted launch paths in a
disposable container. It does not measure native x86-64 performance or
validate a production deployment.

| Artifact | SHA-256 |
| --- | --- |
| x86-64 launcher | `200456b8b22aa3cf33036d41edea7ac36a3f0c65f7608fa2d9c1d940434ca5c0` |
| Hosted guest | `266178760e365810c02352ba112fb40cec0466e3a89eea6818171c3e4880f4ee` |
| Container image | `57ae7aacd81fb2df224f629d34a09729f87921b20c21c2fd4d29ed467ca3f00b` |

## Live comparison on Linux ARM64

On 1 January 2027, the three launchers returned the exact expected answer
on all 36 requests to a self-hosted DeepSeek V4.1 Flash endpoint. No
request timed out or made a second attempt. Each launcher generated 24
tokens across 12 requests. Streamed usage included cache counts on every
request.

| Launcher | Exact answers | Cached / input tokens | Cache hit fraction | Median time to first text | p95 time to first text |
| --- | ---: | ---: | ---: | ---: | ---: |
| Native | 12/12 | 10,263 / 18,777 | 54.7% | 301.82 ms | 586.58 ms |
| Embedded WASM | 12/12 | 9,342 / 18,777 | 49.8% | 323.91 ms | 736.92 ms |
| Pi | 12/12 | 10,276 / 18,777 | 54.7% | 417.00 ms | 812.28 ms |

Three single-client rounds rotated the first launcher. Each trial used
a fresh process, one of four matched workloads, a 128-token output limit
and a 60-second timeout. Node 26.15.1 ran Pi 1.5.2. The worker ran in a
read-only Linux ARM64 container with external networking disabled.
A loopback relay forwarded the synthetic prompts through standard streams
to a host process that contacted the remote inference server over TLS.

The latency includes the relay and network. Cache state was shared and
other builds ran on the client machine. The sample is too small to rank
production performance. The comparison incurred no metered API charges.
Hardware costs and commercial provider prices remain unknown.

This run used the earlier precompiled launcher. It does not validate later
runtime edits or native x86-64 performance.

| Input | SHA-256 |
| --- | --- |
| Launcher | `b3f4ff2b251843919595e59e74c7096ffb5115ceffacb00299897639447e024c` |
| Driver | `916ac7b72d378baf0971c1db12157202a33c0a2c84afc37a8bacbb4c26ce1bd2` |
| Pi driver | `4067180bc48c4fae8a2aa8bdfdde4f2a8bef703b5dc0d1a0ab8ff72d3ac6e45c` |
| Container image | `a88c50361ba6461c9483a2111a016703a7db5a20aee89140c4b271b6b2a7b071` |
