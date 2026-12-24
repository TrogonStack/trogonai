# Run the Scheduler with a verified decider

This chart starts a single Scheduler in a Kubernetes Pod. The verifier replays the existing JetStream journal, checks the signed release and promotion for the requested destination and materializes the approved Wasm component. The Scheduler mounts that component read-only and checks the route against the verifier on loopback. The image holds the programs. The approved component comes from the evidence store.

## Check the package locally

Run from the repository root. The render tests use placeholder image pins and Secret names. They do not contact a cluster.

```sh
chart=devops/helm/charts/trogon-verification
mise exec -- bash "$chart/ci/check"
mise exec -- docker build -f devops/docker/images/trogon-verification/Dockerfile \
  -t trogon-verification:local .
mise exec -- bash devops/docker/images/trogon-verification/ci/check trogon-verification:local
```

## Prepare the runtime values

Use Kubernetes 1.29 or later with native sidecars enabled. The chart rejects rehearsal projects and the debug-only loopback project `signed-test`. Start with [values.yaml](values.yaml). Keep the deployment values outside the chart. Supply only references to existing Secrets in the release namespace.

| Value | Required input |
| --- | --- |
| `serviceImage.repository`, `tag`, `digest` | Published repository, full commit tag and immutable `sha256:` image digest. Use the same image for all processes. |
| `verification.project` | Project with a completed release and a current publisher-signed route grant. |
| `verification.incarnation` | Exact string returned by verification journal initialization. Preserve spaces and quote the value. |
| `verification.target` | Destination in the signed grant, for example `scheduler-east`. |
| `verification.trustSecret` | Public trust files listed below. |
| `verification.natsUrl`, `scheduler.natsUrl` | TLS endpoints such as `tls://nats.example.invalid:4222`. Separate multiple endpoints with commas. |
| `verification.credentialsSecret` | NATS identity for the existing three-replica verification journal and evidence store. |
| `scheduler.credentialsSecret` | Separate NATS identity for Scheduler leadership, event storage, commands, queries and due deliveries. |
| `dashboard.enabled`, `dashboard.credentialsSecret` | Optional loopback dashboard with its own NATS identity on the verification account. |

Each NATS Secret must contain `credentials.creds` and the broker CA bundle in `ca.crt`. Give the verifier and dashboard access to read the verification journal, read evidence, check stream metadata and exercise the guard probe on `trogonai.verification.v1.probe.>`. Deny them journal writes and approval grants. Limit the Scheduler identity to its runtime account. The chart does not initialize verification storage or sign decisions.

Put the trusted Atlas issuer digest in `issuer.sha256` and the distinct OpenSSH Ed25519 public keys in `reviewer.pub`, `verifier.pub`, `builder.pub` and `publisher.pub`. Preserve the enrolled file bytes. Keep all signing keys outside the Pod. Use versioned Secret names and roll out a new Pod on rotation. The public trust files use individual `subPath` mounts and stay pinned for the life of the Pod.

Validate the intended values before rollout. The `Recreate` strategy stops the previous Scheduler before the replacement starts. Allow for a gap in scheduling during upgrades.

```sh
mise exec -- helm lint --strict "$chart" -f "$VALUES"
mise exec -- helm template scheduler "$chart" -f "$VALUES" | mise exec -- kubeconform -strict -summary
```

## Check runtime status

The verifier must write a fresh route before Kubernetes starts the Scheduler. Readiness requires the Scheduler to load the matching component, acquire leadership and establish its subscriptions. On a missing, withdrawn, expired or mismatched grant, inspect the verifier logs and the signed release in the original journal. A Helm rollback cannot restore a revoked grant.

Enable the dashboard only for operators authorized to read this project. The Pod exposes no Service or Ingress. With permission to port-forward to the Pod, run the following and open <http://127.0.0.1:9154/>. Keep the local and remote ports identical because the dashboard checks its Host header.

```sh
kubectl -n "$NAMESPACE" port-forward --address 127.0.0.1 deployment/scheduler-trogon-verification 9154:9154
```

The dashboard has read-only mounts for the route and Scheduler readiness and runs without workflow actions. A running dashboard alone does not establish that the Scheduler is ready.
