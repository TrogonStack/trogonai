# Build the approved Scheduler candidate

Use this procedure for a [reviewed Scheduler release](workflow.md) with an actual [Board and Harness submission](connect-products.md). It covers a change to the existing ResumeSchedule source file. A change to another file needs its own reviewed scope and proof inputs.

The [release launcher](../../release.py) prepares the candidate checkout and stores its proof receipt. When the dashboard shows **Build request**, the launcher saves the approved request in the release directory. For that path, set `CHECKOUT` to `$RELEASE/candidate`, `PRODUCTS` to `$RELEASE/products` and `EVIDENCE` to `$RELEASE/candidate-evidence`. Keep the original files and [continue with the builder](#compile-and-sign-the-requested-build).

## Verify the committed source

Keep the operator's trusted checkout at the full Git revision recorded by the product adapter. Use a separate clean candidate checkout that descends from that revision. Its only change must be the committed contents of `candidate.rs` at `rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs`. Review the patch before running any candidate code. Run the proof on an isolated development host with the [pinned proof tools](../../../scheduler-proof/SETUP.md).

For a manual workflow, set these variables to absolute paths.

| Variable | Contents |
| --- | --- |
| `CHECKOUT` | The candidate repository root |
| `PRODUCTS` | The completed product adapter directory |
| `EVIDENCE` | `$RELEASE/candidate-evidence`, separate from the trusted checkout’s baseline receipts |
| `RELEASE` | The operator's private release directory with the pinned public keys and Atlas issuer |
| `PROGRESS` | The latest workflow progress JSON file |

From the trusted repository root, first confirm the exact diff and the submitted bytes.

```sh
set -euo pipefail
umask 077
ADAPTER=projects/verification-platform/integrations
BASE=$(git rev-parse HEAD)
RESUME=rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/resume_schedule.rs
git -C "$CHECKOUT" merge-base --is-ancestor "$BASE" HEAD
test -z "$(git -C "$CHECKOUT" status --porcelain)"
test "$(git -C "$CHECKOUT" diff --no-renames --name-only "$BASE" HEAD)" = "$RESUME"
cmp "$CHECKOUT/$RESUME" "$PRODUCTS/candidate.rs"
git -C "$CHECKOUT" diff "$BASE" HEAD -- "$RESUME"
```

After reviewing the change, extract the candidate's proof. Use the same pinned tools on the builder and verifier. Keep the generated proof files in the candidate checkout so later workflow calls can recheck them.

```sh
SOURCE=$(
  cd "$CHECKOUT" &&
  mise run verification:scheduler-proof >&2 &&
  python3 -B projects/verification-platform/evidence.py --store "$EVIDENCE" \
    run scheduler-proof --timeout 1800 | jq -er .receipt
)
CANDIDATE=$(python3 -B "$ADAPTER/products.py" inspect --state "$PRODUCTS" | jq -er .candidate_digest)
python3 -B "$ADAPTER/build.py" inspect --checkout "$CHECKOUT" --products "$PRODUCTS" \
  --evidence "$EVIDENCE" --revision "$BASE" --candidate-digest "$CANDIDATE" \
  --source "$SOURCE" | jq '{commit, receipt, changed, observation}'
```

Compare the commit, theorem inventory, assumptions and mutation controls with the proposed change. Retain the selected digest once and resume the workflow for the independent source decisions.

```sh
(set -C; printf '%s\n' "$SOURCE" > "$RELEASE/source.receipt")
```

The inspector uses the trusted checkout's validators. It checks the candidate commit, the submitted file, the producer's direct inputs, the toolchain and the owner receipt. A freshness check revalidates saved proof outputs. Repeat extraction for independent verification.

## Compile and sign the requested build

Wait for the operator's workflow to record the build request and return the `build` stage. For a manual workflow only, export the request exactly once from the progress file.

```sh
(set -C; jq -e 'select(.stage == "build") | .build' "$PROGRESS" > "$RELEASE/request.json")
```

Send the request through the approved release channel. The builder must check the project, journal incarnation, plan, commit, source receipt and builder public key against the reviewed release.

Use the trusted repository root on a dedicated builder. Preinstall the repository toolchain, the `wasm32-unknown-unknown` Rust target, cargo-component, OpenSSH with SSH signature support and the locked Cargo dependencies. Use the repository's Python version for the tar extraction data filter. The builder needs its own Ed25519 signing identity in an isolated SSH agent. The agent must correspond to the public key file pinned at registration. Never give that agent to the operator, reviewer or candidate workspace.

```sh
python3 -B projects/verification-platform/integrations/build.py compile \
  --checkout "$CHECKOUT" --products "$PRODUCTS" --evidence "$EVIDENCE" \
  --builder-key "$RELEASE/builder.pub" --request "$RELEASE/request.json" \
  --output "$RELEASE/build"
```

The [builder](../../integrations/build_component.py) extracts the committed base into a new temporary directory, installs only the reviewed file and builds `trogon-schedules-decider` with frozen dependencies. The compiler receives an allowlist of environment variables that excludes the signing agent. The signing process rechecks the reviewed inputs and the emitted component digest before signing. This process separation assumes a trusted build host and tool cache. It cannot prevent a malicious host from reading local files.

## Verify the returned bytes

Return the build directory to the operator through the approved private channel. Preserve the original request, public key and evidence. Run the [verification command](../../integrations/build.py) on the receiving host without the builder's agent.

```sh
python3 -B projects/verification-platform/integrations/build.py verify \
  --checkout "$CHECKOUT" --products "$PRODUCTS" --evidence "$EVIDENCE" \
  --builder-key "$RELEASE/builder.pub" --request "$RELEASE/request.json" \
  --output "$RELEASE/build" | jq '.statement'
```

The signature covers a canonical JSON statement containing the request, source tree, dependency and configuration digests, compiler versions, command and component SHA-256. The verification step checks the signature in the dedicated `trogonai.scheduler.build.v1` namespace and hashes the returned `schedules.wasm`. It works after the compiler output cache is gone. Resume the original workflow to run artifact checks and require independent release approval.

If compilation or signing fails, preserve the directory and inspect the request before doing anything else. The builder refuses an existing output directory. A partial result has no authority to advance a release. A signer vouches for this particular build. An independent rebuild and qualification of the target environment are separate checks.
