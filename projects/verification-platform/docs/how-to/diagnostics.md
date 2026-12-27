# Inspect producer receipts before rerunning checks

Use the [diagnostics command](../../diagnostics.py) from a trusted checkout to decide which local evidence needs attention. It reads the [evidence store](evidence.md), compares recorded direct inputs with the checkout and reports collection prerequisites. The command leaves the evidence store unchanged.

## Check the newest local receipts

```sh
STORE=.trogonai/verification/evidence
python3 -B projects/verification-platform/diagnostics.py --store "$STORE" --json |
  jq '.producers[] | {producer, status, receipt, changed, blocked}'
```

The report covers every producer registered by the [evidence runner](../../evidence.py). Checks in the [catalog](../../catalog.json) without a receipt adapter appear separately in `catalog_matches` when you select a matching file with `--changed`.

| Status | Meaning | What to do |
| --- | --- | --- |
| `current` | Offline inspection passed and the direct input hashes match. | Check scope, controls and assumptions before considering reuse. |
| `stale` | Inspection returned differences in direct inputs. | Inspect `changed` and rerun the appropriate owner check. |
| `invalid` | The selected packet could not be validated. | Inspect the named receipt privately. Recover missing objects or collect evidence again. Any listed drift is diagnostic only. |
| `missing` | No recognizable receipt for this producer was found in the selected store. | Confirm the store path and follow the producer's guide. |
| `unknown` | The scan hit a safety limit or could not verify the store. | Check access, object types, digests and store size before drawing conclusions. |

The newest recognizable receipt is the one whose digest-named file has the latest modification time. Ties use the lexicographically greatest digest. Copying or restoring files can change this order. An invalid newest receipt never selects an older passing receipt. Keep the precise digest selected for a release. The diagnostics command has no authority to replace that selection or grant approval.

## Preview a source change

Pass repository-relative file names with repeated `--changed` arguments. The selection reads no files from the supplied arguments. It matches the names against the current input inventory.

```sh
python3 -B projects/verification-platform/diagnostics.py --store "$STORE" --json \
  --changed rsworkspace/Cargo.lock \
  --changed rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs |
  jq '.producers[] | select(.affected | length > 0) | {producer, status, changed, affected, scopes}'
```

`affected` predicts which registered input lists intersect the selection. `changed` records differences that already exist. The hypothetical selection never changes receipt status. Both lists concern the direct files tracked by the evidence adapter. An empty intersection leaves indirect dependencies, generated sources, extraction settings, assumptions and deployed artifacts unresolved. Repeat the owner's freshness check for compiler-derived evidence. The command does not recompute a dependency graph or invalidate a published guarantee.

For a check without a receipt adapter, match the launcher or a listed source file. For example, inspect the [proof funding and lease races](../../../hydro-verification/README.md#check-proof-funding-and-lease-races) from the repository root.

```sh
python3 -B projects/verification-platform/diagnostics.py --store "$STORE" --json \
  --changed projects/hydro-verification/tests/proof_orders.rs |
  jq '.catalog_matches[] | {id, command, local_only, affected}'
```

The result suggests `mise run verification:proof-orders` for local use. It carries no receipt or verdict. The Scheduler `hydro` receipt covers its own decision scenarios.

## Check local prerequisites separately

```sh
python3 -B projects/verification-platform/diagnostics.py --store "$STORE" --preflight --json |
  jq '{tools, producers: [.producers[] | {producer, pins, requires, blocked}]}'
```

Ordinary inspection performs no tool launches. `--preflight` adds bounded version probes, a hash check of the cached TLC jar and a ping to a Docker engine on a local Unix socket. It disables automatic tool installation for the probes, skips remote Docker endpoints and starts no containers or proof suites. The proof Rust probe resolves the selected nightly through rustup. The reported compiler version alone cannot establish the complete extraction environment.

- Compare the checkout's `pins` with `tools`. A null requirement means the adapter has no exact version requirement for that tool.
- A `missing` or `unverified` tool needs setup or inspection. An `uncached` TLC jar requires the normal launcher to fetch and verify it on first use. A Docker CLI can be installed while the engine is unavailable.
- `blocked` reports the runner's immediate collection restriction, including Hydro's CI refusal and missing source proof receipts. A null value leaves additional prerequisites unchecked.
- `versions` contains only versions recoverable from verified receipt objects. An empty object means the receipt has no recognized version data. The tool probes never change a receipt's freshness or prove the recorded tools still match.

## Review a result

```sh
python3 -B projects/verification-platform/diagnostics.py --store "$STORE" --json |
  jq '.producers[] | select(.producer == "scheduler-proof") |
      {scopes, inventory, controls, versions, duration_ms, limits, reproducer}'
```

Read the [producer reference](../reference/producers.md) before using `reproducer`. The command shown collects a new receipt in the default store. For a custom location add `--store "$STORE"` before `run`. For source proofs this invokes the owner's existing freshness check. Follow the [source proof instructions](evidence.md#inspect-a-compiler-derived-proof) to repeat extraction. Mixed suites display only required Rust cases, alongside the checked laws and passing model configurations. Raw logs, host paths, compiler environment values and arbitrary extra test names remain private.

The store scan admits up to 4,096 entries and a 32 MiB budget for candidate objects of at most 256 KiB each. Receipts and outputs share the same directory. If a candidate's bytes disagree with its digest, the scan cannot tell whether it replaced a receipt. All producers show `unknown` and new collection stops. Restore the original object or use a fresh store. For larger objects the scan checks only the receipt prefix. The evidence runner verifies the full bytes of artifacts referenced by a selected receipt.

The CLI accepts up to 64 selected paths. Each producer exposes up to 512 direct or changed paths and 128 labels per inventory or control list. Compact JSON also drops entire input lists first, then changed lists if necessary, to stay within the dashboard's 1 MiB limit. A report with `truncated: true` cannot establish exhaustive coverage. Exit zero means the report was produced. Review each status separately.
