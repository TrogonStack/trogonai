# Deploy Gateway on Kubernetes

Install the standalone `trogonai-gateway` chart to run Gateway behind a
ClusterIP Service. The image runs `trogonai-gateway serve` and reports
`trogonai-gateway` as its OpenTelemetry service name.

## Prepare the namespace

Create a ConfigMap in the release namespace with a `gateway.toml` key containing
your Gateway configuration. Prepare the NATS JetStream account and provision
credentials in existing Kubernetes Secrets. Manage external routing, network
policies and integration credentials through your environment.

Set the ConfigMap and Secret references in `gateway-values.yaml`. The example
uses a NATS token and a mounted CA certificate. Use `envFrom` with a
`secretRef` to load a Secret that already contains Gateway environment
variables. For mutual TLS, mount the certificate and key and set `NATS_CERT`
and `NATS_KEY` to their paths in the mount.

```yaml
replicaCount: 2
config:
  existingConfigMap: gateway-settings
natsTLS:
  existingSecret: gateway-nats-tls
env:
  - name: NATS_URL
    value: tls://nats.example.invalid:4222
  - name: NATS_CA
    value: /var/run/trogonai-gateway/nats/ca.crt
  - name: NATS_TOKEN
    valueFrom:
      secretKeyRef:
        name: gateway-runtime
        key: nats-token
```

Use `config.key` when the ConfigMap stores the TOML under a different key.
Set `resources` and scheduling values for your cluster. If Gateway listens
on a different port, set `containerPort` to the port configured in the
application. After changing the external ConfigMap or Secrets, restart the
Deployment so Gateway reloads its configuration.

## Select the chart and install

For a published `main` commit, use chart version `0.0.0-sha-<full-sha>`.
For a pull request preview, use `0.0.0-pr-<number>-<full-head-sha>`. Set
`GATEWAY_CHART_VERSION` to that version and `GATEWAY_CHART_DIGEST` to its
published OCI manifest digest. The published chart carries the corresponding
Gateway image tag and index digest for Linux AMD64 and ARM64.
See [Container Images](/reference/container-images).

```sh
: "${GATEWAY_CHART_VERSION:?Set the published chart version}"
: "${GATEWAY_CHART_DIGEST:?Set the published chart manifest digest}"
GATEWAY_CHART_REF="oci://ghcr.io/trogonstack/charts/trogonai/trogonai-gateway:${GATEWAY_CHART_VERSION}@${GATEWAY_CHART_DIGEST}"

helm template gateway "${GATEWAY_CHART_REF}" --namespace gateway --values gateway-values.yaml

helm upgrade --install gateway "${GATEWAY_CHART_REF}" --namespace gateway \
  --values gateway-values.yaml --wait --timeout 10m
```

When rendering the source chart, supply `serviceImage.tag` and
`serviceImage.digest` from a published image. The Deployment probes
`/-/liveness` and `/-/readiness` to check HTTP availability.
