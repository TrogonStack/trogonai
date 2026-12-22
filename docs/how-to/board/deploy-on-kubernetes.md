# Deploy Board on Kubernetes

Deploy one Board gateway for one tenant using the standalone `trogonai-board`
Helm chart. The image runs `/usr/local/bin/trogonai-board`, which serves the
native API. The issue UI at `/board` and inspector at `/board/inspect` are opt-in.

## Prepare the tenant

Follow [Run Board for a tenant](/how-to/board/run-for-a-tenant#provision-access)
to provision the tenant's NATS account, SpiceDB schema and caller relationships.
Use persistent JetStream storage and a NATS server with atomic batch publishing
support. Prepare an HTTPS OIDC issuer and audience, and an HTTPS SpiceDB HTTP
endpoint. The gateway must reach those services and trust their certificate
chains. NATS connections always use TLS and verify the server against the
image's system CA bundle. OIDC and SpiceDB requests verify against the public
roots built into the gateway; supply a CA bundle for a SpiceDB certificate from
a private CA, as described in [Trust a private SpiceDB CA](#trust-a-private-spicedb-ca).

Create the namespace and provision these existing Kubernetes Secrets through
your secret manager before installing the chart:

| Secret | Key | Content |
| --- | --- | --- |
| `board-nats-credentials` | `credentials.creds` | Tenant service NATS credentials file, when NATS authenticates with credentials |
| `board-nats-tls` | `ca.crt`, `tls.crt`, `tls.key` | NATS CA bundle, client certificate and key, when NATS authenticates with mutual TLS |
| `board-spicedb-ca` | `ca.crt` | PEM bundle for a SpiceDB certificate from a private CA, when needed |
| `board-spicedb-token` | `token` | SpiceDB service credential |
| `board-oidc-client` | `client-secret` | OIDC client secret for Board-managed sign-in |
| `board-tls` | `tls.crt`, `tls.key` | Ingress certificate and key, when ingress is enabled |

The names and keys are configurable. The chart references Secrets and does not
create credentials or change the shared SpiceDB schema. Reserve Board's streams
and KV buckets for the gateway and authorized tenant operators. The NATS service
credential needs permission to initialize the Board streams and buckets.

## Select published artifacts

Wait for the canary publishing workflow to finish for the intended `main`
commit. Set `BOARD_RELEASE_COMMIT` to the full commit SHA and use it to select
the chart version. [Canary container images](https://github.com/TrogonStack/trogonai/actions/workflows/canary-container-images.yml)

```sh
: "${BOARD_RELEASE_COMMIT:?Set the published full commit SHA}"
export BOARD_CHART_VERSION="0.0.0-sha-${BOARD_RELEASE_COMMIT}"
```

For a pull request preview, set `BOARD_CHART_VERSION` to `0.0.0-pr-<number>-<head-sha>`
using the pull request number and full head SHA. The preview chart pins the image tagged
`pr-<number>-<head-sha>` by digest.

Set `BOARD_CHART_DIGEST` to the OCI manifest digest reported when that chart
version was published. Use the version and digest together to select the chart
for inspection and installation.

```sh
: "${BOARD_CHART_VERSION:?Set the published chart version}"
: "${BOARD_CHART_DIGEST:?Set the published chart manifest digest}"
BOARD_CHART_REF="oci://ghcr.io/trogonstack/charts/trogonai/trogonai-board:${BOARD_CHART_VERSION}@${BOARD_CHART_DIGEST}"
helm show chart "${BOARD_CHART_REF}"
```

The canary chart defaults to
`ghcr.io/trogonstack/images/trogonai/trogonai-board:<commit>@sha256:<digest>`
for the same commit. The image index supports Linux AMD64 and ARM64. The image
and chart carry source and revision metadata through the existing publisher.
See [Container images](/reference/container-images) for publication conventions.

The source chart leaves image pins empty. When rendering a source checkout,
supply `serviceImage.tag` and `serviceImage.digest` from the published artifact.
The CI fixture uses synthetic pins and reserved endpoints for rendering only.

## Configure and install

Copy `devops/helm/charts/trogonai-board/values.example.yaml` from the source
checkout into an operator values file, such as `board-values.yaml`. Replace the
example tenant, endpoints, audience and Secret references with provisioned
values. The example enables ingress. Set `ingress.enabled: false` to use only
the ClusterIP Service.

For chart-managed ingress, set `ingress.notFoundBackend.name` to an existing
Service in the same namespace that returns HTTP 404. Its port defaults to 80.
The Ingress sends `/-/` and `/grpc.health.v1.Health/` to that Service so
public clients cannot reach probes. All other paths go to Board.

If your cluster requires credentials to pull the Board image from GHCR, add
the existing registry Secret to `imagePullSecrets` in the operator values.

```yaml
board:
  tenant: TENANT_ACCOUNT
  nats:
    url: tls://nats.example.invalid:4222
    credentialsSecret:
      name: board-nats-credentials
      key: credentials.creds
  oidc:
    issuer: https://identity.example.invalid
    audience: board
  spicedb:
    endpoint: https://permissions.example.invalid
    tokenSecret:
      name: board-spicedb-token
      key: token
ingress:
  enabled: true
  className: nginx
  host: board.example.invalid
  tlsSecretName: board-tls
  notFoundBackend:
    name: edge-not-found
    port: 80
```

Board serves HTTP/1.1 and plaintext HTTP/2 on one port. The Service declares
`appProtocol: kubernetes.io/h2c`. The port name defaults to `private` when
ingress is disabled and `public` when enabled. If you manage the edge
separately, set `service.audience: public`, route to that port and return
404 for both operational prefixes at the edge. With Gateway API, use an
`HTTPRoute` rule with both `PathPrefix` matches and no `backendRefs`.

### Authenticate to NATS with a client certificate

When the NATS server authenticates clients by certificate instead of a
credentials file, clear the credentials Secret name and name a Secret holding
`ca.crt`, `tls.crt` and `tls.key`. A Secret issued by cert-manager has this
layout. The chart refuses to render unless exactly one NATS identity is set.

```yaml
board:
  nats:
    url: tls://nats.example.invalid:4222
    credentialsSecret:
      name: ""
natsTLS:
  existingSecret: board-nats-tls
  mountPath: /var/run/board/nats-tls
```

The gateway presents `tls.crt` and verifies the server with `ca.crt` in
addition to the system CA bundle. Map the certificate's identity to the tenant
account on the NATS server, with the same permissions as a service credential.

### Trust a private SpiceDB CA

When SpiceDB presents a certificate from a private CA, name a Secret holding the
PEM bundle. The gateway trusts it in addition to its built-in public roots.

```yaml
board:
  spicedb:
    caSecret:
      name: board-spicedb-ca
      key: ca.crt
```

### Enable browser sign-in

Add the following values alongside the sign-in settings for your chosen mode.
The default list is empty, so configuring OIDC alone leaves the dashboard off.

```yaml
dashboardFeatures:
  kind: DashboardFeatures
  spec:
    enabled: [board]
```

The chart renders a ConfigMap, mounts it read-only and passes
`--dashboard-config /etc/trogonai/dashboard.toml` to Board. Changing the
list on a Helm upgrade rolls the pods. Set `enabled: []` to remove the
browser routes while keeping the service APIs running.

If the ingress already handles OIDC, configure
[ingress login](/how-to/board/run-for-a-tenant#let-the-ingress-handle-login)
and keep the Board Service private. Set the issuer and audience to match
the access token forwarded by the ingress.

```yaml
board:
  oidc:
    issuer: https://issuer.example.invalid/realms/dashboard
    audience: board
  signIn:
    mode: trusted-proxy
    publicUrl: https://board.example.invalid
```

The chart leaves the OIDC client Secret unmounted in this mode. Remove
any previous client settings and session lifetime override when switching.

#### Direct login

To let people sign in to the issue UI and inspector from a browser, register
a confidential client at the issuer as described in
[Sign in from a browser](/how-to/board/run-for-a-tenant#sign-in-from-a-browser).
Use the ingress origin as `publicUrl` and register that origin followed by
`/auth/callback` as the redirect URI. Name the Secret that holds the client
secret:

```yaml
board:
  signIn:
    publicUrl: https://board.example.invalid
    clientId: board-web
    clientSecret:
      existingSecret: board-oidc-client
      key: client-secret
    sessionLifetimeSeconds: 28800
```

The chart mounts the secret as a file and passes only its path to the
gateway. Set `publicUrl`, `clientId` and `clientSecret.existingSecret`
together, or leave all of them empty to keep browser sign-in off; the chart
refuses to render with only some of them. `sessionLifetimeSeconds` accepts
300 to 604800. Set `tokenAuthMethod` to `client_secret_basic` or
`client_secret_post` when the client is registered for only one of them.

Without browser sign-in, the deployed pages offer no browser access. The
local development token field is not a chart setting. The chart refuses
`BOARD_BROWSER_TOKEN_ENTRY` in `extraEnv`, and it sets that variable to an
empty value on the container, which turns the field off and overrides any
ConfigMap or Secret in `extraEnvFrom` that names it; see
[ADR#0018](../../adr/0018-connectrpc-gateway-for-browser-product-surfaces.md).

### Route outbound requests through a proxy

OIDC discovery, JWKS, token and SpiceDB requests honor `HTTPS_PROXY`, `HTTP_PROXY`,
`ALL_PROXY` and `NO_PROXY`. Watcher deliveries and wakes ignore them. To reach
the identity provider through a proxy sidecar while SpiceDB stays in-cluster,
add the sidecar and the proxy settings:

```yaml
extraEnv:
  - name: HTTPS_PROXY
    value: http://127.0.0.1:3128
  - name: NO_PROXY
    value: .svc,.cluster.local
extraContainers:
  - name: egress-proxy
    image: registry.example.invalid/egress-proxy:1.0.0
```

`extraEnvFrom`, `extraVolumes` and `extraVolumeMounts` add environment sources
and files to the gateway container. `podAnnotations` and `podLabels` add
metadata to the pod; they cannot replace the selector labels or the
configuration checksum.

### Install

Preview the manifests, then install into the prepared namespace:

```sh
helm template board "${BOARD_CHART_REF}" --namespace board \
  --values board-values.yaml

helm upgrade --install board "${BOARD_CHART_REF}" --namespace board \
  --values board-values.yaml --wait --timeout 10m

kubectl --namespace board rollout status deployment/board-trogonai-board --timeout=10m
```

The ingress routes the UI and HTTP API, including Connect, to the gateway.
Native gRPC clients also require the ingress controller's HTTP/2 and gRPC
configuration. Configure that transport for your controller before using it;
the generic ingress template does not select a controller-specific protocol.

The pod runs as UID and GID 65532 with a read-only root filesystem, dropped
capabilities and no Kubernetes API token. Its NATS, SpiceDB and OIDC client Secret volumes
are group-readable using `fsGroup: 65532` and mode `0440`. A size-limited temporary
volume supplies `/tmp`. Set resources and scheduling values for the chosen
nodes. Network policies must allow DNS and the configured dependency traffic.

### Export metrics

To send Board metrics to an OpenTelemetry Collector, add its full OTLP/HTTP
metrics URL to the operator values. Collectors commonly receive metrics on
`/v1/metrics`.

```yaml
board:
  telemetry:
    otlpMetricsEndpoint: https://otel-collector.example.invalid/v1/metrics
```

Allow the pod to reach the collector. Helm passes the URL through
`OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`. Board uses the URL as supplied,
including any custom collector path. The default empty value keeps export
disabled.

Exported metrics always use `service.name=trogonai-board` and default to
`service.namespace=trogonai`. Set other resource attributes, such as
`deployment.environment.name`, through `OTEL_RESOURCE_ATTRIBUTES`.

## Verify access

Check the pod directly. The startup and liveness probes request
`GET /-/liveness`. Expect `200` once the listener can serve requests.
The readiness probe requests `GET /-/readiness`. Expect `503` while Board
initializes NATS and bearer OIDC, `200` when the API can serve traffic and
`503` again when shutdown begins. Both endpoints return only a status.
Probes make no calls to NATS, SpiceDB or the issuer. Browser sign-in can
still be warming up when the API is ready.

Configure load balancers to check `/-/readiness` directly on the pod's serving
port. For a gRPC-only backend, check `grpc.health.v1.Health/Check` with an
empty service name and expect `SERVING`. At the public hostname, verify
that both `/-/readiness` and `/grpc.health.v1.Health/Check` return HTTP 404.

Use the [authenticated client verification](/how-to/board/run-for-a-tenant#verify-with-an-authenticated-client)
against the HTTPS ingress endpoint. Create a disposable board, post and read a
message, and inspect effective access. Confirm an identity without the grant
is denied. With browser sign-in enabled, open `/board/inspect`, sign in as the
authorized identity, and connect with the board ID to check the same data.

The native gateway does not require a Node container. Applications that embed
the SDK and handle external connector callbacks run their own
[TypeScript mount and worker](/how-to/board/protocol-compatibility#mount-the-native-backend-in-typescript)
alongside it. Provision and verify those application identities and callback
routes separately when enabling connector sync.

## Operate and upgrade

This chart uses one replica and the `Recreate` strategy. Upgrades stop the old
pod before starting its replacement and cause an interruption. Replicated
gateway operation has not been qualified by this chart.

When upgrading from a chart that used `/healthz`, update the chart and
image together. Replace external probe paths and references to the old
`http` port name. Supply the 404 Service before upgrading an enabled Ingress.

Configuration changes update a pod-template checksum. After rotating a
credential, certificate or CA Secret, restart the Deployment so the process reloads credentials:

```sh
kubectl --namespace board rollout restart deployment/board-trogonai-board
kubectl --namespace board rollout status deployment/board-trogonai-board --timeout=10m
```

The gateway handles SIGTERM and SIGINT through its shared graceful-shutdown
helper. The chart allows 60 seconds before Kubernetes terminates the pod;
long-lived streaming connections may consume that window. Logs go to the
container output for the cluster's log collector.

Before upgrading, back up the tenant's authoritative JetStream streams and
pending-operation state, retain credential recovery access, and record the
current chart and image pins. Select the new published commit, render its
chart with the operator values, install it, and repeat the authenticated
verification. Qualify restore and application rollback against that tenant's
data before relying on them for recovery.
