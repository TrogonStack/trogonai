---
number: "0117"
slug: board-ui-is-a-console-feature-area
status: draft
date: 2026-12-20
---

# ADR#0117: The Board Browser UI Becomes a Console Feature Area and the Bundled Board Page Is Retired

## Context

This section describes the repository before the removal in step 5 below.

Board has a browser UI, but it is not the product surface
[ADR#0019](./0019-console-webapp-stack.md) describes. It is a set of
hand-written ESM pages under `rsworkspace/crates/board/board-server/web/`:
`index.html`, `inspector.html`, and a few dozen JavaScript modules (issues,
hierarchy, swimlanes, inbox, triage, projects, insights, workflow, transfer,
artifacts, GitHub automation, the channel inspector, the terminal panel, and
`session.js` for sign-in), roughly six thousand lines in all. Each file is
embedded in the Board binary with `include_str!` in
`rsworkspace/crates/board/board-server/src/lib.rs` and served by the Board
gateway at `/board`, `/board/inspect`, and one route per module.

The Console is the repository's other browser product surface. It is a Vite
React application at `tsworkspace/apps/console/` that follows
[ADR#0019](./0019-console-webapp-stack.md): TanStack Router, Query, Table and
Form, shadcn on Base UI, zod, Vitest, and Playwright.
[ADR#0019](./0019-console-webapp-stack.md) states that the Console "sets the
default for every later TypeScript product surface". Board's page predates that
default and was never brought under it, so the repository runs two UI stacks
with two sets of conventions, and the Board page has none of the typed routes,
typed forms, generated clients, component tests, or telemetry interceptor that
[ADR#0019](./0019-console-webapp-stack.md) provides.

The cost of the split shows up in four places.

- Duplicated sign-in. Board has its own OIDC sign-in under
  `rsworkspace/crates/board/board-server/src/sign_in/` (login, callback,
  session and logout routes, a session store, cookie handling, a browser
  binding, and a `return_to` guard) and the browser half in
  `web/session.js`. The Console has its own sign-in path in
  `tsworkspace/apps/console/src/server/`. Both read the same shared
  `trogon_dashboard_auth` contract (`/.well-known/trogonai-authentication`),
  yet each owns its own session, its own cookie, and its own set of modes:
  direct login, trusted-proxy mode
  ([pull request 3849](https://github.com/TrogonStack/trogonai/pull/3849)),
  and the local pasted-token field that
  [ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md)
  allows for local development only. The same operator signs in twice to use
  both surfaces.
- Drift between hand-wired page state and the server. With sign-in turned off,
  the Board page still rendered the open-a-board form and buttons that could
  not work, because each module decided for itself what to show.
  [Pull request 3870](https://github.com/TrogonStack/trogonai/pull/3870) fixes
  that one case. It is an example of a class of bug that a page with global
  mutable variables (`signInEnabled`, `external`, `tokenEntry`, `sessionTag` in
  `web/session.js`) and DOM-id lookups across modules produces, and that typed
  routes with server-state-owned views do not.
- Duplicated tooling. Board's page is tested by Node scripts under
  `rsworkspace/crates/board/board-server/tests/sdk/*.mjs` (for example
  `browser.mjs`, `session.test.mjs`, `inbox.mjs`, `triage.mjs`,
  `inspector-terminal.mjs`) driven from Rust integration tests such as
  `tests/sdk/browser.rs`, which are `#[ignore]` because they need Node,
  Playwright and Chromium. They sit outside the TypeScript workspace's `check:web` task
  (`pnpm fmt:check`, `pnpm lint`, `pnpm typecheck`), so the page gets none of
  the workspace's formatting, lint, or type checks.
- A second design system. The page's `board.css` and `inspector.css` share
  nothing with the Console's Tailwind and Base UI components.

What Board already has is a good API. The Board gateway exposes
`trogonai.board.v1alpha1.BoardService`, defined in
`proto/trogonai/board/v1alpha1/board.proto`, as ConnectRPC (the router's
fallback service in `src/lib.rs`) and as a JSON REST surface under
`/v1alpha1/...` (`src/transport.rs`). It is an
[ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md) gateway
instance in all but name. The page uses the REST surface with `fetch`; nothing
in the repository generates TypeScript clients for it. The shared
`tsworkspace/packages/proto/buf.gen.yaml` lists the input paths it generates
(projects, scheduler, provider management, key custody, decider requests), and
`proto/trogonai/board` is not among them.

How the Console reaches a backend today also matters. The Console is not a
Rust gateway. Its server side is a small Node process
(`tsworkspace/apps/console/src/server/provider-console.ts`) that serves the
built assets and forwards an allowlist of paths to a Rust relay on a loopback
port, copying the session cookie (direct OIDC mode) or the `Authorization`
bearer header (trusted-proxy mode) and nothing else. Browser code calls it
same-origin with `credentials: 'same-origin'`. No Console code calls the Board
today.

Identity is the constraint that makes this more than a page move. The Board
gateway verifies each credential against `board.oidc.issuer` and
`board.oidc.audience` (`devops/helm/charts/trogonai-board/values.yaml`,
`src/auth.rs`) and authorizes the verified subject within `board.tenant`
through SpiceDB. A caller's identity on Board is therefore a function of the
verified issuer, subject, and tenant. A Console session whose tokens are for a
different issuer or audience is a different, unauthorized caller as far as
Board is concerned, no matter that it is the same person.

## Decision

### 1. The Board UI is a Console feature area under [ADR#0019](./0019-console-webapp-stack.md)

The Board browser UI is rebuilt as a feature area of the Console under
`tsworkspace/apps/console/src/features/` and its routes under `src/routes/`,
using the stack and the vertical-slice rule of
[ADR#0019](./0019-console-webapp-stack.md) section 10. Issues, hierarchy,
swimlanes, inbox, triage, projects, insights, workflow, transfer, artifacts,
GitHub automation, and the channel inspector each become a slice with its own
screens, queries, and forms, lazily loaded through the router. Slices do not
import each other's internals. No Board-specific library choice, state
library, or component layer is introduced; the TanStack-first and
Base-UI-only rules apply unchanged.

The hand-written Board page is retired, not wrapped. It is not embedded in the
Console, loaded as a script, or composed at runtime, which
[ADR#0019](./0019-console-webapp-stack.md) rejects.

### 2. The Console reaches the Board API through its own server, same origin

The browser calls only the Console origin. The Console server forwards an
explicit allowlist of Board paths to the Board gateway, using the same
mechanism it uses to forward to the provider relay today (an allowlisted
path set, exactly one value per forwarded header, no ambient credentials).
This is the
[ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md) shape:
the gateway is the credential boundary, the page holds no token, and exposure
is explicit and default-closed. The Board gateway stays behind that boundary
and keeps being the gateway onto the NATS backbone; the Console server does not
learn Board's NATS subjects or domain rules.

The browser client is generated, not hand-written.
`proto/trogonai/board/v1alpha1` is added to the inputs of
`tsworkspace/packages/proto/buf.gen.yaml`, and the Console calls `BoardService`
through TanStack Query over a `connect-web` transport on the Console origin, per
[ADR#0019](./0019-console-webapp-stack.md) section 6. The REST `/v1alpha1/...`
JSON surface remains for non-browser clients and is not what the Console uses,
so there is one typed wire contract from `.proto` to screen. The terminal
panel's WebSocket (`/v1/ws`, which the Board edge authorizes before upgrading)
is the one non-Connect path; the Console server forwards that upgrade on the
same allowlist rules, and the panel keeps no credential in page code.

### 3. The Console owns browser sign-in, and Board accepts the Console's token

The operator signs in once, to the Console, with the flow
[ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md) section 2
already requires. The Console owns OIDC browser sign-in. Board's own browser
sign-in stays in the Board gateway only until the bundled page is removed; the
Console is the sign-in an operator meets.

- The Console and Board are configured against the same OIDC issuer, and the
  Board's `board.tenant` is the tenant the Console signs the operator into.
  Deployment tooling checks that the two issuers match; a mismatch fails the
  deploy rather than producing an operator who is signed in and unauthorized.
- The Console's relay keeps the verified ID token of the signed-in person beside
  the session it created, for the life of that session only. The token is never
  written to the page, a cookie, or a log. The Console server asks the relay for
  it over loopback with only the browser's session cookie and the Console
  origin, and sends it as `Authorization: Bearer` to the Board gateway on
  forwarded requests. The relay path that releases the token is on no browser
  allowlist.
  [ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md)
  prohibits bearer headers minted by page code; a header set by the Console
  server is the server acting as the credential holder and does not violate it.
- Board accepts that token because it is configured to accept the Console
  client's audience. `BOARD_OIDC_AUDIENCE` stays the primary audience, and
  `BOARD_OIDC_ACCEPTED_AUDIENCES` (Helm `board.oidc.acceptedAudiences`) lists
  further ones, such as the Console's OIDC client id. Board verifies the
  signature, issuer, audience, subject and expiry exactly as it does for any
  other bearer credential, so Board's caller identity, tenant membership, and
  SpiceDB authorization are unchanged. Caller identity derives from the issuer
  and subject, not the audience, so a person keeps the same Board identity
  whether they arrive through the Console or through a CLI or SDK.
- Board's bearer verification enforces the exact acceptance rule for a token
  that does not carry Board's primary audience. Board accepts it only when the
  token comes from the same issuer Board trusts, its `aud` contains the
  Console client id, and its `azp` equals that same Console client id. A token
  issued to some other client that merely lists the Console client id among
  its audiences is refused. A token whose `aud` contains Board's primary
  audience is verified as before.
- The operator must list in `BOARD_OIDC_ACCEPTED_AUDIENCES` only client ids
  owned by this Console deployment. The `azp` check holds a token to the
  client it was issued to, but it cannot tell whether that client is this
  Console: listing another application's client id lets every token issued to
  that application act on Board.
- A signed-out or expired session answers the Board call with 401 and the
  `sign-in-required` state. Token exchange is not used: it needs issuer
  support that is not universal, and the ID token the Console already holds
  carries everything Board verifies.

In trusted-proxy mode
([pull request 3849](https://github.com/TrogonStack/trogonai/pull/3849)) the
upstream proxy already supplies the bearer token to both applications. There
the Console forwards the token it receives for the Board audience under the
same single-header rules it applies to the provider relay today, and the
proxy is responsible for issuing a token with an audience Board accepts.

> Amended 2026-12-30: a direct-OIDC Console may also accept API bearer tokens,
> off by default. An `Authorization` header then decides who the request acts
> for. The Console server forwards that one bearer to Board instead of the
> signed-in person's ID token, and never falls back to the cookie session.

The local pasted-token field remains a local-development exception under
[ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md) and moves
to the Console's own gate; it is not rebuilt as a Board feature.

### 4. The Board gateway stops serving the browser bundle, not its API

Once the parity checklist below is met, the Board gateway stops serving
`web/` and the routes that exist only for it (`/board`, `/board/inspect`,
`/board/inspect.js`, `/board.js`, and the per-module script and style routes).
It continues to serve `BoardService` over ConnectRPC, the `/v1alpha1/...` REST
surface, the `/v1/ws` WebSocket, attachment download routes, and the health
and metrics routes. The Board binary no longer embeds browser assets, and the
Board Helm chart's browser-facing ingress is no longer the way an operator
opens Board.

Sign-in code is removed only if it is page-only. The Board sign-in routes
(`/auth/login`, `/auth/callback`, `/auth/session`, `/auth/logout` in
`src/sign_in/routes.rs`) and the public authentication discovery documents
exist to give a browser a session cookie. They are not deleted wholesale,
because other clients of the Board gateway, or an ingress in trusted-proxy
mode, may still depend on them. The removal step
therefore starts with an audit of who calls those routes (the Board page,
`tests/sdk/browser_sign_in.rs`, and any ingress configuration) and removes the
browser session machinery, the `board.signIn` chart block, and the
`BROWSER_TOKEN_ENTRY` gate only for what that audit shows has no caller left.
If an API client needs cookie sign-in on the Board gateway, that is a new
decision, not an implicit survival of this code.

The audit found the following.

- Removed: Board's own OIDC sign-in, its session store and cookies, the
  `/auth/*` routes, `/.well-known/trogonai-authentication`,
  `/api/capabilities`, the `BOARD_BROWSER_TOKEN_ENTRY` gate, the
  `--dashboard-config` opt-in and the chart values behind them. Only the page
  and its tests called them. The Console serves the same route names from its
  own relay and never forwards them to Board. A session cookie no longer
  authenticates a Board request.
- Kept: `BOARD_AUTH_MODE=trusted-proxy` with `BOARD_PUBLIC_URL`, and the chart
  values `board.signIn.mode` and `board.signIn.publicUrl`. This mode serves no
  page and no sign-in route. It decides how the API treats a bearer that an
  ingress adds for a browser: it checks `Origin` on writes and the session tag
  in the `board-session` header, which the Console sets from the page's
  `TrogonAI-Session`, and it refuses workload-only calls.
- Kept: `NarrowHandle`. The Console refuses it, but `board-client` calls it to
  issue narrower bearer handles, and the page never did.

A Board behind the Console runs without `BOARD_AUTH_MODE`. The Console server
does not forward `Origin`, so a Board in trusted-proxy mode refuses every write
the Console sends.

### 5. Hostname and deployment

The operator opens one hostname, the Console's, and reaches Board under
`/boards/...`. The production Console server serves the routed Console app for
every client-side route, falling back to the app document for paths that are
not files, APIs or reserved prefixes, so `/boards/...` and `/provider-settings`
are routes of the same app. Board API paths are forwarded and not
user-visible. The Board gateway is no longer exposed to
browsers directly, so its ingress, its public URL, and its OIDC client
registration for browser redirects can be retired after parity. The Console
workload gains the Board gateway as an internal upstream and the issuer and
audience settings above; the Board workload keeps its own deployment and
release cadence, because the two still have different owners of data and
different audiences for the API. The Console and Board charts both change, so
the deployment checks (`mise run check:board-deployment`) cover the Board side
of every step.

### 6. The channel inspector and the terminal page

The channel inspector (`web/inspector.html`, `inspector.js`) is the largest
single module and has its own tests (`tests/sdk/inspector*.mjs`). It becomes a
Console slice like the others and is part of parity, not a leftover. Its
terminal panel (`inspector-terminal.js`) moves with it and keeps the contract
the page has today: it opens the Board edge WebSocket only for a task whose
lease is live and whose terminal binding matches, and sandbox credentials stay
behind the edge. The terminal is the one place the Console cannot reuse a
unary Connect call, so it is built and tested on its own and is the last item
to land.

## Migration

The old page stays in service, untouched except for bug fixes, until the
Console reaches parity and step 5 merges. The work is incremental and feature
by feature, and every step before the removal leaves both UIs working.

1. Wiring. Generate the Board TypeScript client into `@trogonai/proto`, add
   the Board allowlist and Board-audience credential to the Console server, and
   add an empty Board area to the Console router behind the Console's own
   sign-in. Nothing is removed.
2. Read-only slices first (issue list, issue detail, hierarchy, swimlanes,
   insights, inbox), then write slices (issue editing and bulk actions, triage,
   projects, workflow, transfer, artifacts, GitHub automation), then the channel
   inspector, then the terminal panel. Each slice ships with Vitest and Testing
   Library coverage and the Playwright flows
   [ADR#0019](./0019-console-webapp-stack.md) section 7 reserves for
   authentication and live streaming.
3. Parity checklist. Removal is gated on every item below being true and
   verified, not on elapsed time:
   - every capability of every `web/*.js` module has a Console equivalent, as
     shown by a checklist derived from the modules and from the browser tests
     under `tests/sdk/*.mjs`;
   - each browser test scenario that today guards the old page has a Console
     test that guards the same behavior;
   - sign-in modes (direct OIDC, trusted-proxy, local token entry, sign-in off)
     behave on the Console as they do on the Board page, including the
     sign-in-off state that
     [pull request 3870](https://github.com/TrogonStack/trogonai/pull/3870)
     fixes;
   - a person has the same Board identity and authorization through the
     Console as through the old page, verified against a shared issuer;
   - the terminal panel and the channel inspector work end to end.
4. Cutover. Point operators at the Console and stop advertising the Board
   page's hostname.
5. Removal. In one change, delete `web/`, the `include_str!` routes, the
   Node and Chromium browser tests for the page, and the `board.signIn` chart
   values and Board sign-in code that the audit in section 4 shows are
   page-only. Anything the audit shows is still used stays, with its reason
   recorded.

### Slice conventions

Step 1 is in place, so slices can proceed in parallel without touching each
other.

- A slice owns only `tsworkspace/apps/console/src/features/board/<slice>/` and
  `tsworkspace/apps/console/src/routes/boards.$boardId.<slice>*.tsx`.
- The shared code in `src/features/board/` (`client.ts`, `context.tsx`,
  `gate.tsx`, `slices.ts`, `status.ts`, `query-keys.ts`) is frozen for slices.
  A slice may add new files there and may not edit existing ones.
- Each slice name in `slices.ts` already has a route file. A slice replaces
  its placeholder `boards.$boardId.<slice>.tsx` with its real routes, for
  example `boards.$boardId.<slice>.index.tsx` and
  `boards.$boardId.<slice>.$id.tsx`.
- Query keys start with `boardKeys.slice(boardId, '<slice>')`, so a slice
  invalidates only its own cache.
- Calls go through `useBoardClient()`. Page code never sets an `Authorization`
  header, and the Console server never forwards cookies to the Board.

Credentials flow as follows today. In trusted-proxy mode the Console server
forwards the one validated bearer the proxy supplied. In direct-OIDC mode the
Console server fetches the signed-in person's ID token from the relay and
attaches it as the bearer, as section 3 describes; the page never sees it.
In both modes the page names the session it shows in the `TrogonAI-Session`
header, or in the terminal socket's `session` query parameter. When another
session has replaced that one, the Console server refuses the call with a 409
that carries `TrogonAI-Session: mismatch`, and the page asks for a reload. A 409
without that header is an ordinary Board conflict.
The Console server forwards `/v1/ws` as a WebSocket upgrade. The sandbox
WebSocket gateway serves that path, not the Board server, so
`TROGONAI_BOARD_TERMINAL_UPSTREAM_URL` names its upstream and defaults to the
Board upstream. It follows the same parsing rules as
`TROGONAI_BOARD_UPSTREAM_URL`.

### Status

Steps 1 and 2 are done. All nine slices (issues, inbox, triage, insights,
projects, workflow, automation, artifacts, channels) are built and linked: the
shared layout shows the inbox badge, issue detail links to the related slices
and highlights a `comment` search parameter, and one client Markdown renderer
serves the issues, artifacts and channels slices.

Step 3 is in progress. The checklist lives in
`tsworkspace/apps/console/src/features/board/PARITY.md`, one row per behavior
of the old modules and browser tests. All 204 rows are covered. Three of them,
the same person through both Console gateways (direct sign-in and behind an
ingress), the live sandbox terminal and the worker check in front of it, are
checked against real services by `mise run check:console-board`.

The Console offers a terminal only while Board says the task's worker is alive.
Its server forwards Board's
`GET /v1alpha1/boards/{board}/threads/{thread}/live-run` under the same session
rules as every other Board call. The terminal panel asks before it offers the
terminal, attaches or sends a line, and again every 15 seconds.

These pull requests merged the last large pieces:

- [Pull request 3952](https://github.com/TrogonStack/trogonai/pull/3952):
  the Console image and the `trogonai-console` Helm chart.
- [Pull request 3954](https://github.com/TrogonStack/trogonai/pull/3954):
  channel attachments, the Slack external delivery panel, the reaction emoji
  catalog and Markdown that matches the Board page.
- [Pull request 3955](https://github.com/TrogonStack/trogonai/pull/3955):
  channel inspector state across visits and tabs, and task lease ownership per
  tab.
- [Pull request 3956](https://github.com/TrogonStack/trogonai/pull/3956):
  sign-in recovery for expired sessions, local token entry and direct terminal
  access. The sandbox gateway does not accept the forwarded Board bearer, so
  terminal access stays off unless the operator configures a server-side
  sandbox key, and then every signed-in Console user reaches the terminal under
  the operator account.

The remaining work is the browser acceptance checks at the end of the checklist,
including a real cluster where the Console and Board share an issuer.

Steps 4 and 5 are prepared as one change. It deletes the page, the code the
audit in section 4 found to be page-only, and the page's browser tests, and it
points the Board guides and inbox links at the Console. `BOARD_OIDC_CA_FILE`
stays, because Board still verifies every bearer against its issuer.

## Consequences

- One browser stack, one design system, and one sign-in for operators. New Board
  features are built once, with typed routes, typed forms, generated clients,
  component tests, and the Console's telemetry interceptor.
- Page-state drift of the kind pull request 3870 fixes is structural rather
  than per-bug: views derive from Query state, and the sign-in state lives in
  one place.
- The Board browser tests leave the Rust integration suite and join the
  TypeScript workspace checks, so the page's quality is gated by `check:web`
  like the rest of the Console.
- The Board binary gets smaller and no longer needs a browser asset pipeline;
  the Board gateway becomes API-only.
- Cost: a full rewrite of a UI of that size. Parity is the test, and the old
  page has to be kept working while it is built, so the work is long and
  fixes land twice for a while.
- Cost: the Console becomes the operational path to Board. A Console outage
  now blocks the browser path to boards (the API and CLI are unaffected), so
  Console availability and its Board upstream need the same alerting the Board
  gateway has.
- Risk: issuer or audience mismatch between the Console and Board produces a
  signed-in but unauthorized operator. The deploy-time check in section 3 and
  the identity item in the parity checklist exist for this.
- Risk: `proto/trogonai/board/v1alpha1/board.proto` becomes a browser-facing
  contract through generated clients, so breaking changes to `BoardService`
  now break the Console and are subject to the same Buf breaking-change gate as
  other generated contracts.
- Risk: the terminal WebSocket needs the Console server to proxy an upgrade,
  which its current plain HTTP forwarder does not do.
- The allowlist grows. Each Board RPC the Console uses is a reviewed addition,
  as [ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md)
  section 4 requires, so the allowlist needs a tested source of truth rather
  than hand-copied paths.

## Alternatives Considered

### Keep the vanilla JavaScript page

Cheapest in the short term and no rewrite risk. Rejected because it keeps two
stacks, two sign-ins, and an untyped page whose state drifts from the server,
and because [ADR#0019](./0019-console-webapp-stack.md) already set the default
this page was meant to follow. Every future Board feature would continue to pay
the double cost.

### A separate React application for Board

Give Board its own React app, with its own gateway and sign-in. This fixes the
tooling and typing gap but keeps the duplicated sign-in, hostname, and design
system, and doubles the surfaces to operate.
[ADR#0019](./0019-console-webapp-stack.md) section 10 says a new app is
warranted by a different audience, trust level, or release cadence, and Board's
operators are the Console's operators. Rejected.

### Runtime composition (micro-frontend or module federation)

Mount a Board bundle inside the Console at runtime, or federate the modules.
[ADR#0019](./0019-console-webapp-stack.md) rejects runtime composition: it buys
independent deploys across many teams at the permanent cost of duplicated
dependencies, singleton skew, and design drift, and there is no such team
boundary here. Rejected.

### The browser calls the Board gateway directly

Keep the Board gateway as the browser-facing host and let Console code call it
cross-origin. This needs CORS for credentialed requests, a second session cookie
on a second origin, and a second CSRF boundary, and it leaves the Board gateway
doing browser sign-in. It contradicts the single-credential-boundary intent of
[ADR#0018](./0018-connectrpc-gateway-for-browser-product-surfaces.md) and the
sign-in duplication this ADR removes. Rejected.

### Share the Board session cookie with the Console

Put both on one parent domain and let the Console accept the Board gateway's
opaque session cookie. The cookie is bound to Board's session store and
browser binding, so the Console would have to read Board's session state or
re-implement it. Rejected in favor of one sign-in with a Board-audience
credential minted by the Console server.

## References

- [ADR#0005: Polyglot Workspace Layout](./0005-polyglot-workspace-layout.md)
- [ADR#0009: Protocol Buffers Wire Contracts](./0009-protocol-buffers-wire-contracts.md)
- [ADR#0018: ConnectRPC Gateway for Browser Product Surfaces](./0018-connectrpc-gateway-for-browser-product-surfaces.md)
- [ADR#0019: Console Webapp Stack](./0019-console-webapp-stack.md)
- [Pull request 3849: let Console and Board use an existing OIDC proxy](https://github.com/TrogonStack/trogonai/pull/3849)
- [Pull request 3870: show one clear message when browser sign-in is off](https://github.com/TrogonStack/trogonai/pull/3870)
