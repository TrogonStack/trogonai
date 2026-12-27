# Deploy the Console with Board

Deploy the Console as the browser home of Board using the `trogonai-console`
Helm chart. People open one hostname, such as `https://console.example.com`,
and reach Board under `/boards`. The Console server forwards Board requests and
the terminal WebSocket to a Board gateway deployed with the `trogonai-board`
chart, as [ADR#0117](../../adr/0117-board-ui-is-a-console-feature-area.md)
describes.

A deployed Console shows only the areas a real service backs: Board and
Provider settings. The other Console areas run on sample data and appear only
in local development and the local provider demo.

## Before you start

- Deploy Board by following [Deploy Board on Kubernetes](/how-to/board/deploy-on-kubernetes).
  The Console reaches it through its in-cluster Service, so Board does not need
  its own ingress.
- Prepare the OIDC issuer Board trusts. The Console must use the same issuer.
- Choose the public origin, such as `https://console.example.com`.
- Choose an authenticating proxy image, such as oauth2-proxy, and register an
  OIDC client for it at the issuer.

## How the pod fits together

The chart runs one pod with three containers from two images:

| Container | Image | Listens on | Role |
| --- | --- | --- | --- |
| `auth-proxy` | The proxy you choose | Pod address, `authProxy.containerPort` (4180) | Signs people in and forwards to the Console |
| `console` | `trogonai-console` | `https://127.0.0.1:8443` | Serves the web app and forwards Board requests |
| `relay` | `trogonai-console` | `http://127.0.0.1:8316` | Serves provider settings over the tenant's NATS account |

The Console server accepts only loopback requests whose `Host` matches the
public origin, so the proxy is the only way in. The Console runs in
`trusted-proxy` mode: it trusts the bearer token the proxy forwards and sends
that same token to Board. The chart sets this mode on the container and
refuses to change it through `extraEnv`. Direct sign-in in the Console server
works only for loopback origins and is not a deployment option.

## Prepare the proxy

Any proxy works when it:

- verifies the person with the shared issuer,
- forwards every path to `https://127.0.0.1:8443`, keeping the public `Host`
  and `Origin` headers,
- sends the person's token as `Authorization: Bearer <token>`,
- forwards WebSocket upgrades, so the Board terminal at `/v1/ws` works,
- answers an unauthenticated health path, `/ping` by default.

The loopback certificate may come from a private CA, so the proxy may skip
verifying it. Traffic never leaves the pod.

Note the audience of the token the proxy forwards. With oauth2-proxy and
`--pass-authorization-header`, that is the proxy's OIDC client id.

## Let Board accept the Console token

Board must accept the token the proxy forwards. In the Board release values,
add the proxy audience to `board.oidc.acceptedAudiences`, keeping Board's
issuer the same as the Console's:

```yaml
board:
  oidc:
    issuer: https://identity.example.com
    audience: board
    acceptedAudiences:
      - console
```

Upgrade the Board release before installing the Console. Neither chart checks
that the two issuers match, so compare `board.oidc.issuer` with
`relay.oidc.issuer` yourself.

## Provision Secrets

Create these Secrets through your secret manager before installing. The chart
references them and creates no credentials.

| Secret | Key | Content |
| --- | --- | --- |
| `console-loopback-tls` | `tls.crt`, `tls.key` | Certificate for the public host name, served on loopback only |
| `console-nats-credentials` | `credentials.creds` | Tenant NATS credentials for the relay, when NATS authenticates with credentials |
| `console-nats-tls` | `ca.crt`, `tls.crt`, `tls.key` | NATS client certificate, when NATS authenticates with mutual TLS |
| `console-auth-proxy` | Proxy specific | The proxy's client secret and cookie secret |
| `console-provider-oauth` | `provider-oauth.toml` and its key files | Optional personal provider OAuth policy |
| `console-tls` | `tls.crt`, `tls.key` | Ingress certificate, when ingress is enabled |

A self-signed certificate is enough for `console-loopback-tls`, because only
the proxy in the same pod connects to it. Its subject should name the public
host, for example with cert-manager and a self-signed issuer.

## Select published artifacts

The publishing workflows build the `trogonai-console` image and chart with the
same conventions as Board. Select the chart for a published `main` commit:

```sh
: "${CONSOLE_RELEASE_COMMIT:?Set the published full commit SHA}"
: "${CONSOLE_CHART_DIGEST:?Set the published chart manifest digest}"
CONSOLE_CHART_VERSION="0.0.0-sha-${CONSOLE_RELEASE_COMMIT}"
CONSOLE_CHART_REF="oci://ghcr.io/trogonstack/charts/trogonai/trogonai-console:${CONSOLE_CHART_VERSION}@${CONSOLE_CHART_DIGEST}"
helm show chart "${CONSOLE_CHART_REF}"
```

The published chart pins
`ghcr.io/trogonstack/images/trogonai/trogonai-console:<commit>@sha256:<digest>`
for the same commit. When rendering a source checkout, supply
`serviceImage.tag` and `serviceImage.digest` yourself.

## Configure

Copy `devops/helm/charts/trogonai-console/values.example.yaml` into an operator
values file, such as `console-values.yaml`, and replace the example values:

```yaml
console:
  publicUrl: https://console.example.com
  tls:
    existingSecret: console-loopback-tls
  board:
    upstreamUrl: http://board-trogonai-board.board.svc:8080
relay:
  tenant: TENANT_ACCOUNT
  oidc:
    issuer: https://identity.example.com
    proxyAudience: console
  nats:
    url: tls://nats.example.com:4222
    credentialsSecret:
      name: console-nats-credentials
      key: credentials.creds
authProxy:
  image:
    repository: quay.io/oauth2-proxy/oauth2-proxy
    tag: v7.12.0
    digest: sha256:<published digest>
  args:
    - --http-address=0.0.0.0:4180
    - --provider=oidc
    - --oidc-issuer-url=https://identity.example.com
    - --client-id=console
    - --redirect-url=https://console.example.com/oauth2/callback
    - --upstream=https://127.0.0.1:8443/
    - --ssl-upstream-insecure-skip-verify
    - --pass-host-header=true
    - --pass-authorization-header=true
    - --email-domain=*
  envFrom:
    - secretRef:
        name: console-auth-proxy
ingress:
  enabled: true
  className: nginx
  host: console.example.com
  tlsSecretName: console-tls
```

The chart enforces these rules and refuses to render otherwise:

- `console.publicUrl` is an `https` origin with no path or trailing slash, and
  `ingress.host` is its host.
- `authProxy.image` is pinned by digest.
- `console.listenPort`, `relay.port` and `authProxy.containerPort` differ.
- Exactly one NATS identity is set: `relay.nats.credentialsSecret.name` or
  `natsTLS.existingSecret`.
- `relay.oidc.issuer` is an `https` URL.

### Point the Console at Board

`console.board.upstreamUrl` is the Board gateway origin. Plain `http` is
allowed for in-cluster Service names. When another origin serves the terminal
WebSocket, set `console.board.terminalUpstreamUrl`; otherwise the Console uses
`upstreamUrl` for it. Leaving `upstreamUrl` empty keeps the Board area off, and
the Console says Board is not configured.

### Authenticate to NATS with a client certificate

Clear the credentials Secret name and name a Secret holding `ca.crt`,
`tls.crt` and `tls.key`:

```yaml
relay:
  nats:
    credentialsSecret:
      name: ""
natsTLS:
  existingSecret: console-nats-tls
  mountPath: /var/run/console/nats-tls
```

### Enable personal provider sign-in

To let people connect their own provider accounts in Provider settings, name a
Secret holding the provider OAuth policy. The chart mounts the whole Secret at
`relay.providerOAuth.mountPath`, so the policy can name its key files there:

```yaml
relay:
  providerOAuth:
    existingSecret: console-provider-oauth
    key: provider-oauth.toml
```

## Install

```sh
helm template console "${CONSOLE_CHART_REF}" --namespace console \
  --values console-values.yaml

helm upgrade --install console "${CONSOLE_CHART_REF}" --namespace console \
  --values console-values.yaml --wait --timeout 10m

kubectl --namespace console rollout status deployment/console-trogonai-console --timeout=10m
```

Every container runs as UID and GID 65532 with a read-only root filesystem,
dropped capabilities and no Kubernetes API token. The `console` and `relay`
containers have exec probes that call each process on loopback. Network
policies must allow the pod to reach the issuer, NATS and the Board Service.

## Verify

1. Open `https://console.example.com`. The proxy asks you to sign in, then the
   Console opens Board at `/boards`.
2. Open a board and an issue. A `401` from Board means Board does not accept
   the proxy audience; check `board.oidc.acceptedAudiences` and the issuer.
3. Open a worker terminal. It connects through `/v1/ws`.
4. Open Provider settings from the header. It loads through the relay.

If the Console shows "Board is not configured for this Console", set
`console.board.upstreamUrl`.

## Operate and upgrade

The chart runs one replica with the `Recreate` strategy, so an upgrade
interrupts sessions briefly. Configuration changes roll the pod through a
checksum. After rotating a Secret, restart the Deployment:

```sh
kubectl --namespace console rollout restart deployment/console-trogonai-console
```

Upgrade Board and the Console from the same published commit when a release
changes the Board API the Console forwards.
