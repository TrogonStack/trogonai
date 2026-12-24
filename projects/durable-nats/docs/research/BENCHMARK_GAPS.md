# Benchmark gaps and qualification plan

This document records measurements that are required before roadmap items can
be marked complete. It deliberately separates local unit evidence from a
same-engine transport comparison and from release qualification.

## Current evidence

| Area | Evidence available | Missing evidence |
| --- | --- | --- |
| Journal recovery batching | Rust handler coverage and SDK tests cover bounded pages, short pages, legacy 400 responses and slash, dot and detached child IDs. | A controlled NATS versus Connect run on the same engine with the same journal sizes and a fresh process for each trial. |
| Application checkpoints | Existing guests use the signed 64-bit checkpoint import. Structured byte checkpoints are being added with a size cap, version marker and recovery tests. | Replacement-worker measurements for 50 and 100 entries, plus replay and oversize failure results from the release toolchain. |
| Retention | `promises retention-report` is read-only and conservative. | Archive and deletion protocol, tombstones, interruption recovery and a proof that retries cannot repeat committed effects. |
| Protected actors | The actor matrix records the missing payload contract. | Deterministic encryption, associated data, key rotation and cross-SDK recovery tests. |
| Tracing | Engine and SDK spans document transport and journal boundaries. | A sampled production-like trace run with bounded resource use and an explicit latency budget. |

## Controlled run requirements

Every comparison must use one engine revision, one broker configuration and the
same workload. Record the host, tool versions, memory pressure, run order, warm
up policy, journal size, sample count, median, p95 and failure count. Run NATS
and Connect in separate rotated trials. Keep tracing disabled for baseline
latency and enable it only for a diagnostic trial.

A benchmark result is not a roadmap completion criterion by itself. The result
must be linked to a functional test and a release-gate check that exercises the
same compatibility boundary.
