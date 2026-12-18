# Connect Atlas, Board and Harness to a Scheduler review

Run a real, offline implementation task before the [candidate proof and release reviews](workflow.md). The adapter accepts one Atlas contract. A removed schedule rejects a delayed resume and a paused schedule can resume. The command has a single UUID field. Board asks Harness to compare commands by that schedule identity for duplicate detection. The task preserves the existing decision behavior.

Use a trusted, single-user machine. The services listen on loopback and share the operator's workstation. Other processes on that machine can access the temporary NATS server and inference port. Keep the working directories private. This exercise uses Board's local operator lease. Production assignee identities and sandbox isolation need separate qualification.

## Build the owners

From the repository root, set `ATLAS_CHECKOUT` to the trusted local [Atlas checkout](https://github.com/TrogonStack/atlas). Use the repository toolchain, the Rust `wasm32-unknown-unknown` target, Python 3.11 or later, NATS Server and OpenSSL 3 with Ed25519 support. Install `llama-server` with offline mode and tool calling. Set `GGUF` to a trusted, local model file that supports tool calls. The adapter starts its own server and needs no provider account or API key.

```sh
(cd "$ATLAS_CHECKOUT/rsworkspace" && mise exec -- cargo build --locked \
  -p trogon-atlas-cli -p trogon-atlas-server)
(cd rsworkspace && mise exec -- cargo build --locked \
  -p board-demo --bin board-dev -p trogonai-harness-cli --bin trogonai-agent)
mise run --skip-tools harness:file-tool-components
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-scheduler-domain \
  --lib resume_schedule::tests)
```

Keep the trusted base checkout at its original Git revision throughout the review. Keep the tested source, regression tests, Harness binary, model, file tools and inference server unchanged.

## Inspect the rule before work starts

Choose the project slug used by the release workflow. Keep `rehearsal-` projects separate. Set `SESSION` to a private directory for this release.

```sh
umask 077
ADAPTER=projects/verification-platform/integrations/products.py
PROJECT=scheduler-local
PRODUCTS="$SESSION/products"
```

Set `ATLAS_BUNDLE` to the current signed export of `scheduler/resume-schedule-model` and `TRUSTED_ISSUER` to an independently obtained public key in PEM format. For an isolated local integration, a trusted operator can instead run a fresh Atlas writer and export the built-in rule. Its signing key lasts for the export process only. Reserve a separate private directory outside the products directory.

```sh
ISSUER_DIR="$SESSION/local-issuer"
mise exec -- python3 -B "$ADAPTER" export --atlas "$ATLAS_CHECKOUT" \
  --project "$PROJECT" --state "$ISSUER_DIR"
ATLAS_BUNDLE="$ISSUER_DIR/atlas.json"
TRUSTED_ISSUER="$ISSUER_DIR/issuer.pem"
```

A local issuer is appropriate only for a local test. Obtain the expected publisher fingerprint through a trusted channel before importing any externally supplied bundle. The fingerprint is SHA-256 of the DER-encoded public key, in lowercase hexadecimal. The [release workflow](workflow.md) reads it from `issuer.sha256` in its operator-controlled release directory. Never take the trust decision from the products directory.

```sh
openssl pkey -pubin -in "$TRUSTED_ISSUER" -outform DER | openssl dgst -sha256
mise exec -- python3 -B "$ADAPTER" design --project "$PROJECT" --state "$PRODUCTS" \
  --atlas "$ATLAS_CHECKOUT" --bundle "$ATLAS_BUNDLE" --issuer "$TRUSTED_ISSUER" \
  --model-file "$GGUF"
mise exec -- python3 -B "$ADAPTER" inspect --state "$PRODUCTS" --until design
```

Check `issuer_digest`, `design_ref`, `revision` and `task`. Read the validation report and the exported scenarios. The adapter checks the signature, model and strategic checks, project, UUID schema and expected scenario histories in the canonical Atlas export. It records the task, base source and model profile. Neither collecting this packet nor viewing it approves implementation.

## Open work and check the candidate

Start the [workflow with separate grants](workflow.md#require-separate-reviewers) using `--products "$PRODUCTS"`. After independent design approval, the workflow commits the implementation request. Keep the returned progress JSON at `$SESSION/review.json`.

```sh
REQUEST="$(jq -er 'select(.stage == "implementation") | .request_ref' "$SESSION/review.json")"
mise exec -- python3 -B "$ADAPTER" issue --project "$PROJECT" --state "$PRODUCTS" --request "$REQUEST"
mise exec -- python3 -B "$ADAPTER" run --project "$PROJECT" --state "$PRODUCTS" \
  --request "$REQUEST" --model-file "$GGUF"
mise exec -- python3 -B "$ADAPTER" inspect --state "$PRODUCTS" --request "$REQUEST"
```

The optional `issue` command opens and queues the brief through [Board](../../../../docs/how-to/board/run-for-development.md). Check the thread before starting the model. The request digest binds the assignment to its project history. The product adapter cannot authorize that request. The release workflow independently compares the submitted digest with the committed decision.

The [implementation adapter](../../integrations/implementation.py) checks the brief and lease, then runs `trogonai-agent ask` on an isolated copy of the command. The local model receives the original file and the task. Harness permits an edit to that file and withholds shell access. No reference solution is provided. Only additions of supported built-in identity traits to the original command can proceed to local Rust execution. Other changes require a separately designed and reviewed execution policy.

Rustfmt and offline Cargo tests run on an isolated source copy. The adapter adds an independent regression to that copy. It requires equivalence for repeated commands with the same schedule ID and inequality for a different ID. The existing deletion, replay and pause tests must still pass. Board records the candidate, patch, run and test references with `CompleteWithReply`. The adapter reads the thread back and checks the author and assignment epoch.

Review `change.patch` and `candidate.rs`. Verify `candidate_digest` against the edited bytes and `candidate_ref` against the candidate being reviewed. The original `source_ref` and `resume_digest` continue to identify the design baseline. Follow the [release workflow](workflow.md) to commit the edited command in a separate checkout and prove the new source. The identity regression is a Rust test. The Scheduler theorem concerns resume behavior.

## Resume or diagnose a run

Repeat the same command with the original inputs. Completed stages preserve their receipts. Keep the private JetStream store for pending operations. After an ambiguous Harness launch or expired lease, preserve the old session for investigation and start a new project. A local file alone cannot attest which person authorized a release.

For a full offline integration test using a fresh local issuer, Board, Harness, and a disposable test request, run the following command. The test performs no release approvals.

```sh
VERIFY_OFFLINE_HARNESS=1 VERIFY_MODEL_FILE="$GGUF" ATLAS_CHECKOUT="$ATLAS_CHECKOUT" \
  mise run --skip-tools check:verification-platform
```

## Run the scripted rehearsal separately

For the [rehearsal dashboard](dashboard.md), use a dedicated project with the `rehearsal-` prefix. The rehearsal directs a scripted provider to restore an intentionally changed reference source. Its receipt format is rejected for independent releases.

```sh
mise run --skip-tools harness:component-contract-checker
mise exec -- python3 -B "$ADAPTER" run --project rehearsal-scheduler \
  --state .trogonai/verification/products/rehearsal-scheduler --atlas "$ATLAS_CHECKOUT"
VERIFY_LOCAL_PRODUCTS=1 ATLAS_CHECKOUT="$ATLAS_CHECKOUT" \
  mise run --skip-tools check:verification-platform
```
