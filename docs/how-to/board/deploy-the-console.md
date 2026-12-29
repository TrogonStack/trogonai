# Deploy the Console with Board

People sign in to the Console once and open Board at `/boards`. The
Console web server accepts HTTPS. Its Rust relay handles the OIDC
callback, keeps the ID token in memory and gives the browser an opaque
session cookie. Board verifies the token and checks project permissions
on each request.

The Console chart installs the web server and its relay from one image.
Deploy Board, NATS and your identity provider separately. Direct sign-in
needs no authentication proxy. If your organization runs one, follow
[Use a trusted proxy](#use-a-trusted-proxy) before upgrading.

## Prepare Board and the OIDC client

1. [Deploy Board](/how-to/board/deploy-on-kubernetes) behind its private
   Service. Use the same tenant and exact HTTPS issuer for Board and the
   Console. Both workloads must trust the issuer's certificate.
1. Register a public OpenID Connect client. Set its only redirect URI to
   `https://console.example.com/auth/callback`, using your own hostname.
   The issuer must advertise authorization code flow and S256 PKCE.
   The authorization, token and JWKS endpoints must share its HTTPS origin.
1. Restrict access to the client at your identity provider. By default,
   anyone who can obtain a valid ID token through this client can sign in.
   Grant Board membership and project permissions separately.
1. For a new Board dedicated to the Console, set `board.oidc.audience`
   to the Console client ID and leave `board.signIn.mode` empty. This
   works with single-audience ID tokens that omit the authorized party
   (`azp`). See
   `devops/helm/charts/trogonai-board/values.console-oidc.example.yaml`.

On an existing Board, keep the primary audience and add the Console client
ID to `board.oidc.acceptedAudiences`. When Board accepts a token solely
through an additional audience, it also requires a matching `azp`.
Check that your issuer includes it before upgrading.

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
    issuer: https://identity.example.com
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
- `relay.oidc.clientId` selects direct sign-in. Set it to the public client ID.
- `console.board.upstreamUrl` enables Board alongside Provider settings.
  Hosted direct sign-in leaves the sandbox terminal off. It never grants
  a shared sandbox key to everyone who can sign in.
- To enable personal provider connections, set
  `relay.providerOAuth.existingSecret` to a Secret containing
  `provider-oauth.toml` and its callback keys.

### Restrict direct sign-in

The relay verifies the ID token's signature, issuer, audience, subject,
expiry and nonce. It checks `azp` when present and requires it for multiple
audiences. By default it requests only the `openid` scope.

To limit access further, set either or both options under `relay.oidc`.

- `requiredClaim: groups=console-users` requires an additional top-level
  claim in the ID token. Its value must be the exact string `console-users`
  or a string array containing that entry. Configure your issuer to include
  the claim in the ID token and restrict who can change it.
- `requireVerifiedEmail: true` requests the `email` scope and requires a
  nonblank `email` and the boolean `email_verified: true` in the ID token.

### Example with Keycloak

To restrict sign-in by client role and verified email, download the
[example client](/oidc/keycloak-client.example.json), change the redirect
URI and select **Clients** → **Import client** in your realm. Create the
`console-user` role on the `console` client and assign it to the people or
groups who should have access. The example maps client roles to the
`console_roles` ID token claim. Use your realm's issuer in both releases
and set these Console values.

```yaml
relay:
  oidc:
    issuer: https://identity.example.com/realms/trogonai
    clientId: console
    requiredClaim: console_roles=console-user
    requireVerifiedEmail: true
```

### Optionally route Board RPCs over NATS

The browser keeps using same-origin ConnectRPC over HTTPS. To route unary
Board RPCs over NATS, configure the Console web server as shown below.
Keep `console.board.upstreamUrl` set for REST calls. The Console never
retries a NATS call over HTTP because a timed-out write may already have
succeeded.

Use a trusted NATS account where only Board responders can receive these
requests. Each request carries the caller's bearer token. Give the Console
its own credentials, separate from the relay. Allow publishing only to
approved Board subjects such as `trogonai.board.v1alpha1.GetBoard`. Never
grant `trogonai.board.v1alpha1.NarrowHandle`. Choose a private inbox prefix
of the form `_INBOX.<principal>` and allow subscriptions only to
`<prefix>.>`.

Create a Secret named `console-board-nats` with a `credentials.creds` key.
Add these top-level values to `console-values.yaml`. Use your own inbox
prefix and a `tls://host:port` URL without credentials or a path.

```yaml
extraEnv:
  - name: TROGONAI_BOARD_NATS_URL
    value: tls://nats.example.com:4222
  - name: TROGONAI_BOARD_NATS_CREDS_FILE
    value: /var/run/console/board-nats/credentials.creds
  - name: TROGONAI_BOARD_NATS_INBOX_PREFIX
    value: _INBOX.console-board
extraVolumes:
  - name: board-nats
    secret:
      secretName: console-board-nats
      defaultMode: 0440
extraVolumeMounts:
  - name: board-nats
    mountPath: /var/run/console/board-nats
    readOnly: true
```

Use absolute file paths. For a private CA, add `ca.crt` to the Secret and
set `TROGONAI_BOARD_NATS_CA_FILE` to `/var/run/console/board-nats/ca.crt`.

By default, `Tail` still uses `console.board.upstreamUrl`. Run
`mise run check:board-connect-nats` from the repository root to test the
TypeScript client against the Rust responder on a disposable NATS server.
Upgrade every Board responder to send `grpc-status: 0` on successful
stream completion before enabling NATS for `Tail`. Then allow publishing
to `trogonai.board.v1alpha1.Tail` and set `TROGONAI_BOARD_NATS_TAIL` to
`"true"` in `extraEnv`.

To return all Board RPCs to the HTTP upstream, remove the
`TROGONAI_BOARD_NATS_*` entries and the `board-nats` volume and mount,
then upgrade the Console release. Partial configuration prevents the
Console from starting.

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
egress to the identity provider, Board and NATS.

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
the exact issuer and accepted audience without contacting the issuer or the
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
   Select **Sign in**. An account with access should return to Board.
   In the browser's network panel, check that
   `POST /auth/session` returns `204`.
1. Check that the person can open a permitted board and cannot open a
   project without a grant. For a Board `401`, check the issuer, audience
   and `azp`.
1. The session ends when the ID token expires or after one hour, whichever
   comes first. Sign in again to start a new session.
1. Sign out. The Console revokes its session and `POST /auth/session`
   returns `401`. Sign out of your identity provider separately before
   leaving a shared device.
1. For each sign-in restriction you enabled, try an account that fails
   that check. It should return to sign-in without a Console session.

## Use a trusted proxy

Deploy the proxy separately and point the public hostname at it. The
proxy owns login, session renewal and logout. The Console accepts requests
from the proxy over mutual TLS and verifies the forwarded token.

For an upgrade from the bundled proxy, move its configuration and credentials
to its own release first. Remove `authProxy` and `extraContainers` from
the Console values. Keep your existing issuer and audience. Replace
`relay.oidc.clientId` with `relay.oidc.proxyAudience` and add the proxy CA.
Move any sign-in restrictions to the proxy and remove `requiredClaim`
and `requireVerifiedEmail` from the Console values.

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
- Enforce your access policy at the proxy. Strip incoming
  authorization headers and forward one signed bearer token that the relay
  and Board both accept. Keep discovery public and credential-free.
- Restrict `GET /oauth/logout` and any native proxy sign-out endpoints to
  same-origin requests. After signing in, check that `GET /auth/session`
  returns `external: true`. A request to that endpoint without the proxy
  certificate must fail even with a valid bearer token.

## Opt in to a single Team host

Leave `teamHost.enabled` false unless this Console should serve Agent teams.
When enabled, the chart adds one `trogon-team-rpc` container that listens only
on loopback, enables the `teams` dashboard feature, and sets
`TROGONAI_TEAMS_UPSTREAM_URL` to that address. The Service and Ingress never
expose the Team listener. Pin a separate Team host image with
`teamHost.image.repository`, `tag` and `digest`. Supply deployment-specific
`tenant`, `project`, `issuer` and `audience`, plus Agent registry stream
settings and a NATS identity that is distinct from the Console relay.

Leave `teamHost.manageMembership` false for read-only rosters. Setting it
to true enables the `team-membership` dashboard feature and starts the Team
host with `--manage-team-membership`. Project administrators can then create
Teams and add or remove registered Agents through the signed Console.

Managed peers always pass `--require-session-assignments` and need a vault key
Secret for `TROGONAI_PEER_VAULT_KEY_HEX`. Leave
`teamHost.managedPeers.requireRuntimeInventory` false unless the Team host
image supports `--require-runtime-inventory`. When true, the host reads live
`TEAM_DIRECTORY` and `TEAM_ACP_SESSIONS` entries. Separate authenticated
provisioners own those writes. Leave
`teamHost.managedPeers.sessionToolPermissions` false unless the Team host
image supports `--session-tool-permissions`. When true, the chart also
requires managed peers and an explicit `requireRuntimeInventory`, and it
passes `--session-tool-permissions` only to the Team host. Session review
(`sessionInput`) and delivery policy never imply that flag. Separate
authenticated provisioners own writes to the protected
`TEAM_TOOL_OPERATIONS` and `TEAM_TOOL_GRANTS` KV buckets; the host reads
them only. One-use decisions live in the JetStream history
`TEAM_TOOL_PERMISSION_<hex tenant>`. The chart does not change Deployments
or credentials for those stores. Managed work is optional and requires the
Agent configuration stream, prefix and minimum replica settings. Keep one
replica with `Recreate` so two hosts never overlap on the same tenant
account. See [Serve Team rosters](/how-to/serve-team-rosters) for broker
grants and host flags.

To diagnose delivery during a handoff, use a Team host image that supports
`--trace-handoffs` and set `teamHost.managedPeers.traceHandoffs` to `true`.
The `team-host` container logs [confirmed stages](/how-to/serve-team-rosters#trace-delivery-and-work-separately)
without message text or identifiers. Tracing defaults to off. These logs
require an enabled Team host with managed peers. Session assignment checks
stay on when tracing is off. Runtime inventory checks and Session tool
permission decisions stay off unless you opt in.

## Operate and upgrade

The chart runs one replica with the `Recreate` strategy, so an upgrade
interrupts sessions briefly. Configuration changes roll the pod through a
checksum. After rotating a Secret, restart the Deployment:

```sh
kubectl --namespace console rollout restart deployment/console-trogonai-console
```

Upgrade Board and the Console from the same published commit when a release
changes the Board API the Console forwards.

When rotating issuer keys, publish each new signing key under a unique
key ID (`kid`) before signing tokens with it. Keep the previous public key
available until all tokens signed with it have expired. Reusing a key ID
can cause verifiers with a cached public key to reject new tokens.
