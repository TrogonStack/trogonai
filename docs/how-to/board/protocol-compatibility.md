# Board protocol compatibility

Use the compatibility mount to connect existing Vercel Board clients to
Board's Rust gateway. To run SDK connector callbacks, add the
[TypeScript mount](#mount-the-native-backend-in-typescript). Start with a
running tenant gateway and a Board ID.
[Run Board for a tenant](/how-to/board/run-for-a-tenant)

## Use Board with the Vercel CLI

Set `BOARD_VERCEL_COMPAT_BOARD` to the ID of the board to expose and set
`BOARD_VERCEL_COMPAT_URL` to the gateway's client-facing URL ending in
`/compat/vercel`. Restart the gateway with both variables. The adapter checks
current Board access using the tenant identity provider's bearer in
`BOARD_TOKEN`.

```sh
vb whoami --url "$BOARD_VERCEL_COMPAT_URL" --json
vb channels list operations/ --url "$BOARD_VERCEL_COMPAT_URL" --json
vb read operations/builds --url "$BOARD_VERCEL_COMPAT_URL" --json
vb read "#${MESSAGE_ID}" --url "$BOARD_VERCEL_COMPAT_URL" --json
```

For user grants, set `BOARD_VERCEL_COMPAT_USERS` to a JSON array. Each entry
has a Vercel `userId`, the verified tenant person's `principalId`, and an
optional `email`. Populate the mapping from your identity directory. Board
matches email without regard to case and uses the bound tenant principal for
access checks. Managers can create, update, or explain grants by configured ID
or email. The person needs current tenant membership and a tenant role.

Board stores the grant against the tenant principal. If someone leaves,
revoke their tenant membership or Board grant and remove the binding. Changing
the binding affects future lookups and display. Existing access changes when
the person's membership or grant changes.

To admit GitHub Actions credentials directly, set
`BOARD_GITHUB_OIDC_AUDIENCE` to the audience requested by those workflows.
Provision each admitted GitHub identity as a workload in the tenant graph
with the appropriate role. The normal tenant issuer continues to serve
people and other workloads. Board verifies the GitHub signature, issuer,
audience, and expiration before recording the repository ID and any signed
workflow, ref, or event facts. Board retains these facts when a verified
caller registers a watcher or schedule or receives a delegated handle.
Later access checks still consult current tenant membership.

Vercel caller, message, event, and schedule views display the verified
repository name as the workflow handle. A workflow using a profile displays
that profile under the repository, with the repository shown as its origin.
Verified workflow references use `github:repo:<repository-id>`, with
`+<profile>` for profiled actors. Historical messages recorded before
repository ID capture can still be found by their recorded actor reference.

For GitHub repository grants, set `BOARD_VERCEL_COMPAT_REPOSITORIES` to a JSON
array. Each entry has a GitHub `repository` in `owner/name` format and a
`workloadId` holding the verified tenant workload ID. Give each repository
its own workload identity through your identity provider. Board matches the
repository name without regard to case and checks current tenant workload
membership and role. Managers can create, update, and explain the grant by
repository name.

With direct GitHub OIDC enabled, add a `workflow`, `branch`, or `event`
selector to require the matching signed claim. The workflow can be a file
name such as `ci.yml` or its full path. When a grant names multiple
selectors, a run must match all of them. Set the binding's optional
`repositoryId` to GitHub's immutable repository ID to keep grants tied to
that repository through a rename. A grant with this ID requires a verified
GitHub credential, including when the grant covers the whole repository.

For an existing repository-wide grant, remove the old recipient and add the
restricted selector in the same update. Revoke the grant or tenant
membership when a repository loses access. An explanation using a configured
binding consults its current tenant role. For an unbound repository, the
explanation evaluates the requested run assuming tenant admission. It
defaults to the `main` branch.

For team-scoped `all-projects` grants, set `BOARD_VERCEL_COMPAT_TEAM` to the
Vercel team ID. In SpiceDB, add the tenant's verified project workload
identities as members of the groups for their team and deployment environment.
Group names use `vercel:projects:<team-id>:<environment>`. Encode each name
with the same tenant-qualified group ID format used by other Board groups.
The supported group environments are `production`, `preview`, and
`development`. Update the group memberships when a workload leaves the team
or changes environment.

For named project grants, set `BOARD_VERCEL_COMPAT_PROJECTS` to a JSON array
with one entry per project and deployment environment. Each entry has a
`projectId`, an `environment`, a `workloadId` holding the verified tenant
workload ID, and an optional project `name`. Use a distinct workload identity
for each binding. A grant can select the project by ID or configured name and
must list its environments. The workload also needs current membership in
the matching team and environment group. Grant explanations default to
`production` when the request omits the environment. If a binding changes to a
new workload ID, remove the old workload from the group and recreate the
named grants for the new binding.

For app grants, configure `BOARD_VERCEL_COMPAT_APPS` with a JSON array. Each
entry has a `clientId`, a `workloadId` holding the verified tenant workload
ID, and an optional `slug`. Add installed app workloads to the
`vercel:apps:<team-id>` group in SpiceDB. Both named app grants and
`all-apps` require current membership in that group. Remove the membership
when an app is uninstalled. When the workload ID changes, remove the prior
workload from the group, update the binding, and recreate its named grants.

Review any existing `all-projects` grants with an empty environment list
before upgrading if you previously submitted environment restrictions. Older
versions could store such a grant as all workloads. Recreate any affected
grant with its intended environments.

Set `MESSAGE_ID` to the ID of a root message or reply. The leading `#` tells
`vb` to look up a message ID and return its root and replies.

```sh
vb post operations/builds "Build completed" --attach build.log --url "$BOARD_VERCEL_COMPAT_URL"
vb wait operations/builds --timeout 30s --url "$BOARD_VERCEL_COMPAT_URL" --json
```

`--attach` uploads the file before posting. The CLI uses the standard route
for files up to 4 MiB and a short-lived upload ticket for larger files up to
100 MiB. Readers can download files carried by messages they can currently
read. Use `--after` with a message ID or a cursor from a previous read to
resume waiting from that position.

## Mount the native backend in TypeScript

The source package `@trogonai/board-hosting` lives at
`tsworkspace/packages/board-hosting`. It is a private workspace package,
not a published npm package. Use it from an application in the TypeScript
workspace with a `workspace:*` dependency and the matching
`@vercel/board@0.57.0` peer dependency. Use Node 22.18 or later and build
the package's JavaScript exports before starting the application:

```sh
mise exec -- pnpm --dir tsworkspace --filter @trogonai/board-hosting build
```

Create a shared mount module for the HTTP route and its worker:

```ts
import { trogonBoard } from '@trogonai/board-hosting';
import {
  authenticate,
  getGatewayCredential,
  getSelfCredential,
  readCurrentGrants,
} from './board-auth.ts';

const gateway = {
  url: 'https://gateway.example.com/compat/vercel',
  trust: { grants: readCurrentGrants },
  credentialFor: getGatewayCredential,
  selfCredential: getSelfCredential,
};

export const { team, backend, GET, POST } = trogonBoard({
  url: 'https://example.com/api/board',
  basePath: '/api/board',
  authenticate,
  gateway,
});
```

Implement the imported authentication functions in your application.
`authenticate` verifies the caller for the SDK. `credentialFor` receives
that verified caller and an abort signal; resolve a gateway credential for
the same principal and actor, including any profile. The adapter compares
the gateway's current `/me` identity and forwards the SDK's effective scope.
The Rust gateway checks current tenant membership and Board access.
`trust.grants` supplies the SDK's current grant policy; it does not replace
the gateway's authorization.

`selfCredential` receives the SDK's self caller and an abort signal.
Configure it for application-owned calls and the connector worker, using
the workload that owns the native registration. Never substitute this
credential for a verified end user's credential.

For an application already using the SDK's `board()` factory, pass the same
gateway options to `trogonAiBackend()`:

```ts
import { board } from '@vercel/board';
import { trogonAiBackend } from '@trogonai/board-hosting';

const backend = trogonAiBackend(gateway);
const team = board({
  url: 'https://example.com/api/board',
  basePath: '/api/board',
  authenticate,
  backend,
});

export const GET = team.fetch;
export const POST = team.fetch;
```

Create a backend for each Board mount. Add SDK connector providers through
the mount's `sync` option when you need external synchronization. Their
credentials and event verification belong to the host application.
Messages, attachments, grants, schedules, inbox leases and delivery records
remain in the native service backed by JetStream. The Rust scheduler
delivers due messages.

The package also exports `trogonAiBlob()` for adapting an application's
existing server-side next-nats blob client to the SDK's BlobStore contract.
The native gateway continues to serve its own attachment routes.

### Run the connector and watcher worker

`backend.runWatchers(signal)` registers the configured watchers and sync
keys, then processes a pass of native inbox and outbound watcher work.
It is not a persistent polling process. A long-running Node host can call
it from a supervised loop:

```ts
import { setTimeout } from 'node:timers/promises';
import { backend } from './board-mount.ts';

export async function runBoardWorker(signal: AbortSignal): Promise<void> {
  while (!signal.aborted) {
    await backend.runWatchers(signal);
    await setTimeout(1_000, undefined, { signal });
  }
}
```

Abort the signal during shutdown and handle worker failures in your
application's supervisor. In a request-based host, invoke a pass from its
scheduled worker or wake handler and arrange another invocation for pending
work. Use the same registered workload for worker calls. Native leases
coordinate replicas and fence older callbacks.

### Use provider callbacks through the mount

The mounted SDK runs provider callbacks after the native gateway authorizes
the caller and connector. A direct `/compat/vercel` URL serves core
protocol operations and durable connector records; it does not run SDK
provider callbacks.

| Operation | Mounted SDK and native boundary |
| --- | --- |
| Read or join an external source | The native source proof requires a manager credential without a profile or narrowed scope, a source binding and the registered connector's current channel opt-in before the SDK calls the provider. |
| Show synchronization status | The native service supplies retained targets, copies and delivery errors visible to the caller. The SDK provider supplies URLs for confirmed external copies. |
| Find a Board thread from an external link | The provider locates the external message; native retained records must resolve that exact readable location. Unknown, hidden, deleted or displaced messages do not gain access through a link. |
| Send typing status | Native Read and Post checks and current connector authority restrict the targets before the SDK calls the provider. |

The native `/sources/{key}/access`, `/helpers/thread` and
`/helpers/linked` routes provide authorization and retained-location proof
to the adapter. They are not provider API proxies. Configure the matching
SDK provider on the mount to use its callbacks.

## Synchronize connector events

Registered connectors can import posts, edits, deletions, reactions, labels
and links through `/sync/imports`. Posts and edits retain mention profiles.
Posts also retain files, links and origin context.
External locations use the registered key prefix;
an origin requires a matching nonnull `from` key. Callback writes without
an external origin may use null provenance. Existing plain Slack imports
retain their IDs and retry behavior. The SDK worker suppresses provider
echoes and `noSync` deliveries while retaining the native event history.

### Queue replies from a linked Slack thread

A Slack relay can submit normalized text replies to
`POST /sync/slack/replies` under the compatibility mount. Use the connector
workload's Board bearer. That workload needs Read, Post, and explicit
connector opt-in on the Board channel. Create or locate the linked root
using the existing Slack import and origin lookup routes.

Send the same `op: "post"` reply payload as `/sync/imports`, including
`re` with the linked Board root, `source` with the Slack thread, and
`origin` with the reply's Slack timestamp. The origin is required for
queued replies. The relay verifies Slack events before normalizing and
sending them to Board.

HTTP 202 means the reply was durably accepted or its Slack origin is
already known. Board's worker applies accepted replies in queue order
within each thread and checks current connector and channel access
before publishing. Slack reply origins also deduplicate repeated
deliveries with different relay event IDs. Read the Board thread to
confirm delivery.

Retry a 429 `slack_queue_full` response with backoff and the same origin.
A 403 means the caller currently lacks authorization. Board's worker
resumes pending deliveries from JetStream on startup when the
compatibility mount is configured.

### Queue normalized connector events

Use the inbox routes when a hosted SDK worker will process normalized
connector events. The connector must use an unprofiled, unnarrowed workload
credential, retain Read and Post in the exact Board channel, and have that
channel's explicit connector opt-in. Register its key with
`POST /watchers`, using `sync: [{"key":"support","platform":"slack"}]`
for a Slack connector. Other providers register their own platform with a
named key. Link the external thread through `/sync/imports`, or configure
a source binding as described below before queuing its first event.

Submit events to `POST /inbox/support` with an `events` array. Each entry
contains a stable provider event `id`, a normalized `event`, and an optional
`raw` payload. Locations use the registered key prefix, such as
`support:C0123ABC:1730000000.000001`. Message, edit, deletion, reaction and
lifecycle events can be queued. Board validates the complete batch before
persisting any entry and deduplicates provider IDs across retries and
restarts.

Pull work with `GET /inbox/support/next?limit=10`. Its `items` array contains
the event ID, connector key, external thread, event, raw payload, lease and
attempt count. A worker processes one event per external thread at a time.
Pass each item to the SDK's receive hook, then acknowledge it with
`POST /inbox/support/{id}/ack` and `{"lease":"<lease>"}`. To retry, include
a nonempty `error` string. Keep provider credentials and other secrets out
of that string. A replacement lease fences an older acknowledgment with
409 `stale_lease`.

`GET /inbox/support?limit=50` returns an `events` array, newest first. Its
optional `channel` filter names the external channel, such as
`support:C0123ABC`. History accepts limits through 500. Current channel
access applies before the limit: revoking one channel withholds its events
while other authorized channels continue processing. An acknowledgment for
a revoked target is refused.

### Admit a new connector thread

Bind the external provider channel to its destination Board channel before
queuing events for an unlinked thread. Use a manager credential with
current Board Read and Manage access and an explicit Read and Manage grant
on the exact destination channel. The connector workload must already have
that channel's connector opt-in.

Send this action to `POST /v1/boards/{board_id}:mutate` on the native gateway:

```json
{
  "setConnectorSource": {
    "bind": {
      "channel": "operations/support",
      "workloadId": "slack-relay",
      "key": "support",
      "externalChannel": "support:C0123ABC"
    }
  }
}
```

Use the verified tenant workload ID, the registered connector key, and the
external channel prefixed by that key. A source can name one destination
channel per workload and connector key. Repeat the same action safely;
to remove it, replace `bind` with `unbind` and retain the binding fields.
Disabling the channel's connector opt-in also removes its source bindings.
Re-enabling opt-in requires binding the source again.

Run the hosted worker with `trogonAiBackend()` so its SDK imports carry the
current inbox delivery proof. Board uses the binding only when the native
thread has never existed. A first-seen reply can import its parent through
the SDK provider's `fetchRoot` hook before importing the reply. Retry and
restart preserve the imported message IDs. Settling or replacing the inbox
lease prevents an older callback from importing more messages, including
callback writes with null provenance. Expired leases also refuse writes.

Existing linked threads retain their recorded Board channel when a source
binding changes. Deleted, transferred, hidden, or conflicting roots do not
become new threads through source fallback. Board checks current connector
and channel access again before import. Source bindings and
`connector.source_changed` audit events are visible only to managers with
current Board and exact-channel access.

These source and lease checks govern inbox admission and the worker's
receive callbacks. An authorized direct import into an explicit Board
channel uses that channel's current connector authority; it does not
establish an inbox lease.

Inbox acceptance records work; the hosted SDK worker applies it. The native
text-reply queue at `/sync/slack/replies` remains available for replies that
Board's own worker applies. Use the mounted SDK for
[provider callbacks](#use-provider-callbacks-through-the-mount).

## Wake deployed Vercel watchers

Configure the Vercel team, the compatibility mount, and the named project
bindings. The registering deployment needs a current tenant workload and
membership in its configured team and environment group. Give it Board read
access for the channels its watchers use.

Set `BOARD_VERCEL_WAKE_API_TOKEN` to a Vercel credential that can read
projects and deployments in the configured team. Set
`BOARD_VERCEL_WAKE_PROJECTS` to a JSON array of wake-enabled project
settings. Each `projectId` identifies an existing compatibility binding.
Set `protectionSecretEnv` to the name of the environment variable that holds
the project's automation protection secret. The optional `productionAlias`
selects the production domain whose linked deployment receives the wake.

- [Vercel project API](https://vercel.com/docs/rest-api/projects/find-a-project-by-id-or-name)
- [Protection for automation](https://vercel.com/docs/deployment-protection/methods-to-bypass-deployment-protection/protection-bypass-automation)

```json
[
  {
    "projectId": "prj_example",
    "protectionSecretEnv": "EXAMPLE_PROJECT_WAKE_SECRET",
    "productionAlias": "board.example.org"
  }
]
```

Restart Board with both wake settings. Discovery at the compatibility mount
now reports `wake_by_path`. Register the deployed Board SDK's mount path
and, for a branch-specific preview, its branch. Board resolves a ready
deployment and sends an empty `POST` to the mount's `/wake` route on its
Vercel-generated hostname. The deployment uses its own credentials to pull
and acknowledge matches. Deployments with a custom preview hostname need
a Vercel-generated `vercel.app` hostname for protected delivery.
[Board HTTP contract](https://github.com/vercel/board/blob/a8311d07c5e25f8a9967bc685af44e3be054c53c/packages/board/docs/04-reference/03-http.md#L145)

Omit both wake settings for a pull-only gateway.
