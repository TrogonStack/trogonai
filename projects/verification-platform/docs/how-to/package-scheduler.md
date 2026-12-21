# Package a verified Scheduler release

Use the [Docker recipe](../../../../devops/docker/images/trogon-verification/Dockerfile) and the [Helm chart](../../../../devops/helm/charts/trogon-verification/README.md) for the Scheduler runtime. One image contains the Scheduler, the route verifier and the optional read-only dashboard. The approved Wasm Decider stays in JetStream evidence. The image contains no project credentials, signing keys, model, proof tools or approved component.

## Build the local archives

Use a trusted TrogonAI checkout with Git, Docker BuildKit, Helm, kubeconform, yq and shasum. Select a local Linux amd64 or arm64 Docker engine. The build needs access to its dependencies.

```sh
mise run --skip-tools verification:package
```

The task reads the runtime sources and chart from the same Git commit. Commit any changes you want to include first. It checks both dashboard settings, compares the packaged chart with the source manifests and runs the image with networking disabled. It prints the bundle directory only after the checks pass. There is no registry push or cluster installation.

Set `BUNDLE` to the printed directory. Check the files before loading the archive on a host with the same architecture.

```sh
(
  cd "${BUNDLE:?Set BUNDLE to the printed directory}" &&
    shasum -a 256 -c SHA256SUMS &&
    cat BUILD &&
    docker image load --input trogon-verification-linux-*.tar
)
```

`BUILD` identifies the source commit, platform and local image. The checksums detect accidental changes. A registry digest and separate authorization are still required to serve a reviewed component. The archives carry no release approvals.

## Check the image and chart separately

From the repository root, use Docker BuildKit, Helm, kubeconform and yq. The build needs network access to dependencies. These checks do not install a release.

```sh
image=trogon-verification:local
chart=devops/helm/charts/trogon-verification
mise exec -- docker build -f devops/docker/images/trogon-verification/Dockerfile -t "$image" .
mise exec -- bash devops/docker/images/trogon-verification/ci/check "$image"
mise exec -- bash "$chart/ci/check"
mkdir -p .trogonai/verification/packages
mise exec -- helm package "$chart" --destination .trogonai/verification/packages
```

The smoke check uses a read-only filesystem and denies startup with missing authority. The chart test uses placeholder values to check manifests and refusal cases. For an actual release, the repository's container workflow builds both binaries for each supported architecture and stamps a copy of the chart with the image digest. Use the registry manifest digest, never a local image ID or the render test's placeholders.

## Connect a reviewed change to shared storage

