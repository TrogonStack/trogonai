# Deploy the Console with Board

People sign in to the Console once and open Board at `/boards`. The
Console web server accepts HTTPS. Its Rust relay handles the Keycloak
callback, keeps the ID token in memory and gives the browser an opaque
session cookie. Board verifies the token and checks project permissions
on each request.

This guide uses direct sign-in for a new installation. If a proxy already
owns login, keep your existing values and follow
[Use a trusted proxy](#use-a-trusted-proxy).

## Prepare Board and Keycloak

1. [Deploy Board](/how-to/board/deploy-on-kubernetes) behind its private
   Service. Use the same tenant and exact HTTPS issuer for Board and the
   Console. Both workloads must trust the issuer's certificate.
1. In `devops/helm/charts/trogonai-console/keycloak-client.example.json`,
   replace `https://console.example.com` with the Console origin. Keep the
   exact `/auth/callback` path. In your Keycloak realm, choose **Clients**
   → **Import client** and import the edited file.
1. On the `console` client, create the role `console-user` and assign it to
   the people or groups who can sign in. They need a verified email.
   Grant Board membership and project permissions separately.
1. Add `console` to `board.oidc.acceptedAudiences`. Keep the primary audience
   and existing grants. Leave `board.signIn.mode` empty. For a new release,
   see `devops/helm/charts/trogonai-board/values.console-keycloak.example.yaml`.

The import creates a public authorization-code client with S256 PKCE.
The relay checks the ID token's issuer, audience, authorized party
(`azp`), subject, expiry and nonce. It requires a verified email and the
client role in `resource_access.console.roles`. If you rename the client,
update its ID in the client definition, the role mapper, the Console
values and Board's accepted audiences.

Changing the issuer on an existing Board changes caller IDs. Migrate
memberships and permissions before any such change. Test new issuers on
an isolated Board.

## Configure the Console

Copy `devops/helm/charts/trogonai-console/values.example.yaml` to
`console-values.yaml`. Replace the example endpoints, the tenant's NATS
account public key and the names of the existing Secrets.

```yaml
console:
  publicUrl: https://console.example.com
  tls:
    existingSecret: console-tls
  board:
    upstreamUrl: http://trogonai-board:8080
relay:
  tenant: TENANT_ACCOUNT
  oidc:
    issuer: https://identity.example.com/realms/trogonai
    clientId: console
  nats:
    url: tls://nats.example.com:4222
    credentialsSecret:
      name: console-nats-credentials
```

- `console-tls` holds `tls.crt` and `tls.key` for the public DNS name.
- `console-nats-credentials` holds `credentials.creds` for the tenant relay.
  For mutual TLS instead, omit the credentials Secret and set
  `natsTLS.existingSecret` to a Secret with `ca.crt`, `tls.crt` and `tls.key`.
- `relay.oidc.clientId` selects direct sign-in. The client role defaults to
  `console-user`. Set `relay.oidc.clientRole` if you used a different name.
- `console.board.upstreamUrl` enables Board alongside Provider settings.
  Hosted direct sign-in leaves the sandbox terminal off. It never grants
  a shared sandbox key to everyone who can sign in.
- To enable personal provider connections, set
  `relay.providerOAuth.existingSecret` to a Secret containing
  `provider-oauth.toml` and its callback keys.

## Route HTTPS

Route the public hostname to the `https` port of the Console ClusterIP
Service (443). The web server listens on 8443. The relay stays on
`127.0.0.1:8316`. Preserve the public Host and Origin. Keep callback query
strings, cookies and authorization headers out of access logs.

For the chart's Ingress, set `ingress.enabled: true` and
`ingress.className`. The chart derives the host and reuses the Console TLS
Secret. Configure your controller to use HTTPS and verify the upstream
certificate against the public host name. If it cannot do that, use TLS
passthrough to the Service. Restrict pod access to the ingress and allow
egress to Keycloak, Board and NATS.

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

## Verify direct sign-in

1. Open `https://console.example.com/boards` in a new browser session.
   Select **Sign in**. A verified account with the client role should
   return to Board. In the browser's network panel, check that
   `POST /auth/session` returns `204`.
1. Check that the person can open a permitted board and cannot open a
   project without a grant. For a Board `401`, check the issuer, audience
   and `azp`.
1. The session ends when the ID token expires or after one hour, whichever
   comes first. Sign in again to start a new session.
1. Sign out. The Console revokes its session and `POST /auth/session`
   returns `401`. Keycloak's SSO session remains active. Sign out of
   Keycloak too before leaving a shared device.
1. In separate sessions, try an account without the role and an account
   without a verified email. Both should return to the sign-in page
   without a Console session.

## Use a trusted proxy

Use `devops/helm/charts/trogonai-console/values.proxy.example.yaml` for
an existing oauth2-proxy deployment. Set `relay.oidc.proxyAudience` in
place of `relay.oidc.clientId`. The Service sends HTTP to the proxy on
port 4180. Both the Console and relay listen on loopback.

Keep the confidential Keycloak client, its exact `/oauth2/callback` redirect,
S256 PKCE, verified email and the client role in the access token. Set
`authProxy.keycloak.existingSecret` to the Secret containing
`OAUTH2_PROXY_CLIENT_SECRET` and `OAUTH2_PROXY_COOKIE_SECRET`. The proxy
checks the role and forwards the ID token. Board and the relay must
accept that token's issuer and audience. Confirm `GET /auth/session`
returns `external: true` after login.

### Restrict proxy logout at the ingress

Keep `ingress.enabled` false for oauth2-proxy. Route the public host through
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
