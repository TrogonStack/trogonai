# Deploy the Console with Board

Deploy the Console as the browser home of Board using the `trogonai-console`
Helm chart. People open one hostname, such as `https://console.example.com`,
and reach Board under `/boards`. The Console server forwards Board requests and
the terminal WebSocket to a Board gateway deployed with the `trogonai-board`
chart, as [ADR#0117](../../adr/0117-board-ui-is-a-console-feature-area.md)
describes.

The chart mounts `/app/dashboard.toml` with Provider settings enabled. It
enables Board when you supply `console.board.upstreamUrl`. The image alone
starts with all modules disabled.

## Before you start

- Deploy Board by following [Deploy Board on Kubernetes](/how-to/board/deploy-on-kubernetes).
  The Console reaches it through its in-cluster Service, so Board does not need
  its own ingress.
- Prepare the OIDC issuer Board trusts. The Console must use the same issuer.
- Choose the public origin, such as `https://console.example.com`.
- Use the pinned oauth2-proxy image in the Console example for Keycloak, or
  configure a custom authenticating proxy for another issuer.

## How the pod fits together

Only the authenticating proxy listens on the pod address.

| Container | Image | Listens on | Role |
| --- | --- | --- | --- |
| `auth-proxy` | oauth2-proxy or your custom proxy | Pod address, `authProxy.containerPort` (4180) | Signs people in and forwards to the Console |
| `console` | `trogonai-console` | `https://127.0.0.1:8443` | Serves the web app and forwards Board requests |
| `relay` | `trogonai-console` | `http://127.0.0.1:8316` | Serves provider settings over the tenant's NATS account |

The Console server accepts only loopback requests whose `Host` matches the
public origin, so the proxy is the only way in. The Console runs in
`trusted-proxy` mode. The relay and Board independently verify the signed
token that the proxy forwards. The chart sets this mode on both Console
processes. Direct sign-in in the Console server works only for loopback origins.

## Register the Console in Keycloak

Use the realm's exact issuer from OIDC discovery. The examples use
`https://identity.example.com/realms/trogonai`. The proxy, relay and Board
must all reach this URL over HTTPS and trust the issuing CA.

1. Create an OpenID Connect client named `console` with client authentication
   and standard flow enabled. Require S256 PKCE. Disable implicit flow, direct
   access grants and service accounts.
1. Register only `https://console.example.com/oauth2/callback` as a valid
   redirect URI, substituting your public origin. The proxy owns the callback.
1. Create the client role `console-user`. Grant it to the people or groups
   allowed to sign in. Require a verified email address. Make sure the
   `email`, `profile` and `roles` client scopes are available.
1. Include the client roles under `resource_access.console.roles` in the
   access token. Use an audience mapper to include `console` in the access
   and ID tokens. The ID token must also name `console` in `azp`. The
   proxy checks the client role and forwards the ID token to the
   Console. Board checks `azp` when it accepts an additional audience.
1. Store the client secret and a separate random 32-byte cookie key in the
   Secret named by `authProxy.keycloak.existingSecret`. Use the keys listed
   under [Provision Secrets](#provision-secrets).

The role grants entry to the Console. Grant Board access and project
permissions separately. Keep Board behind its private Service and restrict
access to trusted workloads.

### Route Keycloak traffic through your HTTPS ingress

Keep `ingress.enabled` false for Keycloak. Route the public host through
your HTTPS ingress to the `http` port of the Console ClusterIP Service.
Restrict access to the Service to that ingress.

The browser signs out at `/oauth/logout`. Allow only a same-origin GET
without a query string and forward it internally to `/oauth2/sign_out`.
Block direct requests to both `/oauth2/sign_out` and `/oauth2/sign_in`.
Both can clear the session cookie before the Console sees the request.
The sign-in form at `/` uses `/oauth2/start`.

For an existing NGINX ingress, add these locations to the Console host's
HTTPS server. Adjust the origin and Service name for your release. Keep the
usual route for all other traffic, including the callback and WebSockets.

```nginx
location ^~ /oauth2/sign_ { return 403; }

location = /oauth/logout {
    if ($request_method != GET) { return 403; }
    if ($request_uri != /oauth/logout) { return 403; }
    if ($http_sec_fetch_site != same-origin) { return 403; }
    if ($http_origin !~ "^(https://console[.]example[.]com)?$") { return 403; }
    proxy_set_header Host $http_host;
    proxy_set_header X-Auth-Request-Redirect /;
    proxy_pass http://console-trogonai-console.console.svc.cluster.local/oauth2/sign_out;
}
```

### Use a custom proxy

Leave `authProxy.keycloak.enabled` off to supply your own pinned image,
arguments and environment. The proxy must verify the user,
replace incoming credentials with one signed bearer token,
preserve the public Host and Origin, and forward HTTP and WebSocket traffic
to `https://127.0.0.1:8443`. Restrict `GET /oauth/logout` and any other
logout route to same-origin requests. Expose an unauthenticated health
endpoint (`/ping` by default). The loopback certificate can use a private CA.

## Let Board accept the Console token

For a new deployment, merge the settings in
`devops/helm/charts/trogonai-board/values.console-keycloak.example.yaml` into
your Board values. Keep the primary Board audience and any existing grants
when adding the Console client. The Console handles browser login, so leave
`board.signIn.mode` empty on the private Board service.

```yaml
board:
  oidc:
    issuer: https://identity.example.com/realms/trogonai
    audience: board
    acceptedAudiences:
      - console
```

Board derives caller IDs from the tenant, issuer and subject. Switching an
existing Board to a new issuer changes those IDs. Migrate memberships and
permissions before switching, or validate against an isolated Board first.

## Provision Secrets

Create these Secrets through your secret manager before installing. The chart
references them and creates no credentials.

| Secret | Key | Content |
| --- | --- | --- |
| `console-loopback-tls` | `tls.crt`, `tls.key` | Certificate for the public host name, served on loopback only |
| `console-nats-credentials` | `credentials.creds` | Tenant NATS credentials for the relay, when NATS authenticates with credentials |
| `console-nats-tls` | `ca.crt`, `tls.crt`, `tls.key` | NATS client certificate, when NATS authenticates with mutual TLS |
| `console-auth-proxy` | `OAUTH2_PROXY_CLIENT_SECRET`, `OAUTH2_PROXY_COOKIE_SECRET` | Confidential client secret and cookie encryption key |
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

Copy `devops/helm/charts/trogonai-console/values.example.yaml` to
`console-values.yaml`. Replace the tenant, origins, Service addresses and
Secret names. Keep the pinned proxy image from the example. For Keycloak,
the chart generates the proxy options from the following values.

```yaml
console:
  publicUrl: https://console.example.com
relay:
  oidc:
    issuer: https://identity.example.com/realms/trogonai
    proxyAudience: console
authProxy:
  keycloak:
    enabled: true
    existingSecret: console-auth-proxy
    clientRole: console-user
```

Keep `authProxy.command`, `args`, `env` and `envFrom` empty in this mode.
The chart derives the callback from `console.publicUrl`. Use a distinct
port for each listener and configure exactly one NATS identity through a
credentials file or client certificate.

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

From the repository root, check the final Helm values before upgrading
either release. Pass one merged values file per release. The command checks
the exact issuer and accepted audience without contacting Keycloak or the
cluster. It rejects Board `extraEnv` entries that conflict with `board.oidc`
or read those settings from external sources. Give unrelated `extraEnvFrom`
imports a prefix such as `OTEL_` so they cannot override `BOARD_OIDC_*`.

```sh
mise run console:verify-board-oidc --console-values console-values.yaml --board-values board-values.yaml
```

Upgrade Board first, then install the Console.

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

1. In a new browser session, open `https://console.example.com`. Expect
   the proxy sign-in screen. An anonymous request to `/auth/session`
   must return `401`.
1. Sign in with a verified account lacking the client role. Expect the proxy
   to deny access. Repeat with a role holder and verify `/auth/session`
   reports the expected issuer and `external: true`.
1. Open an authorized board and a worker terminal. A Board `401` calls for
   checking the issuer, audience and authorized party. Verify the same
   account cannot read a board or project without a grant.
1. Open `/oauth/logout`, `/oauth2/sign_out` and `/oauth2/sign_in` directly
   from the address bar. Expect `403` each time and confirm the session
   still works.
1. Sign out from the Console and check that `/auth/session` returns `401`
   again. The proxy clears its cookie and redirects the browser to `/`.
   The Keycloak SSO session remains active. Sign out of
   Keycloak separately before leaving a shared computer.

## Operate and upgrade

The chart runs one replica with the `Recreate` strategy, so an upgrade
interrupts sessions briefly. Configuration changes roll the pod through a
checksum. After rotating a Secret, restart the Deployment:

```sh
kubectl --namespace console rollout restart deployment/console-trogonai-console
```

Upgrade Board and the Console from the same published commit when a release
changes the Board API the Console forwards.

For a planned Keycloak rotation, publish each new signing key under a unique
key ID (`kid`) before signing tokens with it. Keep the previous public key
available until all tokens signed with it have expired. Reusing a key ID
can cause verifiers with a cached public key to reject new tokens.
