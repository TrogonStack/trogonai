# Deploy the Console with Board

People sign in to the Console once and open Board at `/boards`. The
Console web server accepts HTTPS. Its Rust relay handles the Keycloak
callback, keeps the ID token in memory and gives the browser an opaque
session cookie. Board verifies the token and checks project permissions
on each request.

The Console chart installs the web server and its relay from one image.
Deploy Board, NATS and your identity provider separately. Direct sign-in
needs no authentication proxy. If your organization runs one, follow
[Use a trusted proxy](#use-a-trusted-proxy) before upgrading.

## Prepare Board and Keycloak

1. [Deploy Board](/how-to/board/deploy-on-kubernetes) behind its private
   Service. Use the same tenant and exact HTTPS issuer for Board and the
   Console. Both workloads must trust the issuer's certificate.
1. Register a public OpenID Connect client in your realm. Enable the
   authorization code flow with S256 PKCE. Set the exact redirect URI to
   `https://console.example.com/auth/callback` using your own hostname.
   To start from an example, edit the redirect in the source file
   `devops/helm/charts/trogonai-console/keycloak-client.example.json` and
   choose **Clients** → **Import client** in Keycloak.
1. On the `console` client, create the role `console-user` and assign it to
   the people or groups who can sign in. They need a verified email.
   Grant Board membership and project permissions separately.
1. Add `console` to `board.oidc.acceptedAudiences`. Keep the primary audience
   and existing grants. Leave `board.signIn.mode` empty. For a new release,
   see `devops/helm/charts/trogonai-board/values.console-keycloak.example.yaml`.

Include the email scope by default and map the client roles into the ID
token. The example includes these settings. The relay checks the ID token's issuer, audience, authorized party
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

## Route HTTPS for direct sign-in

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

Deploy the proxy separately and point the public hostname at it. The
proxy owns login, session renewal and logout. The Console accepts requests
from the proxy over mutual TLS and verifies the forwarded token.

For an upgrade from the bundled proxy, move its configuration and credentials
to its own release first. Remove `authProxy` and `extraContainers` from
the Console values. Keep your existing issuer and audience. Replace
`relay.oidc.clientId` with `relay.oidc.proxyAudience` and add the proxy CA.
The following fields change in the example above.

```yaml
console:
  tls:
    proxyCASecret: console-proxy-ca
relay:
  oidc:
    proxyAudience: console
```

- Put the CA certificate in `ca.crt` in that Secret. Use a CA dedicated
  to the proxy's client certificates. Keep the client private key on the
  proxy. The Console still needs its own `console.tls.existingSecret`.
- Leave the Console ingress disabled. Route the proxy to the Console's
  private HTTPS Service on port 443. Present the proxy client certificate,
  verify the server certificate against the public hostname and preserve
  the original Host and Origin for HTTP and WebSockets.
- Require a verified email and the client role at the proxy. Strip incoming
  authorization headers and forward one signed bearer token that the relay
  and Board both accept. Keep discovery public and credential-free.
- Restrict `GET /oauth/logout` and any native proxy sign-out endpoints to
  same-origin requests. After signing in, check that `GET /auth/session`
  returns `external: true`. A request to that endpoint without the proxy
  certificate must fail even with a valid bearer token.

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
