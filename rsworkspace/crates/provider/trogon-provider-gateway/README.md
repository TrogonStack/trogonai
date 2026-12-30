# LLM Gateway and Model Access commands

Use `trogonai-llm-gateway serve` to run the standalone LLM Gateway.
The `trogon-provider-gateway` executable hosts the Console relay,
operator commands and NATS adapters for [Model Access](../trogon-model-access/README.md).
Its name is retained for deployment compatibility. The separate
[webhook gateway](../../platform/trogon-gateway/README.md) handles inbound
events only and has no role in provider enrollment, validation or inference.

The default `trogon-provider-gateway` listener serves operational endpoints. For a managed
personal account, [run the standalone LLM Gateway](#run-the-standalone-llm-gateway).
For the Compose demo, [run Codex CLI through the local LLM Gateway](#run-codex-cli-through-the-local-llm-gateway).
For Claude Code
on your own computer, see [Route Claude CLI through Model Access](#route-claude-cli-through-model-access).
The `model-request` command
runs one operator-scoped OpenAI Responses stream through an active Provider
Connection and the native secrets exchange.

## Audience and listener

The service serves the **Private** audience only. It has no Public audience, edge
route or debug port. Deployments must authenticate calling workloads through mesh
mTLS or workload identity before application routes are introduced. The process
does not provide workload authentication itself.

### Console authentication modes

`serve-provider-console` has one explicit authentication boundary. The mode
determines who owns browser login and which credential reaches each request.

| Mode | Required flags | Browser session | Accepted credential |
| --- | --- | --- | --- |
| `direct-oidc` | `--client-id` | The Console owns the PKCE, nonce, callback and opaque session cookie | The ID token obtained by the Console |
| `trusted-proxy` | `--proxy-audience` | The ingress owns login and the Console exposes the verified external session | `Authorization: Bearer` from the trusted OIDC ingress |
| `jwt-only` | `--proxy-audience` | None. Login, logout and session discovery are absent | `Authorization: Bearer` on every protected request |

All modes require `--issuer`, `--origin` and `--tenant`. `--client-id` and
`--proxy-audience` are mutually exclusive. The Console never accepts identity
headers such as `X-Forwarded-User` as authentication. `trusted-proxy` and
`jwt-only` discover the issuer's JWKS and verify issuer, audience, subject,
expiry and tenant binding before a request reaches the relay.

In `direct-oidc` mode, restrict client access at the identity provider.
By default the relay requests only `openid`. To require an additional
ID-token claim, use `--require-claim groups=console-users`. The value must
match a string or an entry in a string array exactly. To request the
`email` scope and require a verified email, use `--require-verified-email`.
The [Console deployment guide](../../../../docs/how-to/board/deploy-the-console.md)
covers client registration and Board audience checks.

Outside Helm, set `TROGONAI_CONSOLE_AUTH_MODE=direct-oidc` for the web
server and `pnpm run serve:relay`. Set `VITE_PROVIDER_CONSOLE_ORIGIN` to
the public HTTPS origin and `TROGONAI_CONSOLE_LISTEN_PORT` to the web
server's port, such as `8443`. The web server listens on all IPv4 interfaces.
The relay stays on loopback. Set `OIDC_ISSUER` and `OIDC_CLIENT_ID` for the
wrapper. Use `OIDC_REQUIRED_CLAIM` and `OIDC_REQUIRE_VERIFIED_EMAIL=true`
for the optional checks above. Hosted deployments need
`PROVIDER_OAUTH_POLICY` only for personal provider connections.

In `trusted-proxy` mode, the relay accepts application requests only from
`127.0.0.1`. It checks the TCP peer address and ignores forwarding headers
when deciding whether to trust the connection. Run the Console web server
in the same network namespace as the relay.

For `direct-oidc`, the verifier caches signing keys for five minutes and
refreshes on an unfamiliar key ID (`kid`). It rate-limits these on-demand
refreshes to one per ten seconds. Publish a new key with a distinct ID
before using it and keep the old key available until its tokens expire.

Examples:

```sh
# The Console performs the authorization-code flow.
trogon-provider-gateway serve-provider-console \
  --auth-mode direct-oidc --origin https://console.example \
  --issuer https://login.example --client-id console \
  --tenant <tenant-account> --port 8081

# An ingress performs login and forwards a bearer token.
trogon-provider-gateway serve-provider-console \
  --auth-mode trusted-proxy --origin https://console.example \
  --issuer https://login.example --proxy-audience console-api \
  --tenant <tenant-account> --port 8081

# A non-browser client presents a bearer token on every request.
trogon-provider-gateway serve-provider-console \
  --auth-mode jwt-only --origin https://console.example \
  --issuer https://login.example --proxy-audience console-api \
  --tenant <tenant-account> --port 8081
```

The public `/.well-known/trogonai-authentication` document reports `oidc`,
`trusted-proxy` or `jwt-only` so clients can select the matching flow without
guessing from unrelated flags.

The Console web app signs people in, so it works only with `direct-oidc` and
`trusted-proxy`. Use `jwt-only` for a standalone relay that serves API clients.
The `pnpm run serve:relay` wrapper does not start that mode.

HTTP/1.1 and plaintext HTTP/2 (h2c) share the same listener. The native default is
`127.0.0.1:8317`. Deployments that need a network listener must set
`TROGON_PROVIDER_GATEWAY_HOST=0.0.0.0` (or an appropriate IPv6 address). Name the
container and Service ports `private`; use `appProtocol: kubernetes.io/h2c` for a
plaintext HTTP/2 Service. Mesh policy, NetworkPolicy and Kubernetes probes belong
to deployment configuration.

## Configuration

Precedence, from lowest to highest: defaults, TOML selected by `--config`,
environment variables, CLI flags. Unknown TOML fields are rejected. Effective
host and port values are validated after applying overrides.

| Setting | TOML field | Environment variable | CLI flag | Default |
| --- | --- | --- | --- | --- |
| Bind IP address | `host` | `TROGON_PROVIDER_GATEWAY_HOST` | `--host` | `127.0.0.1` |
| TCP port | `port` | `TROGON_PROVIDER_GATEWAY_PORT` | `--port` | `8317` |

The host must be an IP address. Port `0` requests an ephemeral port; the selected
address appears in the startup log.

```toml
host = "127.0.0.1"
port = 8317
```

```sh
cargo run -p trogon-provider-gateway -- --config gateway.toml
```

## Operational endpoints

| Path | Ready | Draining |
| --- | --- | --- |
| `/-/liveness` | `200` | `200` |
| `/-/readiness` | `200` | `503` |

GET and HEAD return status only, without a response body or dependency calls.
Readiness changes before graceful shutdown starts draining in-flight requests.
Operational paths are unauthenticated and create no server spans. The server
stops accepting connections when draining starts. `/`, `/healthz`, `/metrics`,
inference and management paths return `404`.

## Run the standalone LLM Gateway

Use `trogonai-llm-gateway serve` to serve one managed personal account on IPv4 loopback.
The client sends native Messages or streaming Responses requests to the gateway.
The gateway signs each request for the Connector relay. The relay obtains
credentials from the broker and sends the request to the approved provider.
The gateway runs independently of the Harness, agent Session and Claude CLI.

### Test locally without a provider account

From the repository root, run the process test to start the gateway with
temporary TLS NATS history and a simulated HTTPS relay. The test checks
client authentication, native streaming, token counts, Responses grant
recovery on restart and shutdown after account disconnect. It shuts down
its local services when it finishes.
It makes no provider calls and does not exercise the deployed OAuth broker.

```sh
mise exec -- bazel test --test_output=errors --test_arg=standalone_binary \
  //rsworkspace/crates/provider/trogon-provider-gateway:trogon-provider-gateway_process_test
```

### Check Console recovery on this computer

Start Docker and install the web dependencies. The task brings its own OpenBao
(`bao`) and `mkcert`, and creates a CA for `mkcert` if you have none. CI runs it
in the `Docker execution tests` job. Run this from the repository root.

```sh
mise run check:provider-console
```

The check builds the Console in a temporary directory. It uses separate
loopback ports and leaves any existing Console running. A local OAuth
issuer assigns the first client ID, verifies PKCE and signs the account
identity. Secrets checks the signature, issuer, audience and nonce before
pinning the client and subject. Only the initiating Console session can
redeem the loopback receipt. The check rejects missing or conflicting
registration choices, a reconnect without a saved registration and a
request for a different account before redirecting the browser.

The same grant enters the credential broker through a local promotion
fixture. OpenBao holds the sealed credentials. JetStream records the
connection and credential history. The Connector relay obtains a fresh
credential from the broker for model discovery. A test upstream verifies
the rotated credential on discovery and on prompts through the standalone
gateway. The check restarts the Console, gateway and broker with the stores
running. It requires a fresh Console login and checks that there was one
provider exchange and one refresh across both sessions. It also checks
owner isolation and disconnect. A separate broker regression checks
recovery and withdrawal.

#### Check a real ChatGPT account

On a single-user development machine, run the following command and
approve the browser prompt with your Personal ChatGPT account. On macOS
the check opens the page. On other platforms open the local URL printed
by the command within five minutes.

```sh
TROGONAI_LIVE_CHATGPT=discovery mise run check:provider-console
```

This opt-in check uses the existing deployment settings and defaults to
Personal. For Work, run
`TROGONAI_CHATGPT_SLOT=work TROGONAI_LIVE_CHATGPT=discovery mise run check:provider-console`.
Each account has its own registration. If OpenAI reports
`3p_login_workspace_scope_denied`, confirm you selected the account that
owns the saved registration. [OpenAI binds it to the original workspace](https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions).
A different workspace needs its own registration. The approval page names
the selected account and says whether approving creates a new registration.
The check never switches accounts or replaces a saved registration.
If the browser stays on a provider error page, the check times out after
about five minutes. Only a returned OAuth error can confirm a workspace
denial to the Console.

The check reuses the selected registration where available. It reads only
registration metadata from the local installation. It saves a new registration
only after identity verification. The browser grants fresh access directly to
the disposable backend. Its relay grant allows only
`GET https://api.openai.com/v1/models`.
The live check sends no prompt and does not force a refresh.

Both checks use temporary tenant and project authorities, an in-memory
relay journal and local services. The live page creates a one-time local
test owner. The checks remove temporary custody and connection data on
exit. A saved registration and any provider-side consent remain. Hosted
Console deployments still need their configured identity and permission
services.

### Prepare the deployment

- Connect the person's OAuth account through [Provider Settings](#enable-personal-oauth).
  Record its Connector project, connection ID, stream revision and ProviderApp.
  Use an active user account with a verified fingerprint, account claim and
  a single OAuth credential binding.
- Register the gateway replica and its Ed25519 confirmation key. Configure
  the relay's `llm_gateway_keys` with the approved `principal` and `public_jwk`.
  Keep Session keys in `confirmation_jwks`. The relay reads these registrations
  at startup. Update the snapshot and restart it when keys change. Set the
  relay's `tenant` to the hierarchy node and `broker.tenant_account` to the
  corresponding NATS account when those identifiers differ.
- Have the owner authorize the exact connection for `LLM_GATEWAY` and
  `MODEL_INFERENCE`. Use HTTP proxy mode and
  [the model SSE profile](../../../../docs/reference/connector-http-transport.md#model-sse-profile).
  Allow POST for each required path in the release and permit. Configure the
  workload's egress permission for the same provider host and port.
- Issue an activated grant through Connector control. The deployment must
  implement `ModelInferenceAccess` for current registration and owner access,
  use `ModelInferenceGrantAuthority`, and renew the grant before its deadline
  (at most 300 seconds). Grant writing belongs to the control service.
- Start the broker with `SecretsService::run_with_gateway_stored_oauth`,
  live personal project access, and configured custody and refresh inputs.
  For a registered public client, a deployment host can instead run
  `SecretsService::run_with_gateway_public_oauth` to serve protected code
  exchange and refresh together. Supply the live project authority,
  stage promotion context and identity probe sealer. For custom exchange
  adapters use `SecretsService::run_with_gateway_stored_oauth_and_exchange`.
  The default Secrets binary lacks those deployment adapters. The gateway
  cannot enroll an account or refresh OAuth on its own.
- Configure authenticated TLS access to the tenant's NATS deployment with
  `NATS_URL`, `NATS_CA` and the workload's authentication settings. Allow
  protected history reads, filtered consumer creation, fetch and cleanup,
  and metadata access to the named streams and KV buckets. Keep grant and
  connection writes out of the gateway identity.

### Start the listener

Give the client a separate random 32-byte bearer encoded as unpadded
base64url. Put only the hex SHA-256 digest of the encoded ASCII string in
the operator-owned TOML. Supply the replica's raw 32-byte Ed25519 seed in
an absolute, owner-only file. Keep both credentials out of logs and command
arguments. Replace the example identifiers, revision and expiry with the
approved deployment values.

```toml
port = 8319
tenant_account = "<tenant NATS account public key>"
person = "<owner principal ID>"
bearer_sha256 = "<64 hex digits>"
expires_unix_seconds = 1893456000
confirmation_seed_file = "/run/credentials/gateway/confirmation"

[account]
tenant_node = "tenant"
spiffe_id = "spiffe://example.test/gateway/one"
project = "project"
connection = "personal"
revision = 2
provider_app = "app"
grant = "grant"
relay_origin = "https://relay.example.invalid"
upstream_host = "api.example.invalid"
model = "claude-sonnet-4-6"

[history]
grants_stream = "GRANTS"
grants_snapshots = "GRANT_SNAPSHOTS"
grants_prefix = "grants"
connections_stream = "ACCOUNTS"
connections_snapshots = "ACCOUNTS_SNAPSHOTS"
projections = "PROJECTIONS"
catalog_prefix = "catalog"
app_prefix = "apps"
connection_prefix = "connections"
```

For a [Responses client](../trogon-model-access/README.md#serve-local-responses-clients),
set `protocol = "responses"` under `[account]`, replace `model` with the
approved Responses model ID and allow only `POST /v1/responses` in the
grant. Omitting `protocol` selects Messages.

For a private relay CA, set `account.relay_ca_pem` to its PEM certificate.
This replaces public trust roots for the relay connection only.

```sh
trogonai-llm-gateway serve --settings /etc/trogonai/llm.toml
```

Both executables ship in the `trogon-provider-gateway` Cargo package.
From `rsworkspace`, run the gateway with
`cargo run -p trogon-provider-gateway --bin trogonai-llm-gateway -- serve --settings /etc/trogonai/llm.toml`.
The provider image keeps its existing entrypoint. To run the standalone
gateway, set the entrypoint to `/usr/local/bin/trogonai-llm-gateway` and
pass `serve --settings /etc/trogonai/llm.toml`.

Existing deployments can keep using `trogon-provider-gateway serve-llm`
with the same settings. Both commands start the same listener and report
the telemetry service name `trogonai-llm-gateway`. Start only one per port.

Once the listener starts, point the client at `http://127.0.0.1:8319` and
use the local bearer. Follow the [native request contract](../trogon-model-access/README.md#native-passthrough)
for Messages streaming, JSON and token counts. Responses requires streaming.
`HEAD /api/hello` checks the local listener only. The first authenticated
request exercises the relay, broker and provider.

The listener rechecks the grant and account before dispatch, after receiving
the response, at stream completion and periodically while serving. It exits
when the local bearer expires or authority is withdrawn or unavailable.
A changed connection revision or grant requires a fresh approved selection.
Renewing only the grant expiry lets the next request use the new deadline.
The gateway never automatically retries an interrupted request.

### Get a signed decision receipt

Use the standalone Responses listener when a reviewer needs to check the
exact request and final assistant text offline. The gateway witnesses a
recommendation. Keep the policy evaluation, human authorization and payment
record separately. For example, a model can recommend a refund that a reviewer
later declines.

Provision a dedicated Ed25519 signing seed through the same protected file
mechanism as the confirmation seed. Use a different key for each purpose.
Set `decision_seed_file` to its absolute path at the top level of the operator
TOML, before `[account]`. Supply 32 raw bytes in a regular file with owner-only
permissions on Unix. Restart the gateway. Leaving this setting out disables
receipt requests. Ordinary streaming requests work either way.

Read the public verification key and connection pin on the operator machine.

```sh
trogonai-llm-gateway decision-info --settings /etc/trogonai/llm.toml
```

Give the client `publicKey` and `connectionSha256` through trusted configuration.
Give reviewers the public key independently of the evidence and keep previous
keys for older receipts. This command reads local policy and key files. It
does not contact the provider or check whether the grant is live.

Build the private Node package from the workspace with
`cd tsworkspace && mise exec -- pnpm --filter @trogonai/decisions build`.
The following example runs as an ES module from `tsworkspace`. Supply the
local bearer, public pins and approved model through your environment.

```js
import { writeFile } from 'node:fs/promises';
import { createDecision, verifyDecision } from './packages/decisions/dist/index.js';

const gateway = {
  port: 8319,
  bearer: process.env.GATEWAY_BEARER,
  publicKey: process.env.DECISION_PUBLIC_KEY,
  connectionSha256: process.env.GATEWAY_CONNECTION_SHA256,
};
const evidence = await createDecision(gateway, {
  model: process.env.GATEWAY_MODEL,
  input: 'Order 42 was charged twice. Recommend approve or decline for a refund.',
  store: false,
  stream: true,
});
const statement = verifyDecision(evidence, gateway.publicKey);
await writeFile('refund.json', JSON.stringify(evidence), { flag: 'wx', mode: 0o600 });
```

The SDK verifies the signature, invocation ID, connection pin and request
before returning. Read the recommendation in `evidence.bundle.output`.
The bundle contains plaintext, including the complete request. Restrict
access, encrypt it in storage and apply your retention policy. Never put
credentials in the request body. The gateway adds no bundle to the audit log.

On a machine with the built package and dependencies, check the saved
evidence without a gateway or provider connection. The CLI exits with
zero on success and keeps the content out of its output.

```sh
node packages/decisions/dist/cli.js verify refund.json "$DECISION_PUBLIC_KEY"
```

For an application review, compare the verified statement's tenant, person,
connection, request ID and model with the expected case. A valid signature
alone cannot establish freshness or prevent reuse of a genuine receipt.

#### Receipt format and limits

On `POST /v1/responses`, the SDK adds `x-trogonai-decision-receipt: v1`,
a UUID `idempotency-key` and the `x-trogonai-connection-sha256` pin. The
gateway consumes the stream and returns one JSON document. It accepts up to
2 MiB of events with one completed assistant message containing one text
part. An interrupted stream, a refusal, tool output or inconsistent text
produces no receipt. A failed request may already have reached the provider.
Check the outcome before retrying.

- `bundle.request` is the original UTF-8 JSON string. `bundle.output` is the
  final assistant text. Preserve whitespace in both strings.
- `receipt.statement` is the exact signed UTF-8 JSON string. Its type is
  `trogonai.decision.gateway.v1`. It binds the authenticated account and
  person, connection pin, request ID, requested model, response ID and
  reported model, gateway time in Unix seconds and lowercase hex SHA-256
  digests of both bundle strings. The provider field identifies the OpenAI
  Responses protocol. The gateway is the signer.
- `receipt.signature` and the trusted raw public key use unpadded base64url.
  Verify Ed25519 over the original statement bytes before interpreting its
  fields. Re-serializing the statement can change those bytes.


### Select dashboard modules

All modules are off by default. Edit
[`tsworkspace/apps/console/dashboard.toml`](../../../../tsworkspace/apps/console/dashboard.toml)
to enable the pages you want. For example, to use the local gateway,
worker controls and request history, save this file.

```toml
kind = "DashboardFeatures"

[spec]
enabled = ["provider-settings", "gateway", "worker-access", "request-history"]
```

The Console and Vite read the file once at startup. For a standalone
Console, `--dashboard-config <path>` on the Node entry point replaces the
default file in full. Set `enabled = []` to turn off all pages. The
separate deployment file identifies the installation for OAuth registration,
so changing the page list leaves existing account registrations intact.

Compose mounts the file read-only. To apply edits to a running demo,
recreate just the Console from the repository root using the same Compose
project and settings.

```sh
docker compose -f devops/docker/compose/provider-demo/compose.yaml up -d --no-deps --force-recreate --wait console
```

| Module | Available on | Enables |
| --- | --- | --- |
| `board` | [Console connected to Board](../../../../docs/how-to/board/deploy-the-console.md) | Issue UI and channel inspector |
| `provider-settings` | Console | Sign-in, provider connections and model tests |
| `gateway` | Compose Console | Listener status page and probe |
| `worker-access` | Compose Console | Worker grants and revocation |
| `request-history` | Compose Console | Account ledgers, traces and worker activity |
| `setup` | Compose Console | Setup page |
| `sample-dashboard` | Compose Console | Sample projects, providers, environments, schedules, sources, keys and secrets |

Console modules require `provider-settings` because that page handles sign-in
and the return from the identity provider. Listing `board` alone leaves the
Console off. Unknown names, repeated entries and malformed input stop startup.
The authenticated `GET /api/capabilities` endpoint lists only the modules
supported and enabled on that server. The backend checks each operation
against the caller's permissions. Disabling a page does not revoke grants,
disconnect accounts or stop workers. Revoke access explicitly before
removing the controls if you also want a worker to stop.

Check the private Console HTTPS listener directly over HTTP/1.1 or HTTP/2.
`GET /-/liveness` and `GET /-/readiness` return `200` without a body or
login, even with every page disabled. Readiness changes to `503` before
in-flight requests finish during shutdown. Compose checks readiness against
the configured localhost certificate. These checks make no provider requests
and do not verify a connected account. If you put a proxy in front of the
Console, return 404 at the edge for `/-/` and `/grpc.health.v1.Health/`.

The separate `serve-provider-console` relay serves the same HTTP probes on
its loopback port. Readiness stays at `503` during identity setup. Connect
clients can also use `grpc.health.v1.Health` on that port. Both `Check` and
`Watch` accept `liveness`, `readiness` and the empty name (readiness).

### Check the listener in the local Console

Enable `provider-settings` and `gateway` in [dashboard.toml](#select-dashboard-modules)
and start the [Compose demo](#run-the-provider-demo-with-docker-compose).
For development redirects, run the following on the gateway machine.

```sh
cd tsworkspace/apps/console
mise exec -- pnpm exec vite dev --host 127.0.0.1 --port 3017 --strictPort
```

Open the [local Console](https://localhost:8444/) over HTTPS and choose
**Sign in**. The Console checks the backend session before
serving provider settings, the LLM Gateway dashboard, sample-data routes,
route chunks or gateway status. Anonymous deep links redirect to Provider
Settings and retain only the validated pathname in the current tab.

The Vite command is useful for frontend development. Its browser entry paths
redirect to the protected Compose Console and it does not serve an anonymous
dashboard, private route code or gateway status. For a different deployment,
set `VITE_PROVIDER_CONSOLE_ORIGIN` to the HTTPS origin of your
[signed-in Console](#connect-signed-in-provider-settings) before starting
Vite. The development server receives no account details or Keycloak cookies.

The LLM Gateway dashboard probes the configured listener through the Console
server. Set `TROGONAI_LLM_GATEWAY_PORT` before starting the Compose Console
when the listener uses another port. The probe sends only `HEAD /api/hello`,
uses no provider credentials and makes no model calls. The **Console demo**
route requires `sample-dashboard` and a valid Console session.

### Run the provider demo with Docker Compose

Start Docker with Compose v2.17 or newer. Install the workspace's Node dependencies
and set up a trusted `mkcert` development CA. Use a trusted, single-user computer.
Save the [dashboard configuration](#select-dashboard-modules) above, then
run the following from the repository root.

```sh
mise run provider-demo:up
```

Open the [LLM Gateway dashboard](https://localhost:8444/) and choose
**Sign in**. Keycloak reuses an active session in the same
browser profile. The dashboard checks your access before loading accounts,
worker permissions or request history.

If Keycloak asks you to sign in, use `billy` and the public
`TROGONAI_DEMO_PASSWORD` in the
[local Keycloak environment file](../../../../devops/docker/compose/provider-demo/keycloak-demo.env).

Use this demo only on a private development machine. Anyone who can reach
the Console and Keycloak can use this login to manage connected accounts
and worker permissions. Keep the loopback port bindings and avoid tunnels.

When upgrading from an earlier demo login, Compose imports the same owner
ID into a fresh local Keycloak database. Sign in once as `billy`. Saved
provider connections, worker permissions and event history stay in their
existing volumes. The previous issuer volumes remain until you explicitly
reset the demo.

On macOS, `mise run provider-demo:open` uses the saved Chrome profile for
this deployment. It verifies both local certificates against the development
CA. If Chrome was already open before the upgrade, close that demo profile
and run the open command once to load both certificates. Startup leaves the
browser closed and makes no provider requests. The first image build can
take several minutes.

The [Compose stack](../../../../devops/docker/compose/provider-demo/compose.yaml)
runs the HTTPS Console, Rust backend, Keycloak and a private SPIRE installation in
separate containers. The backend hosts Connections, Secrets, the credential
broker and the Connector Relay. It uses one local owner and project.
**Send test prompt** starts the same authenticated loopback listener used by
[`trogonai-llm-gateway serve`](#run-the-standalone-llm-gateway) inside the
backend. It pins the selected account, revision and model and sends a native
`POST /v1/responses` to that listener. The LLM Gateway signs the request for
the Connector Relay. Only the relay uses the provider credential. The backend
keeps the gateway port and client credential private. No separate command is
needed. **Check connection** reads the model list through a separate grant
and never starts inference.

The web process uses a private Unix socket. Docker publishes only loopback
ports for the Console (8444), Keycloak (18447), Personal callback (18445)
and Work callback (18446). To change them, set `TROGONAI_LOCAL_CONSOLE_PORT`,
`PROVIDER_SIGN_IN_PORT`, `PROVIDER_PERSONAL_CALLBACK_PORT` and
`PROVIDER_WORK_CALLBACK_PORT` before the first start. Keep the same origins
when resuming this installation.

OpenBao and JetStream use named volumes. A separate JetStream server holds
restore fences. The local bootstrap can unseal OpenBao unattended, so anyone
with Docker administrator access can also access demo credentials. Keep this
stack off shared or production machines. The Console stores public registration
metadata and a TLS leaf in its own volume. The Chrome profile and the development
CA private key stay on the host.

### Use a saved ChatGPT connection from a local service

Connect the account once in Provider Settings. An authorized worker can use
the saved connection with the Console stopped, after the browser session
expires and after the backend restarts. Workers start with no access.

In [Provider Settings](https://localhost:8444/provider-settings?view=personal),
choose **Personal** or **Work** on the ChatGPT card and open **Manage workers**.

1. Choose **Grant access** beside the registered worker. Use **Edit** to
   change an existing grant.
1. Choose whether the worker can list models, send prompts or do both.
   Sending prompts requires one exact model. If the list is empty, use
   **Check connection** to load it from ChatGPT.
1. Select **Save access**. For a supported model, copy the Codex launch
   command from the saved worker and run it from the repository root.
1. Use **Revoke** to block new requests. To move a worker, revoke it on
   the original account first, then grant access on the other account.

**Refresh** loads the saved permissions and recent worker decisions without
calling ChatGPT. The Console checks the revision before each change. If
someone edited the grant from the CLI or another tab, review the latest
permissions before saving again.

The owner CLI manages the same permissions. From the repository root,
give the agent `worker-a` permission to list models
on the current Personal connection. Each assignment replaces that agent's
previous assignment. The example runs the Compose service `worker` as
`worker-a` and prints the HTTP status without sending a prompt.

```sh
mise run provider-demo:service worker-a personal models
mise exec -- docker compose \
  -f devops/docker/compose/provider-demo/compose.yaml \
  run --rm --no-deps -T worker <<'JS'
import { get } from 'node:http';
import { identity } from '/app/identity.mjs';
const socketPath = '/run/trogonai-services/gateway.sock';
const headers = { Authorization: 'Bearer ' + (await identity()) };
get({ socketPath, path: '/v1/models', headers }, res => {
  console.log(res.statusCode);
  res.resume();
  if (res.statusCode !== 200) process.exitCode = 1;
});
JS
```

For a separate agent, use `worker-b` or `worker-c` in both commands. Each has
its own SPIFFE identity and permissions. Reassign old numeric UID grants by
agent name. The backend ignores the old assignments.

For streaming, replace `MODEL_ID` with the exact model the agent may use.
Choose `responses` for inference alone or `both` to also allow discovery.
The second command sends one request that can count toward your plan.

```sh
mise run provider-demo:service worker-a personal responses MODEL_ID
mise run provider-demo:responses worker-a <<'JSON'
{
  "model": "MODEL_ID",
  "stream": true,
  "store": false,
  "input": [{"role": "user", "content": [{"type": "input_text", "text": "Say hello."}]}]
}
JSON
```

The task reads native Responses JSON from standard input. It obtains the
worker identity inside Compose, generates an idempotency key and writes the
original server-sent events to standard output. Use
`mise run provider-demo:responses worker-a UUID < request.json` to supply
your own key. Keep standard output out of shared logs. A successful command
means the stream was delivered. Check for `response.completed` and a clean
end of stream before treating the answer as complete. A provider error,
an incomplete response or a dropped connection can follow a text delta.

To integrate a service, send `POST /v1/responses` over the same socket. Obtain the
`Authorization` header with `identity()` for each request. Include
`Content-Type: application/json`, `stream: true`, the assigned model and a
fresh lowercase, hyphenated UUID in `Idempotency-Key`. Read the response as
server-sent events. The backend reserves the key for that worker and connection
for 24 hours before starting inference. A duplicate returns HTTP 409, including
after restart. It never replays a saved answer. If delivery is uncertain,
inspect the event ledger before submitting a new request.

For an approved native Responses stream, the relay also recognizes a complete
Responses event within the first 64 KiB of an HTTP 200 reply with a missing
media type, `application/octet-stream` or `text/plain`. It then forwards the
original bytes as `text/event-stream`. Other accepted generic replies keep
their finite response handling and full credential check.

To remove access, run `mise run provider-demo:service worker-a off`.
Disconnecting the account blocks all workers on the next request. Reconnecting
creates a new connection and requires a fresh assignment, even in the same slot.

### Run Codex CLI through the local LLM Gateway

Start the Compose demo and connect ChatGPT once in Provider Settings. Install
Codex CLI on the host. From the repository root, assign an unused worker to
the saved account and launch Codex with the same model. Replace
`gpt-6.3-astra` with an exact model from **Check connection** if needed.
Assigning the worker replaces its previous permissions.

```sh
mise run provider-demo:service worker-a personal responses gpt-6.3-astra
mise run provider-demo:codex worker-a gpt-6.3-astra
```

To select a different working directory, append `-- -C /path/to/project` to
the launch command. For a single read-only turn, run the following command
instead of starting the interactive session. It uses your plan and sends
the current project's Codex instructions and context along with the prompt.

```sh
mise run provider-demo:codex worker-a gpt-6.3-astra -- exec --ephemeral --sandbox read-only "Reply with gateway-ok"
mise run provider-demo:traces
```

Look for a worker's `POST /v1/responses` and a completed `chat` client span.
When Codex exits, the launcher prints a lookup command for the last request
if the gateway returned a trace reference. HTTP 403 means the worker lacks
access to this connection or model. When finished, remove the
assignment. It persists across CLI exits and backend restarts.

```sh
mise run provider-demo:service worker-a off
```

The launcher uses a temporary Codex home and an authenticated IPv4 loopback
address for the [Codex custom provider](https://learn.chatgpt.com/docs/config-file/config-advanced#custom-model-providers).
The Console port serves the UI. Only the worker has access to the gateway
socket. Each native `POST /v1/responses` starts a worker and streams the
original response. The launcher disables automatic retries and uses the
same request key for byte-identical submissions during one launch.

Your usual Codex settings and sign-in stay untouched. The launcher deletes
the temporary home and its session history on exit. It supports HTTP
Responses streaming with a 256 KiB request limit. WebSockets, web search
and remote compaction are outside this demo.

### How the demo authorizes a worker

SPIRE checks each process against its registered Unix user and group in
the demo's private PID namespace. The worker obtains a signed, short-lived
JWT-SVID from the SPIFFE Workload API. The gateway checks its signature,
expiry, audience and registered agent identity. The gateway removes the
worker's token before dispatch and uses its own signed identity for
Connector Control.

TrogonAI checks the agent's current connection permission against the saved
account, owner, deployment and requested operation. For inference it also
checks the agent's model ceiling. A model ceiling restricts which model the
agent may call and cannot grant access to an account. JetStream preserves
these policies across restarts. SPIRE creates a new signing key when its
container restarts, so workers should always use the current Workload API.

The worker and gateway have separate permissions. The gateway obtains an
operation-specific grant from Connector Control. Before releasing a credential,
the broker rechecks the grant, current delegation, provider connection and
egress permission for the exact host and port. ChatGPT also requires a
matching account claim derived from the verified sign-in using OpenBao.
OpenRouter only supports key verification in this demo.

The platform `AUDIT` stream records the agent and decision. An allow must
be stored before dispatch and includes the connection permission revision.
**Recent authorization decisions** shows up to 25 decisions from the latest
128 audit records that match the selected connection's full SHA-256 digest.
Older records with shortened references and requests without a verified
connection stay out of this view. The account ledger remains separate.

An allowed request can still fail or reach the plan's usage limit. When
available, the Console shows the outcome and provider-reported token counts
next to the decision. Copy the trace lookup command to inspect the request.
The gateway joins these details by trace ID. It keeps a best-effort JetStream
cache of outcomes and counts for up to 24 hours, capped at 4 MiB. Missing
counts mean usage is unknown. Neither prompts nor answers enter this cache.

The Docker operator provisions the Keycloak owner and workload registrations.
Only the signed-in owner can manage worker access in the Console. Workers
authenticate independently and never receive the browser cookie or the
provider credential.

### When the demo renews access

The gateway requests permission for an operation only when it needs to list
models, check a key or send a prompt. Each permission lasts up to five minutes.
The gateway reuses it across requests. If a request arrives with 30 seconds or
less remaining (60 seconds for a prompt), the gateway extends that permission
within the backend executor's lifetime. After expiry, the next authorized
request gets a new permission for that operation. The backend replaces an
expired ChatGPT executor on demand. Signing in or out of the Console leaves
the worker's permissions unchanged.

An account is idle while nothing asks the provider for data. Leaving a
ChatGPT account connected or reading its event ledger generates no renewals.
Loading an uncached model list, checking the connection or sending a prompt
ends that idle period. There is no background refresh timer. The backend keeps
the encrypted ChatGPT credential even when the browser session and gateway
permissions expire. ChatGPT can still expire or revoke its authorization.

ChatGPT sign-in has a separate clock. When a request needs a credential, the
broker checks the access token's expiry with a 30-second safety margin. It
honors the provider's optional `earliest_refresh_at` on exchange and rotation.
If the access token is already inside the safety margin and refresh is still
too early, the request is temporarily unavailable. Retry after that window.
Older saved credentials use the expiry alone until a response supplies the
new field. The earliest refresh time tells the broker when it can start
refreshing. The demo has no verified deadline for refresh-token expiry.

### When ChatGPT rejects access

If ChatGPT returns HTTP 401, the local Console backend checks the signed
request against the relay journal. The broker reuses a newer credential
for that account if one exists. Otherwise it can attempt one eligible
refresh. Concurrent requests for the same credential share that refresh.

The gateway checks access with one new, separately authorized model-list
request. A successful check returns the list for model discovery. For a
rejected prompt, the Console shows **Access restored** and retains the
original HTTP 401 in the trace. Send the prompt again if you still want
an answer. The gateway never resubmits a prompt automatically, including
after a timeout or an interrupted stream.

A second HTTP 401 stops the check and leaves the account connected. Rate
limits and temporary provider errors also leave the account connected.
An uncertain refresh result blocks further use of that credential until
custody can establish the outcome. An explicit OAuth `invalid_grant`
requires a new sign-in.

### Test OpenRouter sign-in on this computer

1. Open [Provider Settings](https://localhost:8444/provider-settings?view=personal).
1. Choose **Personal** or **Work**, select **Connect with OAuth**, then
   **Open link**. Approving creates an OpenRouter API key. Review the
   editable $0.01 limit and one-hour expiry before approving. Stay in the
   same browser for the return to the Console. Use **Cancel sign-in** if
   you close the provider tab or decline and the Console is still waiting.
1. Use **Check again** to verify the key with OpenRouter. The server makes
   no inference calls for OpenRouter. The broker holds the key for up to
   one hour. The relay verifies it on each status request. Disconnect to
   remove the local grant. To revoke the key at OpenRouter, use
   [key settings](https://openrouter.ai/keys).

The dashboard can link directly to this test with
`VITE_PROVIDER_CONSOLE_ORIGIN=https://localhost:8444`. Stop the test server
before running signed-in Provider Settings on the same port.

### Reuse a local ChatGPT registration

In [personal accounts](https://localhost:8444/provider-settings?view=personal),
choose **Personal** or **Work** under **ChatGPT plan**. Use the same choice
for the same ChatGPT account each time. Each choice has a separate registration
on this computer. Selecting both for the same account can create two entries.

- **Reconnect ChatGPT** uses the saved client. Select the original account
  and workspace in ChatGPT. A refusal or a different verified identity
  leaves the saved registration and other active connections intact.
- **Create ChatGPT registration** starts a new registration only for the
  selected account and deployment. Use it for a different workspace only
  if you want a separate connected app.
- If the registration changes while the page is open, check the connection
  again before continuing. The Console cannot see the workspace you select
  on ChatGPT’s page. It checks the provider response when you return.

After a verified sign-in, the backend pins the client ID and a hash of
the verified account identity to the installation. **Disconnect ChatGPT**
revokes the local connection and keeps this public registration available.
A previous Console that held its own grant requires one reconnect.

### Resume local sign-ins after a restart

Keep the same `dashboard.toml` as the initial deployment.
From the repository root, run

```sh
mise run provider-demo:down
mise run provider-demo:up
```

Return to [Provider Settings](https://localhost:8444/provider-settings?view=personal)
and sign in to TrogonAI again. A backend restart ends Console sessions. Your
ChatGPT account and its worker permissions stay saved. The first authorized
ChatGPT operation restores the backend executor and opens the relay grant
for that operation. OpenRouter keys last up to one hour and require fresh
consent after expiry.

### Console access and account ownership

The Console uses the same OIDC code flow, PKCE, token verification and
opaque session cookies as the hosted Console. The backend checks tenant
membership and matches the configured owner using the issuer and signed
subject. Keycloak runs in this Compose project with self-registration
disabled. A different user cannot claim a connection by opening the page.

A Console session lasts up to one hour. It ends when you choose **Sign out**,
when the identity token expires or when the backend restarts. **Sign out**
ends the Console session only. Anyone with access to the same browser
profile can sign back in while the Keycloak session is active. Sign out
of Keycloak too before leaving a shared computer.

Choose **Sign in** to start a new Console session. After a
denial or sign-out, **Use a different account** requests a fresh
login. Both paths verify the issuer, subject and tenant membership. Neither
requires new ChatGPT consent. Authorized workers can continue using the
saved account while you are signed out.

On upgrade, the backend binds existing resource ownership to the provisioned
person before accepting requests. This preserves the credential addresses,
worker permissions and account history. The backend refuses to start if the
issuer or owner changes. Keep the Keycloak data and owner configuration
volumes with the other deployment volumes.

If you disconnected the account or ChatGPT rejected the refresh token,
use **Reconnect ChatGPT** to sign in again with the original workspace.

### Manage local demo data

Both `pnpm run serve:oauth:backend` and `pnpm run serve:oauth:local` start
the same Compose stack. The standalone demo backend refuses to launch with
disposable stores.

Accounts connected before the gateway recorded protected permissions need
one new authorization. You can inspect their ledger before disconnecting.
Use **Disconnect ChatGPT**, then **Reconnect ChatGPT** in the same slot to
reuse the saved registration. Restarting does not grant new access to an old
connection. Accounts enrolled with the current backend survive restarts.

To remove the demo's volumes, run `mise run provider-demo:reset -- --delete-data`.
The task stops the services and preserves matching public client registrations on
the host before deleting local credentials, the Keycloak realm and history.
It stops on a conflicting installation. Removing Docker volumes manually can lose registrations.
Disconnect or revoke access at the provider separately if needed.

To test the restart path without your accounts, run `mise run check:provider-demo`.
It uses separate temporary volumes, ports, browser bindings and simulated providers.
With the Console stopped it checks worker attestation, JWT-SVID audience,
per-agent permissions, model restrictions, credential refresh, streaming,
duplicate suppression and withdrawal. It checks Keycloak session reuse,
explicit account switching, denial of a different user, sign-out, disconnect
and re-enrollment across full container recreation. It also checks exported
trace IDs against the ledger, including a plan limit after partial text,
a truncated stream and a tool-only reply.
Run `PROVIDER_DEMO_VERIFY_IDLE=1 mise run check:provider-demo` to also wait
five minutes, check that the ledger stayed unchanged and verify that the
next two prompts share one new grant.

### Separate local ChatGPT registrations by business and environment

Use one [Console settings file](../../../../tsworkspace/apps/console/console.example.toml)
per deployment. Set `organization` to a stable business ID and `environment`
to a stable environment ID such as `dev` or `staging`. Each ID starts with a
lowercase letter and accepts lowercase letters, digits, underscores and
hyphens up to 48 characters. Use `display_name` for the name you want
people to see, such as `Acme AI Staging`.

Give each deployment a distinct Compose project name to keep its volumes
separate. Keep the same project and settings file for all demo commands,
including shutdown and reset. For Provider Settings alone, set
`enabled = ["provider-settings"]` in [dashboard.toml](#select-dashboard-modules).

```sh
export COMPOSE_PROJECT_NAME=trogonai-provider-demo-acme-staging
export TROGONAI_CONSOLE_CONFIG_FILE="$PWD/tsworkspace/apps/console/console.example.toml"
mise run provider-demo:up
```

Run `mise run provider-demo:down` before switching to another deployment
on the same ports. Unset both variables to return to the default local demo.

Check **Application**, **Organization** and **Environment** in the
**ChatGPT plan** card before connecting. The Console reads settings at
startup. Missing or invalid files stop startup when you set the variable.

- Each business and environment pair gets its own installation ID and
  registration files under `~/.local/share/trogonai/console/plan-<organization>.<environment>/`.
  The sample uses `plan-acme.staging/`. Switching back reuses the saved
  registration for that account choice.
- With the variable unset, the Console uses **TrogonAI Local**. Only
  `trogonai.local` uses the original `~/.local/share/trogonai/console/`
  directory so existing local registrations keep working.
- The Compose volume pins the organization, environment and display name
  at setup. If any of them change, startup stops to protect the existing
  installation. ChatGPT controls the name shown for a registered client.

These settings isolate local sign-ins for both providers. The application
display name applies to ChatGPT. Naming an environment `production` does
not deploy a hosted service or grant access to a business.

### Inspect the local event ledger

In [Provider Settings](https://localhost:8444/provider-settings?view=personal),
select the connected ChatGPT or OpenRouter account. Under **Event ledger**,
choose **Show events**. The newest events appear first, grouped by day in
your local time.

- Choose **Issues** to find warnings and errors, including replies the gateway
  blocked even when the provider returned HTTP 200.
- Choose **Requests** to follow gateway and provider activity. Both filters
  check the entire history, including older pages.
- Choose **All** to see connector versions, connection changes, gateway
  permissions, grants, requests, executor registrations and credential
  activity. Expand a group of automatic access
  renewals to see each event. These renewals extend gateway permissions.
  Older history can include timer-driven renewals. A `CredentialRefreshCommitted`
  event records an actual credential refresh. **Checking access again**
  marks the separate model-list request after an authentication rejection.
  It can use an already refreshed credential.

Select an event to see its original name, exact UTC timestamp, stream and
sequence number. Match the shortened references to follow a request across
streams. Sequence numbers belong to individual streams. Unknown event types
keep their position.

Use **Load all events** to read the entire history or **Load older events**
to go back one page at a time. **Refresh events** includes events recorded
since you opened the ledger. Reading the ledger does not call the provider.

Compose keeps this history across restarts. The signed-in owner can also
inspect requests made by services while the Console was closed.
Disconnecting or switching accounts removes the old
history from view. An older installation with ambiguous ownership cannot
display a shared slot's history. The account ledger excludes deployment-wide
agent permissions, model ceilings, platform audit records, snapshots,
prompts, provider payloads and credentials. See **Request traces** for browser sign-in
failures and errors reported inside a successful HTTP stream.

### Inspect local ChatGPT plan requests

In the [local Console](https://localhost:8444/provider-settings?view=personal),
open **ChatGPT plan** and look under **Request traces**. **Check connection**
refreshes the model list. **Send test prompt** uses your plan and may count
toward its limits. Model discovery can succeed even when inference has no
remaining quota.

The Console displays incoming text while the request runs. **Stop** cancels
the local request and clears the preview. The provider may already have
charged for work. The completed answer replaces the preview.

The same-origin Console form uses `POST /auth/chatgpt/test` with the signed-in
Console session, `slot`, `connectionId`, `model` and `prompt`. With
`Accept: text/event-stream`, it emits `delta` events containing text, then
`completed` with the final answer and trace or `error` with a safe failure.
An error before the first delta keeps its HTTP status and JSON body.
Clients requesting JSON receive a single response. Services use the
native worker API above, which also carries tool and other provider events.

When the gateway confirms a provider reply, its trace shows **LLM Gateway**
and the provider's HTTP status. A completed response can contain only tool
calls or other non-text output. The Console reports completion without
displaying tool arguments or running tools.
Each successful prompt shows **Text response**, **Non-text output** or
**Empty response**. Token counts appear when supplied by the provider.
**Partial usage** means the provider reported counts for an incomplete response.

After an unsuccessful sign-in, the Console shows up to ten authorization
failures for that browser session and account choice. A workspace denial
requires an explicit provider error. If the browser never returns, the
local Console reports a timeout after ten minutes. Authorization traces
contain a trace ID, timing and a failure category. They omit callback URLs,
provider messages, credentials and browser identifiers.

The Console shows the latest ten requests for each active connection.
Disconnecting, session expiry or restarting the server clears that view.
A stream can start with HTTP 200 and still end in a provider error. The trace
shows the final outcome. A 429 alone indicates throttling. The Console reports
insufficient credits or quota only when the provider identifies that condition.

If a trace says TrogonAI could not safely forward the response, the relay
received a reply but rejected it. The HTTP status comes from the relay
journal for that request. HTTP 200 alone cannot confirm that the model
produced an answer. The connection stays active. The Console never retries
the prompt automatically because it may already count toward your plan.

### Inspect a request after restarting the Console

The local Compose demo exports OpenTelemetry traces, metrics and completion
logs to a private collector.
As the Docker owner, run `mise run provider-demo:traces` to see the latest ten
traces, including worker calls made while the Console was offline. Allow a
few seconds for export. Set `trace_id` to the ID from **Request traces** to
follow one call through the Console and the LLM Gateway.

```sh
mise run provider-demo:traces -- "$trace_id"
mise run provider-demo:traces -- --json "$trace_id"
mise run provider-demo:traces -- --logs "$trace_id"
mise run provider-demo:traces -- --metrics
```

The lookup accepts a full trace ID or the 16-character prefix from the Codex
launcher. Use `--json` with any view. Metrics show cumulative values for
each set of labels. They reset on process restart and never include request IDs.

Read the gateway HTTP server span for the status returned to the caller.
The provider HTTP client span under `dispatch request` shows the upstream
status. A relay rejection can show 200 upstream and 502 at the gateway.
A denied worker request stops before inference.

Read the `chat` client span for the final outcome, provider-reported token
counts and seconds to first output. The metrics view shows how long
subsequent output chunks took to arrive. Keepalives and start events
do not count as output. Cache reads and reasoning tokens are included in the
input and output totals respectively. Model names outside the telemetry
allowlist are omitted. The gateway forwards the original request unchanged.
An HTTP 200 can still carry a quota error or a truncated stream.
`completed` with `output=text` confirms the gateway observed text in a
completed response. `non_text` includes tool calls. `empty` means there was
no output. A stream can also end early (`incomplete`), fail during transfer
(`interrupted`) or lose its reader (`cancelled`). Observation stops at
4 MiB or 4,096 tracked parts, without changing the forwarded bytes.

Use `ledger` to match the short invocation reference in the account ledger.
Child spans show authentication, authorization, grant checks, dispatch and
credential acquisition. The Console and gateway share a trace ID. Workers
start their own traces. The Codex label is diagnostic only. The gateway
chooses the trace ID and ignores external trace context on the worker socket.
Neither path records prompts, answers, tool arguments,
account identifiers, credentials or raw provider errors.

The collector publishes no host port. The reader has read-only access to
the trace volume and runs without networking. The volume survives ordinary
restarts and holds one 4 MiB file and up to three rotated backups per signal. Resetting
the demo deletes it. Export is best effort, so use the ledger for durable
delivery and custody history.

To send both services' spans to your own collector, set
`TROGONAI_DEMO_OTLP_TRACES_ENDPOINT` to its full OTLP/HTTP trace URL before
running `mise run provider-demo:up`. The endpoint must be reachable from Docker.
Look for services `trogonai-console` and `trogonai-llm-gateway`. This sends
new spans directly to that endpoint and bypasses local trace storage and
filtering. The demo continues to send metrics and logs to its private collector.

### Send a test prompt from a managed account

Use [personal OAuth](#enable-personal-oauth) to connect a provider with
an approved ProviderApp. Start the [standalone LLM Gateway](#run-the-standalone-llm-gateway)
with the Responses grant for that account. The Console relay and LLM Gateway
must share IPv4 loopback.

Append a route to the Console's `PROVIDER_OAUTH_POLICY` after the top-level
fields. Match the gateway's person ID, model and port. Use the account slot
from the Console policy. Supply the gateway client bearer in an absolute,
owner-only file. The gateway holds its digest. Neither file contains the
provider's OAuth credentials.

```toml
[[gateway_routes]]
person = "<owner principal ID>"
slot = "default"
model = "<approved Responses model ID>"
port = 8319
bearer_file = "/run/credentials/console/gateway-client"
```

Restart the Console relay and sign into the Console. Select the active
account in **Provider Settings** and check the model before selecting
**Send test prompt**. A prompt can incur charges. The relay checks the
signed-in person, slot, current connection ID, revision and expected model
before dispatch. The LLM Gateway verifies the same selection against
protected history. A stale selection requires a fresh status check. A
missing gateway route leaves the existing Session controls in place.
Session requests require their own approval.

After restarting the relay, sign back into the Console as the same person.
The relay reads the account link from JetStream. Restarting the gateway
also rechecks the grant. Neither restart initiates provider consent. If a
grant expired, renew gateway authority separately. Use **Disconnect** to
withdraw provider access.

The [disposable ChatGPT check](#check-a-real-chatgpt-account) supports a
client ID issued during sign-in. The general managed OAuth worker still
requires a client identity pinned before consent. An existing
local browser session cannot be imported. Do not configure the placeholder
`dynamic_agent_client` as a managed client ID.

### Serve signed-in Provider Settings locally

These steps use direct OIDC. If Envoy handles login, follow
[the ingress setup](#let-the-ingress-handle-console-login) instead.

Use a separate development provider app that accepts a loopback HTTPS
callback. The local HTTPS server serves the built settings page and forwards
only the [allowed routes](#connect-signed-in-provider-settings) to the
Console relay. Sign-in still requires a configured issuer, tenant and
[personal OAuth workers](#enable-personal-oauth).

1. Register `https://localhost:8443/auth/callback` for Console sign-in
   and `https://localhost:8443/auth/provider/callback` for provider consent.
   Use the same origin in the Console relay and the provider policy.
1. Start the relay with its authenticated NATS environment. Use a free
   loopback port dedicated to that process. With the gateway binary on
   `PATH` and the variables below configured, the Console package also
   provides `TROGONAI_PROVIDER_RELAY_PORT=8316 mise exec -- pnpm run serve:relay`
   for this command.

   ```sh
   trogon-provider-gateway serve-provider-console \
     --origin https://localhost:8443 --issuer "$OIDC_ISSUER" \
     --auth-mode direct-oidc --client-id "$OIDC_CLIENT_ID" --tenant "$TENANT_ACCOUNT" \
     --provider-oauth "$PROVIDER_OAUTH_POLICY" --port 8316
   ```

1. In a separate terminal with a trusted local `mkcert` CA, run the managed
   Console from the repository root. It checks the relay origin and that the
   relay loaded a provider policy. Keep `POST /internal/provider-ready` on
   loopback and exclude it from the public proxy. Enable `provider-settings`
   in [dashboard.toml](#select-dashboard-modules) for either certificate option.

   ```sh
   cd tsworkspace/apps/console
   TROGONAI_PROVIDER_RELAY_PORT=8316 mise exec -- pnpm run serve:oauth
   ```

   Use `mise exec -- pnpm run open:oauth` in another Console terminal to
   open the managed server in Chrome. The separate `:local` commands run
   the in-memory provider experiments.
1. To supply your own certificate, set `TROGONAI_PROVIDER_TLS_CERT_FILE` and
   `TROGONAI_PROVIDER_TLS_KEY_FILE` to absolute paths for your trusted
   localhost certificate and its private key outside the workspace.
   Keep relay credentials out of the frontend environment. From the
   repository root, run

   ```sh
   cd tsworkspace/apps/console
   TROGONAI_PROVIDER_RELAY_PORT=8316 mise exec -- pnpm run serve:settings
   ```

1. Open [personal accounts](https://localhost:8443/provider-settings?view=personal)
   or start the dashboard with `VITE_PROVIDER_CONSOLE_ORIGIN=https://localhost:8443`.
   Keep the development server on `127.0.0.1` so the sign-in host is separate.
   Stop the HTTPS server before stopping the relay.

Set `TROGONAI_BOARD_UPSTREAM_URL` to the Board gateway origin to enable the
Board area. The Console server then also serves the Board pages under
`/boards` from the same origin, and loads their code only after sign-in, like
Provider Settings. Set `TROGONAI_BOARD_TERMINAL_UPSTREAM_URL` to the sandbox
WebSocket gateway origin if the terminal is served elsewhere. Both are
optional, take an origin with no path, and allow plain `http` only for loopback
and in-cluster service names. Without a Board upstream, the Console server
serves only Provider Settings.

With direct OIDC, the Console server calls Board with the signed-in person's
ID token, which the relay holds and the page never sees. Its audience is the
Console client ID. Use it as `BOARD_OIDC_AUDIENCE` for a new Board dedicated
to the Console. For a shared Board, add it to `BOARD_OIDC_ACCEPTED_AUDIENCES`
and ensure the issuer sets `azp` to that client ID. Board identifies each
caller by issuer, subject and tenant. When nobody is signed in, or the token has expired
or Board refuses it, the Board pages ask the person to sign in to the Console
again, which returns them to the page they were on.

The hosted direct listener keeps the Board terminal off. For a local
loopback Console, the terminal is off until you set
`TROGONAI_SANDBOX_API_KEY_FILE` to the absolute path of a file holding the
sandbox gateway API key. The Console server then opens a short sandbox session
for each signed-in person and closes the socket when that session or the
person's token expires, whichever comes first. Anyone signed in to the Console
can open it, so set it only where Console sign-in already limits who reaches
the sandbox.

The Console does not request an access token for Board. The relay session
lasts at most an hour and ends with the ID token, so a refreshed access token
would not keep a person signed in for longer, and refreshing needs the
`offline_access` scope and a stored refresh token. Revisit this if Console
sessions grow longer than the issuer's token lifetime.

For local development against a Board that verifies tokens itself, set
`TROGONAI_BOARD_TOKEN_ENTRY=local-development` instead of
`TROGONAI_BOARD_DEV_TOKEN`. The Board pages then ask for an access token, which
the local server keeps in memory behind an HttpOnly cookie until the person
forgets it or Board refuses it.

## Route Claude CLI through Model Access

For TrogonAI to manage sign-in and refresh, use
[personal OAuth](#enable-personal-oauth). This optional relay runs on
your own trusted computer. Claude Code handles the account
login, usage limits and refresh. The local TrogonAI process receives the
CLI's authenticated inference requests and forwards them over HTTPS to
`api.anthropic.com`. It keeps no account database, writes no request logs
and has no upstream override. The webhook gateway, the provider account
picker and managed Session grants are outside this path.

1. Use an already signed-in Claude Code profile. The optional **Claude Code
   routing** card in onboarding shows the local commands.

   Review
   [Subscriptions and gateways](https://code.claude.com/docs/en/llm-gateway#subscriptions-and-gateways).
   A separate gateway credential, API key, company login or managed policy
   can override the subscription. Do not paste a Claude login into Console.
1. In one terminal start the local endpoint. From the repository root:

   ```sh
   mise exec -- bazel run //rsworkspace/crates/provider/trogon-provider-gateway:trogon-provider-gateway_bin -- serve-claude --port 8318
   ```

   With the executable on your path, use
   `trogon-provider-gateway serve-claude --port 8318`. Wait for the process
   to announce `http://127.0.0.1:8318`. If it cannot bind, stop here.
   Only use a listener you started and control. Never publish this port.
1. In another terminal on the same computer, set the base URL only for
   this invocation.

   ```sh
   ANTHROPIC_BASE_URL=http://127.0.0.1:8318 claude
   ```

   Verify the selected account and endpoint with `/status` before sending
   a prompt. Inference uses the active CLI credential. Sign-in, refresh and
   some background traffic can still go directly to Anthropic.
1. To switch accounts, use Claude Code's
   [separate configuration directories](https://code.claude.com/docs/en/authentication#log-in-with-multiple-accounts).
   Select **Use a named Claude profile** and enter a short name, such as
   `work`. Use the same profile for status and requests.

   ```sh
   CLAUDE_CONFIG_DIR="$HOME/.claude-work" claude auth status --text
   CLAUDE_CONFIG_DIR="$HOME/.claude-work" ANTHROPIC_BASE_URL=http://127.0.0.1:8318 claude
   ```

   Each profile owns its login and history. The relay never chooses a
   different account when the selected one reaches a usage limit.
1. Exit the CLI before stopping the local endpoint. A subsequent plain
   `claude` invocation uses its previous settings.

### Claude CLI endpoint contract

The opt-in command accepts `POST /v1/messages` and
`POST /v1/messages/count_tokens`, with an optional `?beta=true`. It answers
`HEAD /api/hello` locally. Only the numeric loopback origin is accepted.
A request must carry a single Authorization header and an Anthropic version.
Requests with an API key or browser origin are refused. JSON requests are
bounded at 32 MiB and eight concurrent requests. The relay preserves
the JSON bytes and beta capabilities, streams SSE including pings and
passes through Anthropic error bodies and usage-limit headers. It neither
follows redirects nor retries requests. Claude Code can independently retry.
See the [Claude Code gateway protocol](https://code.claude.com/docs/en/llm-gateway-protocol).

## Run an enrolled model connection

Use a workload identity that can call the secrets exchange under its configured
runtime service and replay the tenant's protected Provider Connection history.
The secrets service must hold the current credential version and permit the
runtime service to release it to the provider host in the `authorization` header.

For the stream named below, allow JetStream requests to these API subjects
and subscriptions to their reply inboxes.

| Publish subject | Purpose |
| --- | --- |
| `$JS.API.STREAM.INFO.PROVIDER_CONNECTIONS` | Inspect the stream and its protection settings. |
| `$JS.API.STREAM.MSG.GET.PROVIDER_CONNECTIONS` | Read the latest event for the connection's subject. |
| `$JS.API.CONSUMER.CREATE.PROVIDER_CONNECTIONS` | Create an ephemeral ordered pull consumer filtered to the connection. |
| `$JS.API.CONSUMER.MSG.NEXT.PROVIDER_CONNECTIONS.*` | Pull events for replay. |
| `$JS.API.CONSUMER.DELETE.PROVIDER_CONNECTIONS.*` | Let the client remove the old consumer when recovering a replay. |

Use the platform's existing NATS settings, such as `NATS_URL`, `NATS_CREDS`,
and `NATS_CA`. The command requires TLS and NATS authentication. The
operator-provisioned settings file holds the approved route and references.
Restrict access to the settings file to the route's operator. Grant the
JetStream permissions only to a workload trusted to read the whole stream.

```toml
tenant = "<tenant NATS account public key>"
runtime_service = "model-access"
secrets_service_xkey = "<secrets service public curve key>"
history_stream = "PROVIDER_CONNECTIONS"
history_subject_prefix = "model-access.events.provider-connections"
connection_id = "<provider connection ID>"
binding_id = "<stored bearer binding ID>"
model = "<registered provider model identifier>"
```

Create a dedicated JetStream stream with the exact subject scope shown below.
This configuration uses synchronous file persistence and keeps acknowledged
atomic batches without expiry or eviction. If you add limits on total messages
or bytes, `discard: new` rejects new writes at capacity and preserves history.

```json
{
  "name": "PROVIDER_CONNECTIONS",
  "subjects": ["model-access.events.provider-connections.*.*"],
  "storage": "file",
  "retention": "limits",
  "discard": "new",
  "max_age": 0,
  "max_msgs": -1,
  "max_bytes": -1,
  "max_msgs_per_subject": -1,
  "allow_atomic": true,
  "deny_delete": true,
  "deny_purge": true
}
```

Keep the defaults for acknowledgements and persistence mode. Leave message TTL,
rollups, counters, sealing, subject transforms, republish, mirrors, and sources
disabled. The management command writes native Decider events to
`<prefix>.<tenant account>.<connection ID>`. The model request command loads
this history on every invocation. The active connection must admit OpenAI
Responses, the configured model, and the stored bearer binding. The request uses
the connection's registered base URL with `responses` appended to its path.

Run from `rsworkspace/`. Supply a native Responses JSON request with the approved
`model` and `"stream": true`. Standard output carries the provider's event stream
and standard error carries diagnostics.

```sh
mise exec -- cargo run -p trogon-provider-gateway -- \
  model-request --settings /path/to/model-route.toml < request.json
```

The command pins DNS results that satisfy public egress before requesting a
credential. It sends one HTTPS request without redirect following or automatic
retry. It rechecks connection state after release and before send, and aborts
if the state changed. The credential hold bounds TLS setup and outbound writes.
Once sent, the response stream uses the provider timeout. For Session access,
use [primary request dispatch](#primary-request-dispatch).

## Set up a provider connection

The operator workflow uses a managed OpenAI Responses route. The project ID
must match the hierarchy node selected as the connection parent in Provider
Settings. Keep the key in custody throughout this workflow.

### Set up Amazon Bedrock in Provider Settings

The managed Session route accepts one text prompt for Amazon Nova Micro, Nova
Lite or Nova Pro (`amazon.nova-micro-v1:0`, `amazon.nova-lite-v1:0` or
`amazon.nova-pro-v1:0`) through Converse in `us-east-1`. The [Nova Micro](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-amazon-nova-micro.html),
[Nova Lite](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-amazon-nova-lite.html)
and [Nova Pro](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-amazon-nova-pro.html)
model cards distinguish in-region inference from geographic inference. This route
does not send requests to a cross-region inference profile.

1. If the project already has an enrolled Bedrock key for this endpoint,
   reuse its reference. Otherwise run these commands on the custody host.

   ```sh
   trogon-secrets-service provider-key plan --endpoint bedrock-us-east-1 \
     --tenant "$TENANT_ACCOUNT" --project "$PROJECT_ID" > provider-key.json
   trogon-secrets-service provider-key policy --plan provider-key.json
   ```

1. Apply the [custody permissions](#enroll-a-new-openai-key) using the
   generated Bedrock policy. It permits bearer authorization only to
   `bedrock-runtime.us-east-1.amazonaws.com` for `model-validator` and
   `model-access`. Prepare the [inventory](#publish-the-enrolled-credential).
   For a new key, [stage the enrollment](#stage-an-approved-enrollment)
   with `endpoint = "bedrock-us-east-1"` in the enrollment row and set
   `key_file` to the mounted Bedrock key file. The writer accepts up to
   4096 printable non-space ASCII bytes with an optional final line ending.
   The Console sends only the project and opaque reference.
1. Mount a read-only registration file for both
   `serve-provider-credentials` and `serve-provider-registrations`. Use the
   authenticated person's subject token. Each named option has one
   connection ID and one reference for that person and project.

   ```toml
   [[registrations]]
   tenant = "<tenant NATS account public key>"
   person = "<person subject token>"
   project = "<credential project ID>"
   endpoint = "bedrock-us-east-1"
   display_name = "Project Bedrock"
   connection_id = "project-bedrock"
   binding_id = "primary"
   secret_ref = "<43-character reference from the plan>"
   served_model = "amazon.nova-micro-v1:0"
   catalog_model_id = "<approved catalog model ID>"
   catalog_version = "<approved catalog version>"
   catalog_definition_sha256 = "<64 hexadecimal digits>"
   ```

1. Configure [status](#serve-connection-status), [validation and activation](#allow-validation-and-activation)
   and [revocation](#allow-permanent-revocation) separately. Give the validator
   an independently approved `[[validations]]` row with the same route,
   endpoint and catalog fields. Omitting `endpoint` selects the legacy
   OpenAI route. The display name labels the credential option only.
1. [Sign in](#connect-signed-in-provider-settings) and choose **Amazon Bedrock**.
   Enter the project ID, select **Find credentials**, then choose the named
   credential. If it needs enrollment, select **Enroll credential**. Retry
   with the same reference if confirmation is lost. Registration failures
   do not require creating another credential.
1. Select **Register connection**, check the pending connection, then
   **Validate connection**. The probe incurs a provider request. The
   regional URL and model path identify the model because Converse
   responses omit its ID. Select **Activate connection** within 60 seconds.
1. Authorize a [managed Session](#ready-session-route-checks) separately.
   Pin the connection, binding, catalog and approved Converse driver in
   the plan. A successful turn must record an assistant completion for
   `bedrock/amazon.nova-micro-v1:0`. Verify a caller without a grant cannot
   dispatch. The operator's streaming `model-request` command only accepts
   OpenAI Responses.

#### Use InvokeModel instead of Converse

The same Nova Micro model is also reachable through
[InvokeModel](https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_InvokeModel.html).
It is a separate connection with its own validation, activation and Session
grant. A Converse approval, receipt or grant does not admit it.

- Set `endpoint = "bedrock-us-east-1-invoke-model"` in the `[[registrations]]`
  and `[[validations]]` rows.
- Enroll the key with `--endpoint bedrock-us-east-1`. Both APIs use the same
  host and the same
  [Bedrock API key](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys.html)
  bearer authorization.
- Pin the InvokeModel driver in the plan.
- Replace the Converse `[[registrations]]` row, or enroll a second key under its
  own `secret_ref`. The registration file fails to load when one person and
  project repeat a reference.
- The role or user behind the key needs `bedrock:InvokeModel`.

The request body is the Nova
[`messages-v1` schema](https://docs.aws.amazon.com/nova/latest/userguide/using-invoke-api.html).
InvokeModel bodies differ between model families, so no other model is admitted.
AWS access keys, SigV4 signing and workload identity are not implemented for
either API. The operator's streaming `model-request` command refuses both,
because they reply with one finite JSON document.

### Enroll a new OpenAI key

Skip enrollment if a matching key already exists. Run the following commands
on the custody host as a trusted provisioning operator. Use the tenant's NATS
account public key for `TENANT_ACCOUNT` and its project ID for `PROJECT_ID`.

Create a fresh non-secret plan. Keep it for recovery. Each new plan generates
a new opaque reference and addresses a different credential.

```sh
trogon-secrets-service provider-key plan \
  --tenant "$TENANT_ACCOUNT" --project "$PROJECT_ID" > provider-key.json
trogon-secrets-service provider-key policy --plan provider-key.json
```

Have the custodian review and install the printed TOML entry in the release
policies file. The tenant owners file must assign this project to the tenant.
Restart the release service to load the policy. The entry authorizes
`model-validator` and `model-access` to use the authorization header at
`api.openai.com`. Enrollment rejects a different release scope.

Use a separate secrets-service configuration for the writer with these settings.

- Configure the same tenant owners, policies and credential history as the
  release service. Enrollment resolves the service configuration without
  loading the release sealing key or minting a release token.
- Give the writer its own OpenBao AppRole with only
  [static_secret_write](../../../../devops/openbao/policies/static-secret-write.hcl).
  It may create a static value and read metadata. The release child uses
  [secrets_service_release_read](../../../../devops/openbao/policies/secrets-service-release-read.hcl)
  to read the current metadata and data. Preserve the generated
  `static_secret = true` selector in the release policy.
- Use authenticated NATS and OpenBao over TLS. Permit the writer to inspect
  the `MODEL_ACCESS_CREDENTIALS` stream and append only to the approved
  project's subjects. Provision it with the single filter
  `model-access.events.credentials.>`, atomic publish, deletion and purge
  protection, and no expiration, mirrors, sources or republishing. Grant
  history reads to the writer and release workload. A static-only release
  deployment does not open an ingress credential stream.

Choose one enrollment path. For signed-in enrollment, keep the plan, provision
the inventory stream below and skip to [Stage an approved enrollment](#stage-an-approved-enrollment).
The writer publishes the inventory entry automatically on that path.

For command-line enrollment, pipe one bearer value from the approved source. The
example uses `$KEY_SOURCE` for the executable that supplies that input. The
command refuses interactive terminal input. Standard output contains only
the inventory entry after the service confirms activation from history.

```sh
"$KEY_SOURCE" | trogon-secrets-service --config custody-writer.toml \
  provider-key enroll --plan provider-key.json > custody-entry.json
```

The writer reserves the credential in JetStream, creates version one with
OpenBao compare-and-set, checks its metadata and records activation. A second
submission cannot replace the key. If the reply was lost, recover the
inventory entry without resubmitting the value.

```sh
trogon-secrets-service --config custody-writer.toml \
  provider-key show --plan provider-key.json > recovered-entry.json
```

Only a matching active initial version produces an entry. If an interrupted
write remains pending, keep it out of the inventory. Reconcile the pending
write and any orphaned material with the custodian before using a fresh plan.

### Publish the enrolled credential

Provision `PROVIDER_CREDENTIAL_CUSTODY` with the protection settings shown for
connection history and subject scope `model-access.custody.credentials.*.*`.
Give the custodian write access only to its tenant's subjects and give the
trusted management, validation, and inference workloads stream info and message
read access. These workloads must be trusted to read the provisioned stream.
Keep custody administration credentials separate from the workloads that release
a key.

Use the enrollment output as `custody-entry.json`. For a previously enrolled
key, the custodian can instead prepare the following entry. The
entry contains identifiers only. The secrets service must also authorize the
model and validator runtimes for the key, host, and authorization header.

```json
{
  "tenant": "<tenant NATS account public key>",
  "secret_ref": "<opaque custody reference>",
  "parent_node_id": "<approved hierarchy node>",
  "provider_id": "openai",
  "base_url": "https://api.openai.com/v1",
  "credential_owner": "<existing custody credential owner>",
  "credential_id": "<existing custody credential UUID>"
}
```

```sh
trogon-provider-gateway publish-provider-credential --entry custody-entry.json > provider-credential.json
```

The command registers the reference at
`model-access.custody.credentials.<tenant account>.<secret ref>`. An identical
retry works. To reassign the credential or expand its route scope, provision a
fresh reference. A settings export can name that reference only within its
authorized tenant, parent, provider, and base URL.

On success, `provider-credential.json` is ready to import in Provider Settings.
Keep `custody-entry.json` on the custody host. To recover the import file later,
use the trusted inventory reader's NATS identity and the reference from the plan.

```sh
trogon-provider-gateway export-provider-credential \
  --tenant "$TENANT_ACCOUNT" --secret-ref "$PROVIDER_SECRET_REF" > provider-credential.json
```

The command reads the protected inventory entry for that tenant and reference.
The export contains the parent, provider, endpoint, and opaque reference.

### Serve the Provider Settings credential directory

Run the directory with a separate NATS identity in the platform account.
Restrict it to NATS micro discovery and request handling, bounded replies,
and stream info and message reads for `PROVIDER_CREDENTIAL_CUSTODY`. It
needs no inventory writes, credential release permission or OpenBao access.

For [Bedrock](#set-up-amazon-bedrock-in-provider-settings), use the registration file.
For OpenAI, create a read-only access file. Each row authorizes a person
to list the project's OpenAI references at `https://api.openai.com/v1`.
Use the principal token from the authenticated subject, including its digest
form when applicable. Replace the file atomically to change access.

```toml
[[readers]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<credential project ID>"
```

```sh
trogon-provider-gateway serve-provider-credentials --access directory.toml
```

The Console relay must derive the tenant and person from authenticated access
and publish only under the matching NATS permissions. The platform delivery
subject is
`{tenant}.model_access.v1.person.{id}.ProviderCredentialService.ListEligibleCredentials`.
Configure the relay's inbox prefix as `_INBOX.{tenant}.person.{id}`. The server
requires connection and request tokens after that prefix. Restrict subscriptions
to the relay's own inbox. The server never reads identity from an HTTP or NATS
header. It checks the access file before reading inventory and before replying.

The protobuf request supplies `parent_node_id`, `provider_id` and `base_url`.
The response contains sorted opaque references only. The directory refuses
partial lists when the tenant has more than 256 entries, the inventory contains
invalid or duplicate records, or the lookup exceeds its deadline. A listed
reference conveys no permission to release a key.

### Stage an approved enrollment

Use the reviewed provider plan, ownership and exact release policy. The example follows
[Enroll a new OpenAI key](#enroll-a-new-openai-key). Mount the source as a
read-only file accessible to the custody writer. In `approvals.toml`, copy
the tenant, project and reference from the plan. Assign each tenant and
reference pair to one person. Directory read access is a separate grant.

```toml
[[enrollments]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<credential project ID>"
secret_ref = "<43-character reference from the plan>"
key_file = "/run/secrets/approved-openai-key"
```

Use the dedicated writer configuration above. Allow the writer to read
stream info and messages for `PROVIDER_CREDENTIAL_CUSTODY` and publish only
to `model-access.custody.credentials.<tenant account>.*` in that inventory.
Allow NATS micro discovery, request handling on
`*.model_access.v1.person.*.ProviderEnrollmentService.EnrollApprovedCredential`
and bounded replies. The writer checks the reply address against
`_INBOX.{tenant}.person.{id}.*.*`.

```sh
trogon-secrets-service --config custody-writer.toml provider-key serve --access approvals.toml
```

Replace the approvals file atomically to withdraw a grant. The writer
rechecks approval, ownership and release scope during enrollment. Withdrawal
does not undo an earlier write or revoke an active credential. If a write
remains pending, have the custodian reconcile it before proceeding.

### Serve connection status

Run the status reader with its own NATS identity. Grant the read and replay
permissions listed under [Run an enrolled model connection](#run-an-enrolled-model-connection)
for `PROVIDER_CONNECTIONS` with prefix `model-access.events.provider-connections`.
Allow NATS micro discovery, bounded replies and request handling on
`*.model_access.v1.person.*.ProviderConnectionStatusService.GetConnectionStatus`.
Keep event publishing, custody access and validator permissions off this identity.

In `connections.toml`, scope each grant to a tenant, person, project and
connection. Use the same principal token format as the credential directory.
An enrollment approval or directory grant does not grant status access.

```toml
[[connections]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<registered parent node ID>"
connection_id = "<registered connection ID>"
```

```sh
trogon-provider-gateway serve-provider-connection-status --access connections.toml
```

Replace the file atomically to change grants. The reader checks access
before and after replay. It verifies the registered parent against the
requested project and returns the IDs, lifecycle and exact revision.
Missing connections and connections registered to another project produce
the same result.

### Allow registration

Give a separate writer read access to the custody inventory and the
status reader's replay permissions. Allow NATS micro discovery, bounded
replies and requests on
`*.model_access.v1.person.*.ProviderRegistrationService.RegisterConnection`.
Limit event publication to the approved
`model-access.events.provider-connections.<tenant account>.<connection ID>`
subjects. The writer needs no credential release, enrollment or validator
permissions.

Create `registrations.toml` with one approval per tenant, person and
connection ID. Use the enrolled reference and the approved catalog
definition for the exact dated OpenAI model.

```toml
[[registrations]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<credential project ID>"
connection_id = "<new connection ID>"
binding_id = "<initial binding ID>"
secret_ref = "<43-character reference from the plan>"
served_model = "<exact approved dated OpenAI model>"
catalog_model_id = "<approved catalog model ID>"
catalog_version = "<approved catalog version>"
catalog_definition_sha256 = "<64 hexadecimal digits>"
```

```sh
trogon-provider-gateway serve-provider-registrations --access registrations.toml
```

The default approval fixes the route to managed OpenAI Responses at
`https://api.openai.com/v1`. It checks the reference against the project's
custody inventory and rechecks the entire approval after replay and before
replying. Replace the file atomically to change access. Removing an approval
leaves committed connections in place.

### Allow validation and activation

Run the validator and activation writer with separate identities. Give
each the status reader's replay permissions, read access to custody
inventory metadata, NATS micro discovery and bounded replies. Provision
these streams with the protection settings shown for connection history.

| Stream | Exact subject scope | Purpose |
| --- | --- | --- |
| `PROVIDER_CONNECTION_VALIDATIONS` | `model-access.validation.receipts.*.*` | Store the validator's content-addressed receipts. |
| `PROVIDER_VALIDATION_COMMANDS` | `model-access.validation.commands.*.*` | Claim each signed-in probe and link its receipt ID before publication. |

Grant the validator stream info and message reads on both streams. Allow
publication only to its tenant's receipt and command subjects. Grant the
validator its own custody release entitlement for the approved key and
provider destination. Allow requests on
`*.model_access.v1.person.*.ProviderValidationService.ValidateConnection`.
Keep connection event publishing off this identity.

Use an independently reviewed `validations.toml`. The validator checks
the pending registration against the entire approved configuration. This
path accepts the managed Bedrock Converse or OpenAI Responses registration produced by the
signed-in writer. Use the same project, connection, binding, reference
and model pin. The person must have a validation grant.

```toml
[workload]
validator_runtime = "model-validator"
model_runtime = "model-access"
secrets_service_xkey = "<secrets service public curve key>"

[[validations]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<credential project ID>"
connection_id = "<registered connection ID>"
binding_id = "<initial binding ID>"
secret_ref = "<43-character reference from the plan>"
served_model = "<exact approved dated OpenAI model>"
catalog_model_id = "<approved catalog model ID>"
catalog_version = "<approved catalog version>"
catalog_definition_sha256 = "<64 hexadecimal digits>"
```

```sh
trogon-provider-gateway serve-provider-validations --access validations.toml
```

Upgrade the activation and Session receipt readers before deploying the
signed-in validator. Signed-in probes issue v3 receipts that include the
validation command ID. Operator probes continue to issue v2 receipts.
Both formats pin the credential version. Older readers reject v3 receipts.

Replace grants atomically. The validator checks authorization before
credential release, before sending the probe and before publishing its
receipt. It checks again after saving the receipt ID to the command
stream. Restart the validator for workload changes.

Give the activation writer stream info and message reads on
`PROVIDER_CONNECTION_VALIDATIONS` and request handling on
`*.model_access.v1.person.*.ProviderActivationService.ActivateConnection`.
Allow event publication only to the approved
`model-access.events.provider-connections.<tenant account>.<connection ID>`
subjects. It needs no release, receipt publishing or probe permissions.
Create `activations.toml` with the people allowed to activate each connection.

```toml
[[activations]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<registered parent node ID>"
connection_id = "<registered connection ID>"
```

```sh
trogon-provider-gateway serve-provider-activations --access activations.toml
```

The writer checks the expected pending revision, expiry and credential
pin against protected history, validator evidence and custody inventory.
A grant for another project cannot activate or recover this connection.

### Allow permanent revocation

Use a separate writer for the approved connections. Give its NATS identity
the status reader's stream replay permissions, NATS micro discovery, bounded
replies, and request handling on
`*.model_access.v1.person.*.ProviderRevocationService.RevokeConnection`.
Permit event publication only to each approved
`model-access.events.provider-connections.<tenant account>.<connection ID>`.
This workload needs no validator, enrollment or credential release privileges.

Create `revocations.toml` with an explicit grant for each person and target.
The writer rejects a status reader's access file.

```toml
[[revocations]]
tenant = "<tenant NATS account public key>"
person = "<person subject token>"
project = "<registered parent node ID>"
connection_id = "<registered connection ID>"
```

```sh
trogon-provider-gateway serve-provider-revocations --access revocations.toml
```

The writer checks access before replay, checks the registered parent and
current grant after replay, then checks access again before replying.
Replace the file atomically to withdraw permission. Withdrawal and signing
out cannot undo an event that was already committed.

### Connect signed-in Provider Settings

Serve the Console production build at a dedicated HTTPS origin. Serve its
entry document at `/provider-settings` and its static assets under the same
origin. Keep demo routes off this origin. Exclude query strings, request
bodies, cookies and redirect locations from proxy logs and traces.

Forward `GET /.well-known/trogonai-authentication` and its compatibility
alias `GET /auth/config` to the loopback relay before requiring sign-in.
Strip `Cookie` and `Authorization` from these requests and preserve
`Cache-Control: no-store` on responses. Before deploying the UI, verify that
both paths on the public origin return the `DashboardAuthentication` JSON
document without a session or a redirect.

For direct login, forward the following routes to the same loopback relay
and preserve the browser's Origin and cookie headers. For ingress login,
replace the first three routes with `GET /auth/session` and follow the
credential forwarding rules below.

- `POST /auth/login`
- `GET /auth/callback`
- `POST /auth/logout`
- With personal OAuth enabled, `POST /auth/provider/status`, `POST /auth/provider/connect`,
  `POST /auth/provider/reconnect` and `POST /auth/provider/disconnect`
- With personal OAuth enabled, `GET /auth/provider/callback` for the provider
  redirect and `POST /auth/provider/callback` for manual completion
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService/ListEligibleCredentials`
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderConnectionStatusService/GetConnectionStatus` for status
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderEnrollmentService/EnrollApprovedCredential` for enrollment
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderRegistrationService/RegisterConnection` for registration
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderValidationService/ValidateConnection` for validation
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderActivationService/ActivateConnection` for activation
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderRevocationService/RevokeConnection` for revocation
- `POST /trogonai.model_access.provider_management.v1alpha1.ProviderSessionService/RunSessionTurn` for one text prompt

For writes and probes the browser waits up to 45 seconds, the relay up to
40 seconds and each writer up to 30 seconds. A Session turn allows 75 seconds
in the browser, 70 seconds in the relay and 65 seconds in the worker. Disable
automatic retries at the proxy. A timeout can occur after a paid request.

For direct login, register a public OIDC client with the exact callback URI
`https://console.example/auth/callback`, substituting the deployed origin.
The issuer must advertise code flow and S256 PKCE. Its authorization, token
and JWKS endpoints must share the issuer's HTTPS origin. Use the person ID
derived by the auth callout for this issuer, subject and tenant in the
directory access file.

Run a separate relay process for the tenant. Configure authenticated TLS to
the platform NATS account with a dedicated relay identity. Grant publish to
`{tenant}.model_access.v1.person.*.ProviderCredentialService.ListEligibleCredentials`
and subscribe to `_INBOX.{tenant}.person.*.>`. Pin the tenant in both grants.
For status, grant publish to
`{tenant}.model_access.v1.person.*.ProviderConnectionStatusService.GetConnectionStatus`.
For enrollment, grant publish to
`{tenant}.model_access.v1.person.*.ProviderEnrollmentService.EnrollApprovedCredential`.
For registration, grant publish to
`{tenant}.model_access.v1.person.*.ProviderRegistrationService.RegisterConnection`.
For validation, grant publish to
`{tenant}.model_access.v1.person.*.ProviderValidationService.ValidateConnection`.
For activation, grant publish to
`{tenant}.model_access.v1.person.*.ProviderActivationService.ActivateConnection`.
For revocation, grant publish to
`{tenant}.model_access.v1.person.*.ProviderRevocationService.RevokeConnection`.
For a Session turn, grant publish to
`{tenant}.model_access.v1.person.*.ProviderSessionService.RunSessionTurn`.
Keep custody writes, stream access and secret exchange on separate identities.

```sh
trogon-provider-gateway serve-provider-console \
  --origin https://console.example --issuer "$OIDC_ISSUER" \
  --auth-mode direct-oidc --client-id "$OIDC_CLIENT_ID" --tenant "$TENANT_ACCOUNT" --port 8081
```

#### Let the ingress handle Console login

Use this mode when an ingress such as Envoy already signs users in with
OIDC. Keep the tenant and NATS permissions above. Run the relay with
one expected access token audience in place of the direct client ID.

```sh
trogon-provider-gateway serve-provider-console \
  --origin https://console.example --issuer "$OIDC_ISSUER" \
  --auth-mode trusted-proxy --proxy-audience "$OIDC_PROXY_AUDIENCE" --tenant "$TENANT_ACCOUNT" --port 8081
```

1. Register the ingress callback with the issuer. Use authorization code
   flow with PKCE and a Secure, HttpOnly, SameSite session cookie.
   Configure the issuer to include the relay's audience in the signed access token.
   In Envoy's OAuth2 filter,
   enable `forward_bearer_token` and handle `GET /oauth/logout` at the edge.
   The ingress owns login, refresh and logout.
2. Set `TROGONAI_CONSOLE_AUTH_MODE=trusted-proxy` for the Console server and
   the `pnpm run serve:relay` wrapper if used. Set `VITE_PROVIDER_CONSOLE_ORIGIN`
   to the public HTTPS origin, `TROGONAI_PROVIDER_RELAY_PORT` to the Rust
   listener port and `TROGONAI_CONSOLE_LISTEN_PORT` to a separate HTTPS port.
   By default the web server accepts only loopback connections. For a
   separately deployed proxy, set `TROGONAI_CONSOLE_PROXY_CA_FILE` to the
   absolute path of a PEM CA dedicated to that proxy's client certificates.
   This enables a network listener with mutual TLS. Keep the relay on
   loopback. Set `OIDC_PROXY_AUDIENCE` only
   for the relay and leave `OIDC_CLIENT_ID` unset. For personal connections,
   keep the provider policy and workers from the
   [direct setup](#serve-signed-in-provider-settings-locally).
   Enable `provider-settings` in [dashboard.toml](#select-dashboard-modules).
   Start the web listener with `pnpm run serve:settings` using the certificate
   and key file settings from that guide.
3. Preserve the public Host and the original Origin. Strip incoming credentials
   before the ingress sets one Bearer access token in `Authorization` on
   protected requests. Keep discovery public and credential-free. Preserve
   the provider consent cookie on `/auth/provider/callback`. The Console
   forwards the session tag on writes to detect a tab showing a prior login.
4. Verify discovery reports `external` sessions and a `trusted-proxy` method.
   After login, `GET /auth/session` returns a public identity with
   `external: true`. A missing, expired or invalid token returns `401`.
   **Find credentials** still requires a directory grant for the verified
   person and project. Without that grant the request returns `403`.

The relay verifies the signature, issuer, audience, subject and expiry.
It ignores forwarded usernames and local sign-in cookies. A signed `sid`
keeps an in-progress provider consent bound to the same login across token
refreshes. Without it, a changed token requires starting consent again.

#### Check access to Provider Settings

For OpenAI, open `/provider-settings`, sign in, choose OpenAI, enter the project ID and select
**Find credentials** to list eligible OpenAI references. To enroll a staged
key, enter the plan's **Approved custody reference** and select **Enroll
credential**. Never enter a provider key. After confirmation, select **Find
credentials** again with a directory read grant for the same project.

If confirmation is lost, retry manually with the same project and reference.
The writer can recover an active initial version and confirm or publish its
matching inventory entry without reading the mounted key again. It refuses
to overwrite a conflicting record. The demo's connection editor still uses
local data.

To register a connection, select an eligible credential, enter the approved
connection ID and dated model, then select **Register connection**. The
receipt shows the binding ID and revision when the connection entered
Pending. If confirmation is lost, **Retry registration** resends the same
command from memory. A retry can confirm an earlier registration even after
revocation. It cannot reopen the connection. Check the current status after
a reload or account change.

To inspect a registered connection, enter the project and connection IDs
and select **Check connection**. The revision identifies the last committed
transition. Check again after an operator changes the connection. An active
connection still requires separate Session authorization for inference.

For an Active connection with a Ready Session, enter up to 3,072 UTF-8
bytes in **Session prompt** and select **Send prompt**. The Console sends
one request with a fresh turn ID and the revision you checked. It shows
the recorded answer and provider-qualified model. To submit a new turn,
check the connection again. If the result is uncertain, check Session
history before sending another prompt. Signing out hides the response
but cannot undo a provider charge.

For a Pending connection, select **Validate connection** to send one
short request to the configured provider. This can incur a charge. The connection remains
Pending. Select **Activate connection** while the receipt is valid, within
60 seconds of issuance. Check the connection again for its current status.

If a reply is lost, select **Retry validation** or **Retry activation**.
The browser keeps the original command in memory. A duplicate validation
can recover an unexpired receipt for the same person and pending revision.
The validator saves the receipt ID before publishing the receipt. A retry
can recover the published receipt even if the validator stopped before
recording success. It verifies the receipt, command ID, current approval
and custody mapping. The saved ID alone cannot activate a connection.

If the validator stopped before saving the ID or the receipt never
appears, the command stays unconfirmed. Retrying the same command cannot
send a second probe. Checking status and starting a new validation creates
a new command and may incur another charge. An activation retry can confirm
a committed transition after receipt expiry or subsequent revocation.

To permanently revoke a pending or active connection, select **Revoke
connection**. Review the project, connection ID and revision before selecting
**Confirm revocation**. If the outcome is uncertain, **Retry revocation**
resends the same command ID and expected revision. The writer checks the
recorded transition before applying a new one. The browser keeps the retry
in memory only. After a conflict, reload or account change, check the
connection again. Revocation leaves the credential in custody.

Run a single relay instance or keep a browser on the same instance. Login
state and sessions live in memory and disappear on restart. A login expires
after five minutes. The session expires at the earlier of the ID token
deadline and one hour. Signing out or starting a new login ends the local
session immediately. The relay discards pending replies for that session.
The new account needs its own project permissions. Switching accounts or
signing out cannot undo a committed command. The identity provider controls
its own sign-in session.

### Enable personal OAuth

Use this path for an approved authorization-code connector with PKCE,
a user identity probe and a Responses or Messages API over HTTPS.
Open `/provider-settings?view=personal` to connect in the browser.
TrogonAI starts sign-in and the credential broker manages refresh.
No provider CLI is required. The provider must authorize the application
for the selected model and account. A successful OAuth callback alone
does not establish subscription billing. The webhook ingress
gateway has no role in this flow. Omit `--provider-oauth` to keep the
Console limited to administrator-managed connections.

1. Register the exact HTTPS callback `/auth/provider/callback` on the
   Console origin in the provider app and its trusted metadata. Keep the
   Console OIDC callback at `/auth/callback`. Route both to the same
   Console instance as login. Exclude query strings, cookies and
   redirect headers from proxy logs. Allow top-level form navigation
   to the approved authorization endpoint.
1. Provision a private file-backed JetStream KV bucket
   `MODEL_OAUTH_PERSONAL_LINKS` without expiry or total size or message
   limits. It holds the original request ID per tenant, person, project,
   release and account slot. Provision `MODEL_OAUTH_BROWSER_PROOFS` with a positive
   TTL of at most ten minutes. Only the trusted Console may publish
   these proofs. Permit the Connections resolver to read them. Keep both
   buckets in the tenant account without mirrors or sources.
1. Serve the Connections control methods `StartConnect`, `Reconnect`,
   `GetConnectionStatus` and `Disconnect` on
   `{tenant}.connections.v1.person.{id}.ConnectionControlService.{method}`.
   Restrict publishing and reply inboxes to the authenticated Console.
   Compose `TrustedConsentResolver` with `BrowserConsentTrust` and
   `ConsentControl` with `OperatorAdmission::personal_consent`. Use the
   current initiator key ring and state signing version. Bind the
   attempt directory with `ConsentRuntime::with_callback_directory`.
   Use `ConsentRuntime::callback_ingress` with the same tenant, approved
   authorization metadata, state authority, browser bindings, callback
   sealer and NATS code exchanger. If the provider returns a client ID,
   it must equal the one already registered for that attempt.
   Configure the callback receiver with the Console sender public key,
   the matching browser binding key and a registered receiver key.
   Start the protected exchange, account verification and promotion
   workers before enabling consent.
1. Pass `--provider-oauth "$PROVIDER_OAUTH_POLICY"` to
   `serve-provider-console`. The TOML file takes these string fields.

   | Fields | Value |
   |---|---|
   | `label`, `project` | Account label and custody project |
   | `connector_id`, `release_id`, `definition_digest` | Approved release and its hex SHA-256 digest |
   | `authorization_endpoint` | Exact HTTPS authorization endpoint without query or fragment |
   | `callback_service` | Registered Console sender service ID |
   | `sender_public_key`, `receiver_public_key` | Distinct public XKey pins |
   | `sender_seed_file`, `browser_binding_key_file` | Protected mounted paths for the sender seed and raw 32-byte browser key |

1. To offer multiple personal accounts on the same connector, append
   account entries to the policy file after the top-level fields.

   ```toml
   [[additional_accounts]]
   slot = "work"
   label = "Work"
   ```

   The top-level `label` names the existing `default` account. Each person
   can authorize a different provider identity for each slot. Labels identify
   the choices in the picker. They never confer access. Keep slot IDs stable
   when changing labels or reordering the list. Disconnect a linked account
   before removing its slot. Removing configuration alone leaves the grant
   in Connections.

   Configure at most 16 accounts including the default. Use distinct labels
   and unique slot IDs matching `[a-z][a-z0-9_-]{0,47}`. Reserve `default`
   for the top-level account.
1. To offer multiple OAuth providers in the same project, set the top-level
   `provider` display name before the first TOML table. Append one
   `[[additional_providers]]` table per additional connector. Replace the
   example values with the approved release and endpoint. Keep the existing
   top-level callback, project and primary connector settings.

   ```toml
   provider = "Primary provider"
   # Keep the other top-level settings here.

   [[additional_providers]]
   provider = "Second provider"
   connector_id = "second"
   release_id = "approved-release"
   definition_digest = "<64 hexadecimal characters>"
   authorization_endpoint = "https://login.example.org/authorize"
   accounts = [
     { slot = "second-personal", label = "Personal" },
     { slot = "second-work", label = "Work" },
   ]
   ```

   Give each provider a distinct name and connector ID. Account labels
   may repeat across providers. Slot IDs must be unique across the entire
   policy, which supports up to 16 accounts including the default.
   Keep the same slot bound to the same connector across deployments.
   Deploy the updated Console UI before enabling the new fields.

   With multiple providers, every authorization server must include the
   [RFC 9207 issuer](https://www.rfc-editor.org/rfc/rfc9207) in responses
   to the shared callback. Connections checks it against the issuer pinned
   for that attempt. This applies to automatic and pasted callbacks.
   Existing single-provider policies can omit `provider` and keep their
   current issuer requirements. Only configure a provider here when its
   app supports delegated OAuth.
1. In **Provider Settings**, select **Connect or manage accounts**, choose the
   provider and account if shown, then select **Connect with OAuth**.
   Approve access at the provider. Returning
   to Console triggers a status read. A redirect alone cannot activate
   the account. Use **Reconnect with OAuth** when the grant needs
   renewal. Disconnecting withdraws the account from future use.
1. For the [Session host](#serve-a-signed-in-session-from-the-host),
   select the approved model, provider app and HTTP proxy binding.
   Set `PersonalRoute.protocol` to match the admitted plan.

   | Host selection | Model pin | Allowed request |
   | --- | --- | --- |
   | `PersonalProtocol::Responses` | Dated OpenAI model | `POST /v1/responses` |
   | `PersonalProtocol::Messages` | Pinned Claude release such as `claude-sonnet-4-6` | `POST /v1/messages` with signed `anthropic-version: 2023-06-01` |

   Allow only the selected path and headers in the proxy policy. For
   [native Messages clients](../trogon-model-access/README.md#native-passthrough),
   permit the signed JSON and SSE variants the client needs, including
   approved beta options and the count path. The native client supplies
   its own conversation and output limit.

   For the Harness and the opt-in Session adapter, each request carries one user prompt of up to 3 KiB and requests at most
   4,096 output tokens. Messages requires one complete assistant text
   block with the exact model ID. Tool calls are outside this contract.
   To enable [local clients](../trogon-model-access/README.md#serve-local-messages-clients)
   on a streaming Messages account, allow the additional signed
   `POST /v1/messages/count_tokens` with `Accept: application/json` and the
   same signed API version. The count returns a single JSON response.

   To stream text to the Harness, set `transport_profile` to
   `HTTP_TRANSPORT_PROFILE_MODEL_SSE_HTTPS_V1` on both the release's
   proxy profile and the Session grant's `ProxyBinding`. Select the OAuth
   authorization code flow with bearer injection. Use a dedicated model
   destination without file import rules or a buffered response policy.
   Allow the signed `Accept: text/event-stream` header. The host sets
   `stream` to `true` in the JSON body. Changing the profile requires
   a new plan and grant. Existing finite bindings keep JSON responses.

   Connect directly to the relay over HTTPS with HTTP/1.1. Buffering or
   rewriting the chunked response can hide interruption or delay text.
   [Model Access](../trogon-model-access/README.md#personal-oauth-and-credential-refresh)
   treats text as provisional until the relay confirms completion.
   The Console's `RunSessionTurn` RPC returns the sealed answer once.

   Call `PersonalRoute::bind` with the authoritative connection before
   plan admission. Generate the attempt keys with
   `AttemptConfirmationKey::generate_with_relay_key`. Have Connections
   grant the exact Session attempt, agent revision, plan digest, key
   thumbprint, account authorization generation, role and destination.
1. Install the live Connections policy reader with
   `NativeBroker::with_personal_project_authority` before starting
   stored OAuth. Configure protected project history. The reader must
   check the owner against the exact tenant and custody project on each
   use. The broker denies personal access when the reader is absent.
1. Supply the same expiry, grant reference and binding ID to
   `OAuthRelay::new`. Pass the relay, route, Connector runtime and grant
   reader to `PersonalOAuth::new`. Use `SessionStorage::attach_personal`
   and run the approved Session worker. Token refresh remains in the
   broker. The personal worker refuses direct credential dispatch.
1. Send a prompt and verify one assistant completion in Session history.
   Repeat the same turn ID through the RPC to check replay without
   another provider charge. Verify that another person, a stale revision
   and a disconnected account cannot submit a turn.

Local tests use a loopback issuer, synthetic Connections replies and a
test relay. Hosted acceptance requires the provider's approved application,
live project permissions, the credential broker, a working relay and the
authorized Session host.

### Complete sign-in from another browser

1. In the signed-in Console, select a provider and account. Select
   **Connect with OAuth** or **Reconnect with OAuth**. Verify the provider
   domain in the dialog, then select **Open link**. The server redirects
   the new tab directly to the approved sign-in page. Keep the original
   tab open and start only one sign-in at a time per browser.
1. Complete consent with the provider. The Console checks the selected
   account every three seconds for up to ten minutes. Closing the dialog
   leaves the attempt in progress. Use **Finish sign-in** to reopen it or
   **Check again** to refresh the account after automatic checks stop.
1. If the other browser cannot complete the redirect, copy your own complete
   HTTPS callback URL into **Callback URL** in the original tab. Select
   **Submit callback URL**. Treat this URL as private. Never send it to support.
1. Wait for the connection to become active. Verify the selected account
   before submitting a prompt. Switching accounts clears the previous answer.
   A prompt already sent may still finish on the original account.

The Console accepts only its exact registered provider callback address.
A localhost redirect for a different client or a Claude Code login cannot
complete this flow. The same-origin POST submits the URL in the body. It
uses the same signed-in person, browser binding and sealed Connections
handoff as the automatic GET. Keep the provider registered for GET redirects.
The POST returns 204 with a local settings location identifying the matched
account. The Console reads its status again before enabling a Session.

### Register, validate, and activate from the operator CLI

If you registered in signed-in Provider Settings and want to continue
from the CLI, skip the operator
registration command. Use the connection ID, binding ID and model from
that registration in the route settings. Continue with the independent
validator and operator activation steps below.

For operator registration, use the separate Console demo connection
editor to configure one managed OpenAI Responses
offering with a dated model name and its approved catalog pin. On the bearer
binding, import `provider-credential.json` or enter the opaque reference. The
import must match the connection's parent, provider, and endpoint. Use
**Download provider registration** to get the binary registration. Use its
connection and binding IDs and the model name in the route settings above.
The Console's in-browser demo stores its own connection records.

```sh
trogon-provider-gateway provider-connection --settings model-route.toml \
  register --registration provider-registration.binpb --command-id "$REGISTER_COMMAND_ID"
trogon-provider-gateway provider-connection --settings model-route.toml show
```

Provision `PROVIDER_CONNECTION_VALIDATIONS` with the same protection settings
and exact subject scope `model-access.validation.receipts.*.*`. Only the
independent validator may publish receipts. Give management and inference
`STREAM.INFO` and `STREAM.MSG.GET` access on the validation stream.

The validator receives its catalog pin from independently approved
configuration. Use the validator's NATS identity with read access to the
connection and custody streams, its own release entitlement, and write access
to receipt subjects.

```json
{
  "runtime_service": "model-validator",
  "served_model": "<exact approved dated OpenAI model>",
  "catalog_model_id": "<approved catalog model ID>",
  "catalog_version": "<approved catalog version>",
  "catalog_definition_sha256": "<approved catalog definition digest>"
}
```

```sh
trogon-provider-gateway provider-connection --settings model-route.toml \
  validate --validator-settings validator.json
```

Validation sends a bounded request to the official OpenAI Responses endpoint
with response storage disabled. It checks the returned model against the
independent pin. This endpoint does not provide the stable subject evidence
used by Model Access, so this workflow requires the subject to be omitted in
the registration. The receipt binds the observed credential version to the
pending revision. Switch to the management workload's NATS identity before
activation.

```sh
trogon-provider-gateway provider-connection --settings model-route.toml \
  activate --validation-id "$VALIDATION_ID" --expected-revision "$PENDING_REVISION" \
  --command-id "$ACTIVATE_COMMAND_ID"
```

Run the streaming request above with the inference workload's NATS identity.
If custody rotates the key, inference refuses to use that replacement under
the old receipt. Register and validate a new connection for the rotated key.
Revoke the old connection using its current revision.

```sh
trogon-provider-gateway provider-connection --settings model-route.toml \
  revoke --expected-revision "$CURRENT_REVISION" --command-id "$REVOKE_COMMAND_ID"
```

Generate a UUID for each new management command and preserve it with the exact
arguments and revision when retrying. A mutation returns the revision and
lifecycle of its committed transition. Use `show` for the latest state.

## Ready Session route checks

`SessionRoutes::verify_ready` joins the opt-in managed Session profile to an
active provider connection in the configured tenant and Session namespace.
It checks the current attempt and plan digest, project, provider model,
catalog pin, connection and binding configuration digests, validation receipt
and custody key identity. It rechecks the provider history and Session head
before returning a `VerifiedReadyRoute` snapshot.

For an in-process host, supply `ApprovedLaunch` from the authenticated
execution inventory and `ApprovedPrimaryAccess` from the model owner. Pin
the tenant, Session, attempt, approved plan digest, reader, model, audience
and exact driver release independently of the submitted request. Give each
owner a separate Tokio watch channel and a deadline. The owners retain
the senders. A false update withdraws access. Any update invalidates
outstanding leases even if the owner immediately restores access. Dropping
a sender denies new grants and terminates existing ones. These adapters
require a host that authenticates those records and publishes changes.

For JetStream-backed approvals, use the
[independent Session approval procedure](../../../../docs/how-to/serve-team-rosters.md#publish-independent-session-approvals).
Use `session-approval-config` offline to export stream and identity grants.
Each owner can then [publish or withdraw one decision](../../../../docs/how-to/serve-team-rosters.md#publish-or-withdraw-a-decision-from-the-command-line)
with `session-approval` over TLS. Keep the original decision, expiry and
approval revision in the owner's authenticated inventory.
Use [`session-worker-check`](../../../../docs/how-to/serve-team-rosters.md#check-worker-approvals-before-launch)
with the separate reader identity to check the launch and primary decisions
for one attempt. For a managed handoff, use
[`session-assignment-check`](../../../../docs/how-to/serve-team-rosters.md#check-all-five-approvals-for-a-managed-assignment)
to check those decisions together with source access for the supervisor,
reader and outcome writer. Use
[`session-handoff-check`](../../../../docs/how-to/serve-team-rosters.md#check-sender-and-recipient-approvals-together)
to check both assignments together when one could change during the
other lookup. Only the running Session owner retains the watches.
`AttemptApprovals` stores one digest and absolute expiry per decision.
The launch digest covers the execution subject, original start
digest, artifact measurements and both public keys. The primary digest covers
the reader, audience, plan, model and encoded driver reference. The scheduler
and exit observer each approve the execution service principal and exact
command bytes under separate subjects. All four digests include
the tenant, Session key and attempt. The source owner separately approves
each principal for an exact tenant, Session key and plan digest under a
unique grant ID. These grants can span attempts. A new reader needs the
original trusted inventory. The records cannot reconstruct it. The broker authenticates the
issuer through separate subject grants. A principal that can write a role's
subject is trusted to issue that kind of approval.

Configure `SessionRoutes` with a trusted `ReadyEvidenceReader` and a separate
`ReadyLaunchAuthority`. The launch authority must authenticate the execution
subject, pin the supervisor public key and expected host, supervisor, native
product and adapter measurements, and register a fresh confirmation public
key per attempt. It must bind these to the tenant, Session key, attempt and
SHA-256 of the original plaintext `ExecutionAttemptStarted` bytes. Use an
independent launch record and release registry. Never take these values
from the request or evidence bucket. Return a revocable lease with a bounded
deadline. Withdrawal or expiry during provider lookup rejects the result.

Model Access calls `SessionRuntime::authorize_ready_evidence` and uses the
opaque locator from that authorized Session history. Scope the lookup to
the tenant, Session key and execution attempt and stream the entire object.
Opening and reading share a five-second deadline. Empty objects and objects
larger than 64 KiB fail verification.

For JetStream, provision a dedicated file-backed Object Store containing
only non-secret Ready attestations. Use limits retention, discard new, rollups
and synchronous persistence. Disable expiration, per-message TTL, mirroring,
sources, republishing and subject transforms. Give the reader stream info
and message get access to `OBJ_<bucket>` and reply inbox access. This
workload must be trusted to read the entire bucket.

In the trusted supervisor, bind `JetStreamReadyEvidencePublisher::bind`
to the existing bucket, tenant and Session namespace. Use a dedicated
identity with the reader permissions plus publication on
`$O.<bucket>.C.*` and `$O.<bucket>.M.*`. Keep write access off the Model Access
reader.

For JetStream decisions, use `session-approval-config --output scheduler`
and `--output exit-observer` with the public tenant account. For Session
source grants, pass `--output source`. That identity can publish approval
records only on `<account>.model-access.approvals.source.*`. Under the
reader identity, call `watch_plan_sources` with the approved registry plan
and each caller's grant. Pass the resulting owners to
`SupervisedSessionScope::open` with the authenticated executor identity.
Obtain the start approval through `watch_start` and pass it to
`SupervisedSession::bind_attempt`.
After termination, pass the independent `watch_end` approval to
`end_approved`. Keep the attempt handle in the execution service throughout
its lifetime.

Use `session-approval-config --output turn` for the independent turn owner.
Only that identity can publish to `<account>.model-access.approvals.turn.*`.
The reader can watch the decision but cannot authorize a prompt. See
[Approve one managed turn](../../../../docs/how-to/serve-team-rosters.md#approve-one-managed-turn)
for the execution and confirmation steps.

For in-process decisions, bind the scheduler's original
`StartExecutionAttempt` bytes and its withdrawal signal and deadline with
`IssuedExecutionCommand::bind`. Use one signal per decision. A change or
closed channel invalidates that decision permanently. Build `IssuedLaunch`
from the authenticated tenant, Session key, service principal and command.
Keep the Session store, codec and plan owner scoped to that same tenant.
Never accept a launch decision from the Session reader.

Create a `SupervisedAttempt` with those dependencies. Call `start` and use
the returned digest of the recorded Started fact in `ReadyLaunch`. Keep
the handle for retries. The supervisor then performs these steps.

1. Generate an `AttemptConfirmationKey`. Register its `public_key()` with
   the launch authority through the authenticated launch channel. Keep the
   private key in the supervisor.
2. Call `prepare` on the key with the measured `ReadyLaunch`, the
   `ReadyConfiguration` and the bound publisher. Supply the plan digest,
   registered extension id and version, definition digest, original
   AgentConfiguration digest and effective native configuration digest.
   The key can prepare only one attempt.
3. Sign `SupervisorReady::supervisor_message()` with the authenticated
   supervisor's Ed25519 signer. Pass that signature to
   `SupervisorReady::publish`. It adds the confirmation signature, verifies
   both signatures and reads back the stored object before returning a claim.
4. Call `SupervisedAttempt::register_ready` once with the execution
   owner's independently approved launch and the original supervisor.
   Record the claim in `ready_attestation_ref` and pass the original
   `MarkExecutionAttemptReady` bytes to `mark_ready`. The writer checks
   the admitted plan, launch and confirmed publication before appending.
   Retain the same
   `SupervisorReady` handle for the life of the attempt. Concurrent retries
   reuse the confirmed claim and recheck its bytes. A missing or changed
   object fails the retry. A failed initial write can leave an unreferenced
   object. Never announce readiness without a confirmed claim.

If the supervisor exits, bind the exit observer's independently authorized
`EndExecutionAttempt` bytes and call `SupervisedAttempt::end`. The exit
decision can survive withdrawal of the start decision. A replacement starts
with a fresh attempt ID, key and launch record.

In the Session host, bind `JetStreamReadyEvidenceReader::bind` to the same
bucket, tenant and Session namespace. Give both the reader and the launch
authority to `SessionRoutes::new`. Both adapters derive the object name with
`ready_evidence_object_name`. The reader rejects links, inconsistent
metadata, more than 64 chunks, extra chunks and changes of bucket identity.
Rebind both adapters after replacing the bucket.

Model Access compares the original bytes against the Ready claim's SHA-256
digest before and after provider lookup. The v1 object contains exactly two
64-byte detached signatures in supervisor then confirmation order. The
Model Access service reconstructs both signed messages from the launch and Session,
checks the remote subject when recorded, and verifies both signatures.
The snapshot exposes the RFC 7638 confirmation thumbprint, plan identity,
launch and validated credential pin for grant admission.

## Primary request dispatch

A supervisor can request one text response from the model pinned
in its Session. This library supports an in-process grant for the primary
Bedrock Converse or OpenAI Responses route with empty selection parameters. The model service
owns the grant, its replay history and both authority leases. Keep them
outside the guest.

### Provision the primary invocation stream

Before enabling managed dispatch, provision `PROVIDER_PRIMARY_INVOCATIONS`
in the model service's JetStream account. Use exactly the subject filter
`model-access.invocations.primary.*.*`. Use file storage, synchronous
persistence, acknowledgements, atomic publish and limits retention. Deny
deletes and purges. Disable expiry, rollups, transforms, message counters,
mirrors, sources and republishing. Leave per-subject message counts unlimited.
If you bound total bytes or messages, discard new writes when full. Monitor
capacity since every invocation adds a permanent record.

Give the model service stream INFO access and permission to publish to
`model-access.invocations.primary.<tenant>.*` for its tenants, with replies
on its own inbox. Keep stream administration separate. Open the existing
stream with `PrimaryInvocationLedger::open`. Pass it alongside the connection
history, validation receipts and custody inventory in `SessionProviderStores`
to `SessionRoutes::new`. All replicas and replacement grants must use the
same history. Stop dispatch if that history is lost. Opening a fresh stream
cannot recover earlier claims.

### Provision the managed completion journal

Before enabling the managed host backend, provision
`PROVIDER_PRIMARY_COMPLETIONS` with the same protection settings as the
invocation stream. Use one filter per approved tenant,
`<tenant>.model_access.v1.primary_completion.*.*`. Keep the account key
literal. A leading wildcard overlaps the JetStream API.
Allow for a sealed envelope of up to 262,144 bytes plus headers. Monitor
capacity and key retention. Each completed generation adds one permanent
encrypted record even after the Session confirms it.

Give the trusted backend stream INFO and message lookup access and publish
permission on `<tenant>.model_access.v1.primary_completion.*.*` for its
tenant. A stream lookup permission can read records across tenants. Keep
this identity separate from the guest and limit its opening leases to the
approved tenant and stream. Reserve administration for the operator.

Open `PrimaryCompletionJournal::open` with the JetStream context, tenant
and an `Arc` implementing `LeaseForSeal` and `LeaseForOpen` from
`trogon-sealing`. Use the dedicated series
`<tenant>.PROVIDER_PRIMARY_COMPLETIONS`. Preserve access to prior key
generations across host replacement. The journal authenticates the subject,
message ID and concrete command type. It stores the original encrypted
`CompleteAssistantMessage` before the Session write. Only the Session
writer can confirm the outcome.

### Provision sender recovery for a preissued Team Session

For the journaled sender, provision `PROVIDER_SENDER_RECOVERIES` with
the completion stream’s protection settings and the literal tenant
filter `<tenant>.model_access.v1.sender_recovery.*.*`. Use the separate
key series `<tenant>.PROVIDER_SENDER_RECOVERIES`. Grant only the trusted
Session owner stream INFO, lookup and tenant-scoped publish access.
The journal retains one sealed record per Session and Ready attempt.
Keep both journals and their key generations available after replacing
a connector. A recovery record cannot issue a new assignment or restore
a retired binding.

### Record the user prompt and generation

After Ready, call `SessionRuntime::record_user_message` with the
authenticated caller, Session key, attempt ID, plan digest and original
`RecordUserMessage` bytes. Implement `ManagedUserMessageWriter` to
authorize prompt submission. Supply one user text block, a creation
timestamp and a canonical non-nil message UUID. Wait for confirmation.

Call `SessionRuntime::start_assistant_message` with the
authenticated caller, Session key, attempt ID, plan digest and original
`StartAssistantMessage` bytes. The deployment must implement
`ManagedAssistantWriter` to authorize this caller and generation under a
live lease. Wait for confirmation before requesting a grant.

Use the same Session and turn IDs, a distinct canonical lowercase
hyphenated non-nil UUID as `message_id`, and `openai/<dated-model>` as
`model`. Leave `settings` unset. Preserve this identity across redelivery.
The single-prompt driver cannot select a generation from a tool loop.

The assistant message UUID identifies the invocation. The model service checks the
sealed Session history at grant issuance, admission and again before sending.
It refuses a turn with multiple starts, a turn continued from an earlier
attempt, a delayed write issued by a different attempt, or a start that
disagrees with the pinned model. The same attempt must have exactly one
recorded user prompt on that turn. A valid signature over a different
prompt cannot authorize it. The launch, model policy and custody checks
still apply.

### Dispatch a signed request

1. Keep the routes and Session runtime in `Arc` handles. The model service
   calls `SessionRoutes::issue_primary` with the runtime, authenticated
   principal, Session key, attempt, plan digest and a
   deployment-owned `PrimaryGrantAuthority`. The authority must independently
   approve the principal, audience, exact model and driver release. Session
   read permission alone cannot authorize a call. The service rechecks
   the live route after policy lookup.
1. Resolve the invocation UUID with `grant.primary_invocation_id(turn_id)`.
   Convert the request once. For Bedrock, the host uses the canonical
   request of the pinned API with a single user text block and
   `inferenceConfig.maxTokens` set to 4096. InvokeModel adds
   `schemaVersion: "messages-v1"`. The proof names the API and includes the exact
   regional URI, including the model path. For Responses, use exactly
   the pinned `model`, nonempty string `input`, `stream: true`, `store: false`
   and `max_output_tokens: 4096`. The decoded `input` must match the exact
   UTF-8 text of the recorded prompt, including whitespace. The JSON body
   limit is 4 MiB. Each original Session fact must fit within 131,072 bytes.
   Upgrade the trusted request builder and grant verifier together. Older
   requests omit the output limit and fail admission. Changing the body
   after signing invalidates the proof.
1. The trusted supervisor calls `SupervisorReady::prove_primary` with the
   opaque ticket, its configured audience and the invocation. The proof
   binds the grant, audience, Ready measurements, selection, route, operation
   and exact body bytes to the attempt key. Preserve those bytes.
1. The model service calls `PrimaryGrant::dispatch` with that invocation,
   proof and the deployment's native release client. Dispatch already calls
   `admit`. Calling it separately consumes the invocation ID. Reuse the
   original ID across redeliveries. Never restart an earlier turn on a
   replacement attempt when the outcome is uncertain.
1. Pass `PrimaryStream::chunk()` to the approved driver. Both Bedrock APIs buffer up
   to 512 KiB and requires one complete assistant text block, `end_turn`
   and consistent token usage. Responses requires a successful terminal event before
   reporting completion. Dropping the stream stops the local connection.
   An interrupted send or read can leave the upstream outcome unknown.
   Do not retry automatically or issue a replacement ID for the same call.

Admission conditionally writes a fixed marker to the tenant and invocation
UUID subject before preflight or custody release. The expected last subject
sequence is zero. Only a confirmed first write permits dispatch. The marker
records no prompt, response or credential data. Even a changed request body
or a new grant cannot reuse the ID. An unconfirmed claim stops dispatch.
An existing claim cannot tell you whether the provider received the request.

Dispatch checks the current Session, provider and leases, pins public DNS
results for the approved regional Bedrock or Responses URL, then resolves the active
binding again. Custody must release the exact validated key and version with
the invocation UUID as the audit correlation ID. After release the service
rechecks the Session and provider before sending the signed bytes. These
history reads cannot make a network write atomic with revocation. The
transport checks the credential hold and both leases on outbound writes.
It rejects redirects. HTTP 200 must carry one content type matching the route,
`application/json` for Bedrock or `text/event-stream` for Responses.

A grant expires at the earliest original lease deadline or after 60 seconds.
The service can revoke it earlier with `revoke()`. Expiry and withdrawal
also interrupt pending stream reads. Each grant reserves up to 1,024 IDs
locally, including unsuccessful claim attempts. It refuses further IDs
without evicting entries. A new grant needs fresh approval. An old proof
fails against a new ticket.

### Bind a managed Harness turn

#### Serve a signed-in Session from the host

The deployment that owns the Ready attempt starts
`trogon_model_access::provider_connection::session_rpc::SessionWorker::run` with authenticated
TLS NATS settings and its shutdown signal. This is a host library entry
point. Starting the Console relay or running `model-request` alone does
not install a worker.

1. Call `SessionStorage::attach` with the approved launch, managed plan
   admission and Session codec. It opens the existing Session writer,
   snapshots, Ready evidence, connection history, validation receipts,
   custody inventory and invocation ledger. Pass the resulting routes
   and runtime to the worker alongside `ApprovedPrimaryAccess`.
   For multiple accounts, call `SessionWorker::run_many` once with the
   approved workers for one tenant and person. Supply a separate Ready
   Session and guest lease for each project and connection. Duplicate
   routes and mixed owners fail installation. Running competing workers
   separately on the same subject cannot select an account reliably.
   Grant the host subscription to exactly
   `{tenant}.model_access.v1.person.{id}.ProviderSessionService.RunSessionTurn`,
   NATS micro discovery and bounded replies. Only the authenticated relay
   may publish requests for that person.
1. Supply `TurnHost` with the confirmed supervisor, installed driver release,
   deployment audience, outcome writer, completion journal and custody
   release client. Use independent sources for the installed release and
   the policy approval. Supply `BoundHost` with the measured guest, a host
   lease for this attempt, clock and workspace root.
1. The worker checks the Ready proof, guest digest, model policy and
   journal before subscribing. Both launch and policy leases must remain
   live. Withdrawal or expiry retires that Session. Other approved
   accounts remain available until their own leases end or the host
   shuts down. A missing, busy or revoked account never falls back to a
   different one. Replace the approved set when installing a new attempt.
1. Each call checks the person, project, connection and revision before
   recording the prompt and starting a generation. A repeated turn ID
   can recover the same sealed completion. A recorded start without a
   confirmed result cannot trigger another provider request. A changed
   prompt with the same ID is rejected.

#### Bind the primary backend

Use `PrimaryGrant::bind_primary` for a Harness turn. The returned backend
performs conversion, proof and dispatch itself. Keep the grant in an `Arc`
until the operation ends. Dropping the final grant handle revokes open streams.

1. Attach the Session runtime with `SessionStreamProfile::open_writer`
   using a workload authorized for this Session. Implement
   `ManagedOutcomeWriter` to verify the observed result and authorize
   the trusted writer. Keep this identity outside guest inputs.
1. Build a `PrimaryHostOperation` with the recorded `turn_id`, the
   authenticated `outcome_writer` principal, an `Arc` for the tenant's
   `completions` journal, the confirmed supervisor, its configured audience, the model service's
   release client and the installed `ModelDriverRef`. Read that reference
   from the independently approved driver release. Copying it from the
   Session would defeat the comparison.
1. Call `grant.bind_primary(operation)`. It resolves the recorded message
   UUID and checks the audience, exact driver version, definition digest
   and translation contract. It also checks that the model name, 64 KiB
   of answer text and 1 KiB of metadata fit in one Session fact.
   Retain the concrete backend in an `Arc` for recovery.
1. For the bound Harness profile, identify the guest as the product
   artifact in the launch record. Pass the `durable-bound-embed` bytes and
   the SHA-256 from the trusted release registry to
   `headless::ManagedComponent::compile`. It checks the bytes before
   compiling them. The supervisor and launch authority must agree on that
   measurement in Ready evidence. The host rejects a guest whose digest
   differs from the product approved for this attempt.
1. Call `headless::run_managed_component` with that guest and a
   `HostState` scoped to the authenticated Session. Leave its provider slot empty. Pass a
   `ManagedTurn` with a clone of the backend, the host lease and clock,
   the recorded prompt and an optional timeout. The host obtains the model
   and binding from the backend. A replacement grant for the same operation
   retains that binding. Another turn or writer gets a different binding.
   Hosts that drive the guest directly can use `HostProviderService::managed`
   with their store scope and independently measured product digest.
   Set `providerRequestProfile` to
   `managed-user-text-v1` in the guest configuration. The headless runner
   selects this profile automatically. Managed backends refuse the unbound import.
1. Use this profile only for a plain text turn. The guest sends the single
   user message to `openai/<dated-model>`. Before the agent adds context,
   the guest records the submitted UTF-8 byte length and hash. It verifies
   the original text at that boundary and excludes appended context notes,
   the local instruction prefix, tool catalog and generation defaults.
   Do not use this profile for a workflow that relies on system instructions
   or tool calls. The backend requires the recorded prompt
   digest to match and refuses other models, instructions,
   conversation history, images, tools and generation overrides. A request
   deadline can shorten the grant lifetime for this turn. The host admission
   hook runs after serialization and before dispatch. A second submission
   cannot start another provider call through this backend.
1. Consume text deltas and the final completion. The driver requires a
   nonempty text delta and a successful `response.completed` event. It
   validates final text and model identity when supplied. It rejects tool
   calls, reasoning and partial streams. The host requests at most 4,096
   output tokens. The driver independently counts UTF-8 bytes across all
   deltas. It withholds the entire delta that would exceed 64 KiB. Excess
   text or reported output usage above 4,096 tokens ends the stream with
   `OutcomeUnknown` and leaves the turn unresolved. Dropping the event
   stream cancels local reads. Never retry uncertain delivery automatically.
1. Treat deltas as provisional. The backend emits `Finished` only after
   confirming the sealed assistant completion, including reported input
   and output token counts. It first rechecks the Session and the provider
   connection. A disconnect during the reply yields `OutcomeUnknown` and
   nothing is sealed. If that check is unavailable, a stored-key reply is not
   sent to the Session and is sealed for recovery only when the journal write
   succeeds. A failed write yields `OutcomeUnknown`.
   Call `reconcile_completion()` on the retained backend to retry
   persistence of its original command. This can also retry an interrupted
   journal write. It rechecks access and refuses after a disconnect.
1. After a restart, check the authenticated Session outcome first. If the
   same generation is still pending, issue a fresh grant for the original
   attempt, reader and audience. Bind the same turn and writer, then call
   `recover_completion()` before considering any further action. The backend
   rechecks access, opens the sealed command and submits it to the Session
   writer without calling the provider. A changed writer, prompt, approval,
   route or attempt cannot recover an earlier answer. If the host stopped
   before durable staging, the journal may have no record. Leave the turn
   unresolved. A missing record never authorizes another generation.
1. For a confirmed cancellation or other definitive failure, the trusted
   runtime records `AssistantOutcomeCommand::Fail` through
   `SessionRuntime::record_assistant_outcome`. Leave uncertain delivery
   unresolved. Both new and existing grants exclude settled turns on
   their next live check.

### Uncertain delivery across the guest boundary

For a registered `stream_bound` call, the Wasmtime host checks the
Session policy and lease before and after polling the backend. Revoking
or rotating the lease wakes a pending call. The host observes policy
changes and expiry on the next poll. To interrupt an idle stream when
access ends, revoke its lease as part of the withdrawal.

Before admission the host can refuse the call. After admission it drops
the pending request or stream and reports uncertain delivery if the guest
has yet to receive a terminal result. The provider may already have
processed the request. The host cannot retract earlier deltas.

Provider WIT 0.1.0 has no separate case for uncertain delivery. The host
sends `malformed("trogonai:provider/outcome-unknown@1")` without the
original diagnostic. The guest runtime and terminal recover
`ProviderError::OutcomeUnknown` from that exact code. Older guests treat
it as a non-retryable malformed response. An older host cannot convey
the distinction. Upgrade both sides to preserve it.

Use `ProviderError::encode_wit_malformed` for ordinary malformed responses.
It doubles a leading reserved code so even a diagnostic equal to the code
round-trips as malformed. A guest turn that stops with an error does
not establish that the provider rejected the request. Check the sealed
Session outcome before deciding how to recover.

### Exercise a managed turn locally

Run these commands from the repository root with Docker available.
The local provider serves a fixed response over TLS. The test uses
temporary custody and JetStream services and makes no paid model request.

```sh
mise run harness:components
cd rsworkspace
mise exec -- env TROGONAI_AGENT_SKIP_COMPONENT_TESTS=0 \
  TROGONAI_AGENT_ALLOW_STALE_COMPONENTS=0 \
  cargo test --locked -p trogon-model-access --lib \
  managed_session_delivers_through_bound_guest -- --ignored --nocapture
```

Check the component provenance in the test output and require one passing
test. Cargo skips this test by default. Bazel builds the measured component
and runs the guest test with the rest of the Model Access suite.

```sh
mise exec -- bazel test --config=ci //rsworkspace/crates/provider/trogon-model-access:trogon-model-access_test
```

The explicit test loads the compiled guest and checks
the assistant output, the sealed Session result and one credential release
for that generation. Two more turns stop after the provider receives the
request, one by revoking the host lease and one by interrupting the guest.
Both leave delivery unresolved and block a second dispatch.

The local Session test uses `SealedSessionFactCodec` with in-memory key
management. It verifies that a key service outage blocks Ready verification
and that a new backend can recover an interrupted completion write after
the original backend is dropped. It reopens the journal with the same
in-memory key authority and confirms a single append without another release.
It runs the validator against a TLS provider fixture, recovers a signed-in
validation receipt by its linked ID, confirms activation by command ID
after discarding the response and sends a streaming request through the
managed backend. The validator and model service
use distinct runtime identities and the same pinned credential version in
the in-memory custody service. The signed-in Console test separately
interrupts validation after saving the receipt ID. It checks that a retry
waits for the matching synthetic receipt and rejects a different command.
The local TLS issuer test covers publication and approval withdrawal.

Hosted acceptance still requires installing the backend in the deployed
Wasmtime host, exercising the guest import and cancellation, and verifying
deployment-backed owners, signer, driver provenance and policy.
The in-process ticket has no remote wire format or renewal service.
The local fixture uses the Session writer with test owners and in-memory
key management. Hosted acceptance requires a deployed writer policy,
protected Session storage and recovery after host restart.
The operator `model-request` command supplies no Session authority.

## Telemetry

The binary uses the shared `trogon-telemetry` OTLP/HTTP pipeline for traces,
metrics and structured logs. All signals use the same resource. Service identity
follows `OTEL_SERVICE_NAME`, then `service.name` in `OTEL_RESOURCE_ATTRIBUTES`,
then the fallback `trogon-provider-gateway`.

```sh
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318 \
OTEL_EXPORTER_OTLP_PROTOCOL=http/json \
OTEL_SERVICE_NAME=trogon-provider-gateway \
OTEL_RESOURCE_ATTRIBUTES=service.namespace=trogonai \
cargo run -p trogon-provider-gateway
```

Use a collector address reachable from the process or container. The exporter
supports signal-specific OTLP endpoint configuration through the standard SDK
environment variables. `RUST_LOG` controls filtering; keep `info` enabled for
request spans and completion logs. `TROGON_LOG_DIR` selects file logs. The shared
metrics reader exports every 30 seconds and flushes during shutdown.

Non-operational requests, including `404` responses, continue incoming W3C
`traceparent` and `tracestate`. Baggage is not extracted. Server spans and
`http.server.request.duration` record normalized methods, status, protocol and
route templates when available. Duration uses seconds and covers response-body
completion, body failures and cancellation. Completion logs carry the request's
trace and span identifiers. Raw paths, query strings, request bodies,
authorization and arbitrary headers are excluded.

Every path under `/-/` or `/grpc.health.v1.Health/` bypasses request spans,
completion logs and duration metrics, including unknown operational paths.
SIGTERM drains requests before the shared providers flush.


## Container image

From the repository root:

```sh
mise run images:build trogon-provider-gateway
```

An optional final argument supplies a local image tag. The default is
`trogon-provider-gateway:<commit>`. This command builds locally without publishing.
It requires a clean worktree so the tag and revision identify the built source.
The Dockerfile is in `devops/docker/images/trogon-provider-gateway/`.

The container runs as UID/GID `10001:10001` and binds `0.0.0.0:8317` by default.
Its entrypoint accepts the same CLI flags as the native binary. Deployments own
readiness and liveness probe configuration and must target the effective bind
address and port. The image declares no Docker health check because CLI overrides
can change the listener, including an IPv6-only address or an ephemeral port.
`SIGTERM` initiates graceful shutdown. BuildKit refreshes workspace file timestamps
inside its disposable build mount before compiling, without changing host files,
so older source timestamps cannot reuse stale workspace artifacts. It stores
compiler output in a cache mount, with incremental compilation disabled. Share that cache per
platform and remove it after verification; prune it before it exceeds 40 GB.

## Architecture references

- [Service audiences, listeners, health checks and telemetry](https://straw-hat-team.github.io/adr/adrs/1008684393/README.html)
- [Operational asset layout](https://straw-hat-team.github.io/adr/adrs/2078011537/README.html)