Use a dedicated verification account on a JetStream cluster with three replicas and support for the [project guard](../reference/coordination.md#transaction-contract). Keep the Scheduler account separate. On the trusted operator host, complete [workspace preparation](workflow.md#prepare-the-operator-workspace) without `--providers`. Use a dedicated project and a new private release directory. Include a separate `publisher.pub` for the person responsible for this destination.

Each participant sets `NATS_URL`, `NATS_CA` and `NATS_CREDS` for their role. Use `tls://host:port` for every entry in the comma-separated `NATS_URL` list. Use absolute paths for both files. Keep the operator, review writers, signers and runtime credentials separate. Do not pass signing agents into build or proof jobs.

As the storage administrator initialize a new account once. For an existing account, recover the original incarnation from the enrollment record and [check the direct read settings](run-platform.md#disable-direct-reads-on-existing-streams) before connecting. Never initialize missing storage during recovery.

```sh
VERIFY="$PWD/rsworkspace/target/debug/trogon-verification"
"$VERIFY" --project "$PROJECT" --replicas 3 init
```

Set `INCARNATION` to the exact returned value, including spaces. Use this helper on each trusted host with its own authorized identity and absolute path to the CLI.

```sh
verification_release() {
  "$VERIFY" --project "$PROJECT" --replicas 3 --incarnation "$INCARNATION" "$@"
}
```

Start a separate long-running writer for each row. Run the command in a separate terminal or service. Give each writer the public key approved for its role. Restrict its command subject to the corresponding grant.

```sh
verification_release serve-review reviewer "$REVIEWER" reviewer "$TRUST/reviewer.pub"
verification_release serve-review design-reviewer "$REVIEWER" design-reviewer "$TRUST/reviewer.pub"
verification_release serve-review code-reviewer "$REVIEWER" code-reviewer "$TRUST/reviewer.pub"
verification_release serve-review release-owner "$REVIEWER" release-owner "$TRUST/reviewer.pub"
verification_release serve-review verifier workflow-verifier verifier "$TRUST/verifier.pub"
verification_release serve-review publisher route-publisher publisher "$TRUST/publisher.pub"
```

On the operator host, run the existing signed workflow against that journal. The shared launcher never provisions an account, starts its own review writers or runs the local provider exercise. Atlas import, Board, Harness, proof tools and the qualification target still run on the operator host.

```sh
mise run --skip-tools verification:release --release-dir "$RELEASE" \
  --project "$PROJECT" --reviewer "$REVIEWER" --model-file "$GGUF" \
  --atlas "$ATLAS_CHECKOUT" --shared-incarnation "$INCARNATION"
```

Follow [the review and build procedure](workflow.md#follow-implementation-build-and-delivery) through `DeploymentCompleted`. That decision records local qualification. It does not permit serving a Kubernetes destination. Older journals without the registered target binding require a fresh release.

## Authorize the exact destination

On the verification host, [check the merged source](merged-source.md). Compare the protected branch revision with the source control review, the candidate digest with the Board submission and the merged tree with the signed builder statement. The CLI verifies the tree and the evidence. The publisher establishes that the commit actually landed on the approved branch.

Run from the clean merged checkout with the trusted CLI built from the same runner version. Set `TRUST` to the approved public files, `TARGET` to the unique destination slug in the chart and `REQUEST` to a new private file outside the checkout. Set `EXPIRES_AT` to the approved Unix time in seconds, at most 30 days ahead. The initial promotion must commit during the original one-day release window.

```sh
verification_release prepare-route --trust "$TRUST" --target "$TARGET" \
  --merged "$MERGED" --store "$STORE" --receipt "$RECEIPT" \
  --expires-at "$EXPIRES_AT" --output "$REQUEST"
```

The publisher checks the original request, the report digest and the journal head. On the publisher’s host, `publisher.pub` selects the matching private key in their SSH agent. Check that the agent can sign with that key before signing the unchanged request. Keep the private key on the publisher’s host.

```sh
ssh-add -T "$TRUST/publisher.pub"
```

If the check succeeds and the publisher approves, sign the request and submit its detached signature on the publisher grant.

```sh
ssh-keygen -Y sign -n trogon-verification-review-v1 -f "$TRUST/publisher.pub" "$REQUEST"
verification_release submit-review publisher "$REQUEST" "$REQUEST.sig"
```

Expect `RouteAuthorized`. If a response is lost, resubmit the same files. A different head requires inspection. For renewal, prepare a new request with the same destination, merged report, component and deployment. Sign and submit before expiry with a later expiry. A stopped or expired grant cannot be revived by replaying an old signature.

## Inspect or stop a runtime

Supply the [chart values](../../../../devops/helm/charts/trogon-verification/README.md#prepare-the-runtime-values). A new pod must read the retained journal, verify the role signatures, obtain the component by digest and write its route before the Scheduler starts. The native Scheduler owns leadership, timers and delivery. The optional dashboard reads the pod's matching route and locked readiness marker. It has no release controls. A ready marker is a local observation. Confirm an actual delivery separately.

A withdrawal, hold, unexpected project decision, lost journal access or expiry denies further use. The verifier reads the project head on every authorization request and every two seconds in the background. A changed head requires full verification before access can continue. With an unchanged head, the verifier rechecks the evidence after 60 seconds. The Scheduler leaves service on denial. In-flight effects still need reconciliation. Preserve the journal and investigate before replacing a release. A Helm rollback cannot rewind events, restore permission or make an older reader compatible with newer history.

To exercise the combined path locally, add `VERIFY_SIGNED_ROUTE=1` to the [signed integration check](workflow.md#repeat-the-integration-checks), build `t3code-scheduler` and install the TypeScript workspace first. This opt-in run uses a debug-only loopback project, disposable approvals and the locally committed candidate. It performs the merged checks, restores the component into an empty directory, renews authorization and checks delivery and withdrawal. Neither the release image nor the chart accepts that project.
