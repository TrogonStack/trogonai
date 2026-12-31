# Check the merged Scheduler source

Use [the merged-source runner](../../merged.py) when a reviewed Scheduler change has landed. It checks the exact revision before the publisher can [authorize a destination](package-scheduler.md#authorize-the-exact-destination) for the [signed component](build-candidate.md). The supported change adds a compile-time `Eq` check for the generated `ResumeSchedule` command. On earlier revisions that declare the command in `resume_schedule.rs`, the supported change derives equality on that declaration. Any other diff requires a new review and a corresponding verification policy.

## Select the revision

Use a clean, complete checkout on a dedicated local verification host. Provide the pinned [proof tools](../../../scheduler-proof/SETUP.md), Docker, Rust, the locked Cargo dependencies and the other [producer prerequisites](../reference/producers.md). When the tools live outside the checkout, set `AENEAS_DIR` to their approved location. Keep signing agents off this host.

Obtain the following values through the reviewed release process.

| Variable | Source |
| --- | --- |
| `BASE` | Full Git revision recorded before Harness changed the source |
| `MERGED` | Full Git commit confirmed by the protected branch after integration |
| `CANDIDATE` | SHA-256 of the approved `candidate.rs` from the [implementation receipt](connect-products.md) |
| `STORE` | Absolute path to a new private evidence directory outside the checkout |

Use the approved identities even when another commit has identical file contents. The runner requires the local `HEAD` to match `MERGED` and the reviewed base to be its ancestor. A locally committed candidate can exercise the same checks before integration. It cannot establish that a protected branch accepted the change. Repeat the run if integration produces a different revision.

From the merged checkout, inspect the change and the selected producers.

```bash
set -euo pipefail
umask 077
selection=(--base "$BASE" --merged "$MERGED" --candidate "$CANDIDATE" --store "$STORE")
mise run verification:merged plan "${selection[@]}" | jq .
```

`changed` comes from Git. `direct` lists producers whose file inventories include the changed path. Every producer in `required` must run, even when only the Scheduler proof directly names the file. A direct match alone misses dependencies such as the Scheduler crate exercised by Hydro. The plan creates no verification evidence.

## Collect and recheck evidence

Use a dedicated checkout because fresh extraction replaces the owners' generated proof artifacts. Keep the checkout and evidence store together for later inspection. The runner refuses CI and GitHub Actions because Hydro is local only.

```bash
RECEIPT=$(mise run verification:merged run "${selection[@]}" | jq -er .receipt)
mise run verification:merged check "${selection[@]}" --receipt "$RECEIPT" | jq .
```

The run exercises the Rust Scheduler cases and the command identity test on the merged bytes. It extracts the Scheduler and journal proofs, runs the store and journal suites, checks the verification journal with TLC and Lean, and runs the finite Hydro scenarios. It also replays the saved JetStream trace and the control with the omitted suffix. The [store trace](evidence.md) covers a contested store append. A delayed Scheduler resume racing an actual removal remains a separate integration case.

The command writes progress to standard error. Successful commands emit one JSON object on standard output. If a check fails, stop promotion. Inspect the named producer with its [owner instructions](../reference/producers.md). Use a fresh checkout if the journal proof included untracked inputs such as generated files in `rsworkspace/dist`. Retain failed work for diagnosis and repeat the run after fixing the cause.

## Hand off the report

Preserve the exact `receipt` through the authenticated review channel. A digest identifies evidence. It carries no approval or proof of the producer's identity. A reviewer can repeat `check` against that digest or run the producers independently.

| JSON field | Meaning |
| --- | --- |
| `schema` | Format version 1 |
| `base`, `merged`, `tree` | Reviewed base, checked commit and checked tree as full Git object IDs |
| `candidate` | Reviewed source SHA-256 |
| `changed`, `direct`, `required` | Git paths, direct matches and mandatory producer IDs |
| `fingerprints` | Producer ID to SHA-256 of its direct input digest map |
| `regressions` | Digest of the retained Rust test outcomes bound to the plan |
| `receipts` | Producer ID to digest of its evidence packet bound to the plan |
| `receipt` | Digest of the complete report with this field omitted |

Git object IDs use 40 lowercase hexadecimal characters. SHA-256 values use 64 lowercase hexadecimal characters without a prefix. JSON digests use the [evidence encoder](../../evidence.py) with sorted keys and compact separators. The `qualification` field on each packet identifies the plan by its SHA-256. The Scheduler source receipt in `receipts["scheduler-proof"]` and the full report digest have different scopes. Preserve both for the release.

`check` recomputes the Git selection and fingerprints, reads every required packet by digest, validates its observations, repeats owner freshness checks and replays the retained trace and control. It requires the original generated artifacts. It does not rerun extraction, the broker race, Rust tests or Hydro. Only a new `run` produces fresh execution evidence. Independent review, signed build provenance and target qualification remain separate release decisions.
