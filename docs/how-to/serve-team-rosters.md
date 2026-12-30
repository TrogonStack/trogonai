# Serve Team rosters in the hosted Console

Use this guide to let Project members inspect an existing Team. The hosted
Console exposes `GetTeam` by default. Project administrators can change
membership through the [NATS service](../adr/0116-team-membership-and-agent-identity.md#serving-a-roster)
or enable the signed Console controls below.
[Team collaboration ownership](../reference/team-collaboration.md) lists
the JetStream histories and vaults to retain during a host replacement.

## Prepare the tenant account

Use a tenant-specific NATS account with JetStream and atomic batch support.
Bind one Project in that account. The Team request subjects omit the Project
ID, so hosts for different Projects would receive the same requests.

1. Provision the protected Agent revision stream. Record its stream name,
   subject prefix and minimum replica count.
2. Use the [Project membership service](../adr/0120-project-membership-is-an-event-sourced-policy-plane-capability.md)
   to grant each viewer a member or administrator role. Use the person
   principal scoped to the issuer and account. A grant to a raw OIDC
   `sub` alone will not authorize that viewer.
3. Connect the hierarchy owner to the native JetStream KV bucket
   `RESOURCE_HIERARCHY`. The Team host only reads this bucket. Run the
   dedicated `project-lifecycle-feed` binary as that owner to publish Project
   creation, archival and reopening. Use the separate `agent-placement`
   command for durable Agent place, move, remove and hierarchy reconcile.
   Keep write access off the Team host.

Provision the protected Project events stream, snapshot bucket, and a
checkpoint KV bucket dedicated to this feed before starting the owner.
Give the owner read and ordered replay access to the Project history.
Restrict writes to its checkpoint key and its tenant’s Project keys in
`RESOURCE_HIERARCHY`. Start the owner with the provisioned resource names.

```sh
project-lifecycle-feed \
  --operator-nats-file /etc/trogon/hierarchy-owner-nats.toml \
  --tenant "$TENANT_ID" \
  --events-stream "$PROJECT_EVENTS_STREAM" \
  --snapshots-bucket "$PROJECT_SNAPSHOTS_BUCKET" \
  --subject-prefix "$PROJECT_SUBJECT_PREFIX" \
  --checkpoints-bucket "$PROJECT_LIFECYCLE_CHECKPOINTS" \
  --poll-interval-ms 1000
```

Provision a protected Agent placement stream with file storage, atomic
publishes, no expiry, and no deletes, purges, or rollups. Use the exact
subject scope `<prefix>.>`. Configure discard-new if the stream has a size
limit. Create a snapshot bucket and a separate checkpoint bucket.

Grant the hierarchy owner access to read placement history, append only on
its tenant’s subjects and update its tenant’s Agent keys and checkpoints.
Restrict these credentials to the hierarchy owner service. The service
records its own identity on each transition. Its event history does not
identify the person operating the CLI.

```sh
placement_owner() {
  agent-placement \
    --operator-nats-file /etc/trogon/hierarchy-owner-nats.toml \
    --tenant "$TENANT_ID" \
    --events-stream "$AGENT_PLACEMENT_EVENTS_STREAM" \
    --snapshots-bucket "$AGENT_PLACEMENT_SNAPSHOTS_BUCKET" \
    --subject-prefix "$AGENT_PLACEMENT_SUBJECT_PREFIX" "$@"
}

placement_owner feed --checkpoints-bucket "$AGENT_PLACEMENT_CHECKPOINTS_BUCKET" --cadence continuous
```

Run the feed as a separate process. Use `--cadence once` to catch up to
the current tail and exit. In a second shell with the same function,
read the Agent’s placement before changing it. Omit `--expected-revision`
only for the first placement. For each subsequent command, use the latest
placement `revision` returned by `get`. The hierarchy KV revision is separate.

```sh
placement_owner get --agent "$AGENT_ID"
placement_owner place --agent "$AGENT_ID" --project "$PROJECT_ID"
placement_owner move --agent "$AGENT_ID" --source "$PROJECT_ID" \
  --destination "$TO_PROJECT" --expected-revision "$PLACED_REVISION"
placement_owner remove --agent "$AGENT_ID" --source "$TO_PROJECT" \
  --expected-revision "$MOVED_REVISION"
```

If a command loses its acknowledgment, inspect `get` before taking further
action. If history committed but projection failed, run
`placement_owner reconcile --agent "$AGENT_ID"`. Do not repeat the mutation.

Use a TOML file with a `tls://` URL and absolute file paths. Omit `ca`
for a publicly trusted server. Both hierarchy-owner binaries ignore ambient
credentials and trust roots and refuse a nonempty `NATS_TLS_DISABLED`.

```toml
url = "tls://nats.internal:4222"
creds = "/run/secrets/hierarchy-owner.creds"
ca = "/etc/trogon/nats-ca.pem"
```

Wait for both feeds to catch up before serving Team traffic.
Stop Team admission if either feed exits or falls behind. Existing readers
continue to see the last committed values during an outage.

Encode each key component in lowercase hex over the UTF-8 bytes of its ID.
Store values as UTF-8 without quotes or a trailing newline.

| Key | Current value | When placement changes |
| --- | --- | --- |
| `projects.<tenant>.<project>` | `live` | Delete the key when the Project closes. |
| `agents.<tenant>.<agent>` | Raw Project ID | Replace the value on move. Delete the key on removal. |

For example, the Project `shop` in tenant `demo` uses
`projects.64656d6f.73686f70`. Moving an Agent prevents a new addition to
the former Project. It does not rewrite the Team's membership history.

Use native file-backed KV with acknowledged writes, no expiry and stream
message deletion disabled for both authority buckets. Keep mirrors, sources,
transforms and republishing off. Give the host stream info and message
get access to `KV_RESOURCE_HIERARCHY` and `KV_PROJECT_MEMBERSHIPS`.
Reserve writes for their owners. The host also needs read access to the
Agent registry, access to manage its Team stream and snapshots, and
permission to serve the tenant's Team RPCs.

## Run both hierarchy feeds on Kubernetes

Use the standalone `trogon-team-hierarchy` chart in place of the two
continuous feed commands above. Stop the previous writers first. Install
one release per tenant account. Each feed runs in its own single-replica
Deployment with the `Recreate` strategy. Keep Team admission closed during
the transition.

Provision two existing Kubernetes Secrets in the release namespace.
Give each feed a different NATS identity with access to its own history,
checkpoints and hierarchy keys. Each Secret must contain
`operator-nats.toml` and the files it references. The chart mounts that
Secret read-only at `/etc/trogon`, so use absolute paths under that directory
for `creds` and any private `ca`. Keep the identities out of the Console
and the Team host. The chart checks Secret names, so verify separately
that the credentials belong to different principals.

Set the following values in the release configuration.

| Value | What to supply |
| --- | --- |
| `tenant` | Exact tenant ID used by the Team host |
| `serviceImage.tag` and `serviceImage.digest` | Full build commit and `sha256:` digest of the matching hierarchy image |
| `projectLifecycleFeed.operatorNatsSecret` and `agentPlacement.operatorNatsSecret` | Names of the two existing Secrets |
| `eventsStream`, `subjectPrefix` under each feed | Existing stream and concrete subject prefix for that history. The two scopes must be disjoint. |
| `snapshotsBucket`, `checkpointsBucket` under each feed | Four distinct KV buckets, separate from `RESOURCE_HIERARCHY` |
| `pollIntervalMs` under each feed | Optional polling interval from 100 to 60000 milliseconds. Defaults to 1000. |

```sh
chart=devops/helm/charts/trogon-team-hierarchy
helm lint --strict "$chart" -f "$HIERARCHY_VALUES"
helm upgrade --install hierarchy "$chart" -n "$NAMESPACE" -f "$HIERARCHY_VALUES"
kubectl -n "$NAMESPACE" logs deployment/hierarchy-project-lifecycle-feed
kubectl -n "$NAMESPACE" logs deployment/hierarchy-agent-placement
```

Verify both checkpoints against their history tails before opening Team
admission. A running Pod alone cannot confirm catch-up. After rotating a
Secret, restart its Deployment and verify catch-up again. Use the separate
placement commands above for changes to Agent ownership.

## Start the Team host

Run the host on the same machine as the hosted Console. Configure
`NATS_URL` and authenticated TLS using the service's `NATS_CREDS` setting
and, for a private CA, `NATS_CA`. Use the issuer and audience of the
signed credential forwarded by the Console and its exact HTTPS origin.
If your identity provider uses a private certificate authority, supply
its public CA certificate bundle as PEM text in `TROGONAI_TEAM_OIDC_CA_PEM`.
This adds trust only for issuer discovery and signing key refresh.
Keep the issuer on HTTPS and serve its signing keys from the same origin.
Leave the variable unset for public roots alone. An invalid bundle stops
the host at startup.

```sh
trogon-team-rpc \
  --tenant "$TENANT_ID" --project "$PROJECT_ID" \
  --agent-stream "$AGENT_STREAM" --agent-prefix "$AGENT_PREFIX" \
  --agent-minimum-replicas "$AGENT_MINIMUM_REPLICAS" \
  --max-bytes 67108864 --listen 127.0.0.1:8187 \
  --issuer "$OIDC_ISSUER" --audience "$OIDC_AUDIENCE" \
  --origin "$VITE_PROVIDER_CONSOLE_ORIGIN"
```

The example reserves a limit of 64 MiB each for Team history and snapshots.
Use the same limits when reopening existing storage. Keep the Connect
listener on loopback. For a supervisor that allocates a dynamic port,
pass `--listen 127.0.0.1:0`. The host writes the bound address to standard
output after registering its services.

Monitor both the tenant's storage usage and each Team's revision. At
revision 16,385, the Team stops accepting new members. Administrators
can still remove every remaining member. Removing a member does not
reopen enrollment. Each removal uses the current roster revision.

Upgrade every Team reader before removing members beyond revision
16,385. Older readers reject longer histories. Budget enough storage
for removals across all Teams in the tenant. The replay limit allows up
to 32,769 events per Team, but a full tenant stream rejects writes even
when a Team has room for more events. Never truncate membership history.

If a write times out, read the roster before retrying. The write may
have committed. For example, a removal at revision 3 followed by a new
addition at revision 4 grants a new membership. Do not automatically
retry the old removal with revision 4.

### Package the Team host image

Use the Docker recipe below
when the hosted Console runs the host as a sidecar. The image is non-root
UID 65532, includes public CA trust, and ships no tenant credentials,
NATS settings or vault keys. Supply those at deploy time with the same
loopback listener and flags as above.

```sh
image=trogon-team-rpc:local
mise exec -- docker build -f devops/docker/images/trogon-team-rpc/Dockerfile \
  --target runtime -t "$image" .
mise exec -- bash devops/docker/images/trogon-team-rpc/ci/check "$image"
```

The check confirms the non-root user, CA bundle, `--help`, and that the
binary refuses to start without the required options. It uses no network
and no credentials. For a running host, execute
`trogon-team-rpc check --listen 127.0.0.1:8187` inside the pod. This
checks that the local HTTP server responds within two seconds. It does
not read Team data or test the broker connection.

## Enable the roster

Add `teams` to the enabled modules in the hosted Console's dashboard
configuration. A roster-only configuration looks like this.

```toml
kind = "DashboardFeatures"

[spec]
enabled = ["teams"]
```

Set `TROGONAI_TEAMS_UPSTREAM_URL=http://127.0.0.1:8187` on the Console
server and restart it. Without both settings the server returns 404 for
the page and the RPC. No membership data goes in the dashboard configuration.

While the tab is visible, the Console reads the selected roster every five
seconds. A revision change closes reviews based on earlier membership,
including when an Agent left and rejoined between reads. Losing read
access hides the roster, handoffs and channels.

### Allow Project administrators to change membership

Start the Team host with `--manage-team-membership` and enable both
`teams` and `team-membership` in the hosted Console. With the Helm chart,
set `teamHost.manageMembership: true` on the enabled Team host instead.
These controls work independently of managed Peer delivery. The host
checks the signed person's Project administrator role on each write.

1. Open `/teams`, enter the Project and Team IDs and choose **View roster**.
   If the Team is missing, choose **Review create team** and confirm the
   IDs to create an empty Team at revision 1.
2. Enter a registered Agent ID and choose **Review add**, or choose
   **Review remove** beside an existing member. Check the Agent, Team and
   displayed revision before confirming.
3. Verify the new roster. After a conflict or lost reply, read the current
   revision before deciding whether to submit another change. The Console
   never automatically retries a write against a newer revision.

## Verify roster access and recovery

Run `mise run check:console-teams` locally with Docker. The check builds
the Console and Team host, creates a disposable CA and signs in an
administrator and a member through a loopback OIDC issuer. It uses the
Console clients to create a Team, add an Agent and exchange channel posts.
After replacing the host against the same TLS JetStream store, it checks
both readers' positions. The member replies from the mounted channel panel.
The administrator removes the Agent and reads the reply. Stale sessions
and revisions cannot write. When the administrator loses their Project
role, refreshing the open panel hides the conversation and composer.
The other member can still read both posts.

The check grants and revokes roles through the Project membership service.
It sends local Project history and Agent placement decisions through the
checkpointed hierarchy feeds. Archiving the Project blocks the remaining
member's reads and posts. Reopening it restores that member's conversation
without restoring the administrator's revoked role.

The default check mounts the Teams page in jsdom with Node cookie jars.
It discovers the session and enabled features from the local Console.
Members can reply without access to private handoff activity.

Run `mise run check:console-teams --browser` to also exercise the built
Console in Chrome or Chromium. Set `CHROME_BIN` to the absolute path of
the executable if the check cannot find it. The check uses two isolated
browser sessions, a local sign-in page and disposable TLS certificates.
It fails if the browser cannot start. It does not install a browser or
change the system trust store.

The administrator and member join the same channel. The administrator
reads the first 32 posts and sends one more. After replacing the Team host,
the check expects one unread post for the administrator and 33 for the
member. It pages through the member's backlog, sends a reply and checks
that revoking access clears the conversation. Reopening the Project must
restore the member's access and keep the administrator out.

Verify the deployed issuer and independently operated feeds separately.

1. Sign in as a Project member, open `/teams` and enter the Project and
   Team IDs. Choose **View roster** and record the revision and Agent IDs.
2. With no concurrent edits, replace the Team host against the same
   JetStream account. Choose **Refresh**. The revision and IDs should match.
3. Revoke the test viewer's Project role through the membership service.
   After the projection updates, refresh again. The Console should deny
   access and clear the roster. If storage is unavailable, it should show
   an error without displaying a previous result.

## Publish independent Session approvals

Use this procedure to keep Session approvals in JetStream. Authenticate
the Session access owner, scheduler, execution owner, model owner,
turn owner and exit observer separately.
Resolve the execution inventory, reader and model release independently
of the Ready object.

1. Set `TENANT_ACCOUNT` to the tenant's public NATS account key. Export
   the stream configuration and each role's grants as separate JSON documents.
   These commands run offline and make no broker changes.

   ```sh
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output stream
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output source
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output turn
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output scheduler
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output launch
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output primary
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output exit-observer
   trogon-provider-gateway session-approval-config --tenant "$TENANT_ACCOUNT" --output reader
   ```

1. As the operator, use the stream output from `approval_stream_config(&tenant)`
   to provision `PROVIDER_ATTEMPT_APPROVALS` in the tenant's broker account.
   Message get can read the whole stream. Verify that the stream has exactly
   the exported tenant filter before issuing credentials. Admission rejects
   additional filters and existing watches stop if the filter changes.
   Use protected file storage, synchronous persistence, acknowledged atomic publication
   and limits retention. Reject new writes when full. Disable expiry,
   deletion, purge, rollups, transforms, sources, mirrors and republishing.
1. Install the `publish_allow` and `subscribe_allow` lists from each role's
   output on separate identities. Set each client's `custom_inbox_prefix` to
   the value in its own document. These grants come from
   `ApprovalPermissions::for_role`. They allow stream info, message get
   and replies in the role's inbox. Each publisher may write only to
   `<account>.model-access.approvals.<role>.*`. Use the literal role from
   its output. Give the reader no publication grant. Keep all seven identities
   separate from the Team host and Peer workers. Deny those workloads
   access to the approval subjects, reply inboxes, stream administration,
   direct reads and consumer APIs.
1. Open `AttemptApprovals` under each identity. Have the access owner
   approve the executor and each reader separately. Bind each decision
   to a fresh grant ID, tenant, Session key, authenticated principal and
   approved plan digest. Retain the grant ID and revision for revocation.
   The reader must obtain the same coordinates from trusted inventory.
   Access to Session history alone grants no authority to start an
   attempt or invoke a model.
1. Have the scheduler call
   `approve_start` with `StartCommandPins` for the tenant, Session key,
   attempt ID, execution service principal and original `StartExecutionAttempt`
   bytes. Retain those bytes. Re-encoding the command can change its digest.
   The execution service calls `watch_start` through the reader and passes
   the approval to `SupervisedAttempt::from_approval`. Call `start` and bind
   the returned Started digest to the measured launch.
1. The execution owner calls
   `approve_launch` with its measured `ReadyLaunch`. The model owner calls
   `approve_primary` with its own `PrimaryAccessPins`. Choose short absolute
   expiries in Unix milliseconds. Keep each returned revision. An exact
   retry recovers the same revision without extending its deadline.
1. In the execution service, pass the result of `watch_launch` and the
   original supervisor to `register_ready`. Confirm the signed publication
   before calling `mark_ready`. In the Session host, call `watch_worker`
   with independently resolved launch and primary pins. Pass both results to
   `SessionStorage::attach_approved_worker`. A missing record or a digest
   mismatch stops admission. Neither watch creates a grant.
1. To stop an attempt, the corresponding owner calls `revoke_launch` or
   `revoke_primary` with the original pins and revision. The reader checks
   every 250 milliseconds after a successful read. Each read has a
   two-second timeout. Withdrawal therefore takes time to propagate.
   Expiry, a failed read or a replaced stream invalidates the watch.
   Never reuse a withdrawn attempt or recreate a missing stream to resume it.
1. Once the exit observer confirms termination, call `approve_end` with
   `EndCommandPins` for the same execution service principal and the original
   `EndExecutionAttempt` bytes. Pass the reader's `watch_end` result to
   `end_approved`. Retirement can proceed after `revoke_start`. Revoking a
   start prevents new start and Ready writes. It does not retire the attempt
   or withdraw the launch and model grants from a running worker.

### Publish or withdraw a decision from the command line

After provisioning the stream and separate identities, each owner can use
`session-approval` for the corresponding approval calls above. The command
opens the existing history. It cannot create a stream or start a worker.
The broker authenticates the owner and enforces the permissions for the
selected role. Use a separate reader identity in the Session host.

For example, the source owner can grant a person access to one Session.
Set the variables from the owner's authenticated inventory. Use a fresh
grant ID and an absolute expiry in Unix milliseconds. Keep the original
decision and expiry in that inventory so you can reconcile a lost reply.

```sh
source_decision() {
  jq -nc --arg tenant "$TENANT_ACCOUNT" --arg namespace "$SESSION_NAMESPACE" \
    --arg session "$SESSION_ID" --arg grant "$GRANT_ID" \
    --arg reader "$PERSON_ID" --arg plan "$PLAN_DIGEST" \
    '{tenant:$tenant, namespace:$namespace, session_id:$session,
      decision:{source:{grant_id:$grant, caller:{kind:"person", id:$reader},
        plan_digest:$plan}}}'
}

source_decision | trogon-provider-gateway session-approval \
  --tenant "$TENANT_ACCOUNT" --role source --nats-url "$APPROVAL_TLS_URL" \
  --ca "$BROKER_CA_PATH" --creds "$SOURCE_CREDS_PATH" \
  approve --expires-at-ms "$EXPIRES_AT_MS"
```

Use one `tls://host:port` endpoint and absolute paths. Omit `--ca` if the
default trust store verifies the broker. For mutual TLS, replace `--creds`
and its argument with `--client-cert "$CERT_PATH" --client-key "$KEY_PATH"`.
Leave `NATS_TLS_DISABLED` unset. Keep credentials and private keys out of JSON.

Save the positive `revision` from the `approved` receipt as `GRANT_REVISION`.
When access should end, submit the same decision with that revision.

```sh
source_decision | trogon-provider-gateway session-approval \
  --tenant "$TENANT_ACCOUNT" --role source --nats-url "$APPROVAL_TLS_URL" \
  --ca "$BROKER_CA_PATH" --creds "$SOURCE_CREDS_PATH" \
  revoke --revision "$GRANT_REVISION"
```

Both receipts contain only `action` and the original approval `revision`.
If publication or receipt delivery is uncertain, check the original
decision through the reader. Retry approval with the same expiry and
inputs. A live identical grant returns its original revision. Withdrawal
is permanent. A second withdrawal reports that the grant is already
withdrawn. Never create a new decision to resolve an uncertain outcome.

Send one JSON object of at most 256 KiB on standard input. Use the four
top-level fields in the example. The tenant must match the public account
key on the command line. Put exactly one of the following keys inside
`decision`. Each value is an object with all the listed fields. Use named
fields and string leaves, with no extra or repeated fields.

| Role | Decision key | Required fields |
| --- | --- | --- |
| `source` | `source` | `grant_id`, `caller`, `plan_digest` |
| `scheduler` | `start` | `attempt`, `caller`, `original_base64` |
| `launch` | `launch` | `attempt`, `execution_subject`, `start_digest`, `host_artifact_digest`, `supervisor_artifact_digest`, `product_artifact_digest`, `adapter_artifact_digest`, `supervisor_key`, `confirmation_key` |
| `primary` | `primary` | `attempt`, `reader`, `audience`, `plan_digest`, `model`, `driver` |
| `turn` | `turn` | `caller`, `outcome_writer`, `plan_digest`, `execution_attempt_id`, `started_digest`, `turn_id`, `user_message_id`, `assistant_message_id`, `prompt_text_digest` |
| `exit-observer` | `end` | `attempt`, `caller`, `original_base64` |
| `exit-observer` | `recovered_exit` | `attempt`, `caller`, `original_base64`, `start_digest` |

- Use authenticated `kind` and `id` fields for each `caller`, `reader` and
  `outcome_writer`. For start and exit, identify the execution service.
- Supply `driver_id`, `version`, `definition_digest` and `translation_contract`
  inside `driver`. The contract requires `message_type`, `version` and
  `definition_digest`.
- Encode SHA-256 digests and Ed25519 public keys as 64 lowercase hexadecimal
  characters. Use distinct supervisor and confirmation keys. Resolve launch
  measurements and model releases independently of Ready and caller input.
- Encode the exact original start or end protobuf bytes as standard padded
  Base64. The decoded command must fit in 128 KiB. For recovery, bind the
  end command to the recorded Started digest. Ordinary and recovered exit
  share one decision per attempt.
- Derive the turn fields as described below. Supply only the prompt digest.

### Check worker approvals before launch

Use the reader's dedicated TLS identity to check whether both owners
approved the same tenant, Session and attempt. Resolve the inputs from
trusted inventory independently of the proposed worker. Supply one JSON
object on standard input with `tenant`, `namespace`, `session_id`, `launch`
and `primary`. Use the two decision bodies from the table directly as
`launch` and `primary`. Omit the `decision` wrapper. The same 256 KiB limit
and TLS options apply.

```sh
trogon-provider-gateway session-worker-check \
  --tenant "$TENANT_ACCOUNT" --nats-url "$APPROVAL_TLS_URL" \
  --ca "$BROKER_CA_PATH" --creds "$READER_CREDS_PATH"
```

The command prints `{"approvals":"live"}` if the reader observes both
approvals. It writes nothing to the stream. A missing, mismatched,
expired or withdrawn decision fails the check. The result is a snapshot.
It grants no authority to start a worker. The running owner must keep
both watches from `AttemptApprovals::watch_worker` and verify Ready,
source access and the plan before dispatch.

### Check all five approvals for a managed assignment

Before either side of a handoff starts, use the read-only identity to
check that worker's launch, primary access and three source grants together.
For one Session, start with the same standard input as
`session-worker-check` and add these fields to the top-level object.

| Field | Supply from trusted inventory |
| --- | --- |
| `executor` | The supervising service's `kind` and `id` |
| `outcome_writer` | A different service's `kind` and `id` |
| `sources.executor` | The source decision body for `executor` |
| `sources.reader` | The source decision body for the person in `primary.reader` |
| `sources.outcome_writer` | The source decision body for `outcome_writer` |

Use a named `sources` object. Each decision body contains `grant_id`,
`caller` and `plan_digest`. The three IDs must be distinct. Each caller
must match its named principal and each digest must match `primary.plan_digest`.

```sh
trogon-provider-gateway session-assignment-check \
  --tenant "$TENANT_ACCOUNT" --nats-url "$APPROVAL_TLS_URL" \
  --ca "$BROKER_CA_PATH" --creds "$READER_CREDS_PATH"
```

The command prints `{"approvals":"live"}` only after checking all five
decisions. It publishes nothing and drops the watches on exit. A successful
check cannot start a worker or authorize a turn. The running owner must
still verify the retained registry plan, installed driver, measured guest,
Ready evidence and Team assignment, and monitor revocation.

### Check sender and recipient approvals together

Use `session-handoff-check` when a sender could lose approval while you
check the recipient. Supply one JSON object on standard input. Set
`sender` and `recipient` to the full assignment objects described above.
The combined input must fit in 256 KiB. Both Sessions must belong to the
authenticated tenant and have distinct namespace and Session ID pairs.
Each side can have its own executor, reader, outcome writer and plan.

```sh
trogon-provider-gateway session-handoff-check \
  --tenant "$TENANT_ACCOUNT" --nats-url "$APPROVAL_TLS_URL" \
  --ca "$BROKER_CA_PATH" --creds "$READER_CREDS_PATH"
```

The reader keeps all ten watches open through the final checks. It
prints `{"approvals":"live"}` only if every decision passes. A missing
approval or observed withdrawal on either side fails the whole check.
This snapshot grants no ongoing access. Verify the Team route,
assignment receipts and Ready state independently before enrollment.

### Check the handoff journals before launching workers

Build the gateway with `trusted-acp-peer`. For a new tenant, export
the two stream definitions before [initializing the journal series](../reference/provider-journal-leases.md#first-generation-for-a-new-tenant).
Have the storage operator provision these in the tenant's protected
account. Keep existing histories intact.

```sh
trogon-provider-gateway handoff-journal-config --tenant "$TENANT_ACCOUNT" stream --store primary
trogon-provider-gateway handoff-journal-config --tenant "$TENANT_ACCOUNT" stream --store recovery
```

Export one set of broker permissions per identity. Repeat the following
commands for `sender`, `recipient` and `recovery`. Set `WRITER_SERVICE`
to the sender's outcome writer for both `sender` and `recovery`.
Use the recipient's distinct outcome writer for `recipient`.

```sh
trogon-provider-gateway handoff-journal-config --tenant "$TENANT_ACCOUNT" \
  grants --holder "$HOLDER" --role monitor
trogon-provider-gateway handoff-journal-config --tenant "$TENANT_ACCOUNT" \
  grants --holder "$HOLDER" --role storage
trogon-provider-gateway handoff-journal-config --tenant "$TENANT_ACCOUNT" \
  grants --holder "$HOLDER" --role lease --service "$WRITER_SERVICE"
```

The export works offline. Apply each grant to a separate broker identity.
Stream reads and invalidation watches can see records outside a single
subject, so keep account boundaries aligned with the deployment's trust
boundaries. Use the [nine connection tables](#approve-both-sides-of-a-managed-handoff)
to select those identities. Pass only the issuers' public keys.

```sh
trogon-provider-gateway handoff-journal-check \
  --journals "$JOURNAL_CONNECTIONS_TOML" --tenant "$TENANT_ACCOUNT" \
  --sender "$SENDER_SERVICE" --recipient "$RECIPIENT_SERVICE" \
  --primary-xkey "$PRIMARY_ISSUER_PUBLIC_XKEY" \
  --recovery-xkey "$RECOVERY_ISSUER_PUBLIC_XKEY"
```

The check prints `{"journals":"ready"}` after all nine connections open,
the three invalidation watches catch up and both protected stream profiles
pass validation. The watches close on exit. This check requests no lease,
spends no sealing units and cannot establish that the issuers will accept
the keys or grants. Verify issuance separately before admitting traffic.

### Approve one managed turn

1. Grant Session source access separately to the person who submits the
   prompt and the service that records the outcome. Open the supervised
   Session with both grants and the executor's grant.
1. Have the turn owner call `managed_turn_pins` with the authenticated
   caller, approved prompt text, request ID, outcome writer, Session key,
   plan digest, attempt ID and recorded Started digest. Pair the result
   with the tenant in `TurnAccessPins`. Call `approve_turn` and keep the
   revision. Changing the prompt cannot create a new invocation under
   the same request ID.
1. Under the reader identity, resolve the same pins independently and
   call `watch_turn`. Pass its result to `execute_managed_turn` in
   `ManagedTurnCall` alongside the primary access, caller, request and
   trusted host. The service checks the exact Complete command against
   the tenant's sealed primary completion journal.
1. After an uncertain reply, obtain a fresh watch on the same decision
   and call `confirm_managed_turn`. This only reads a recorded completion.
   If the outcome remains unknown, reconcile it before proposing another
   invocation. To withdraw permission, have the turn owner call
   `revoke_turn` with the original pins and revision.

### Serve approved turns over RPC

1. Give the invalidation monitor, Session writer and RPC server separate
   authenticated TLS identities. The monitor uses `_INBOX.monitor.>` and needs
   [Session invalidation permissions](../reference/session-sealing-leases.md#invalidation-and-recovery).
   Pin the tenant, runtime service and issuer public key at startup in
   `SessionLeaseClientConfig`. Grant the writer seal and open access to
   `SESSION_EVENTS`. Keep the primary completion and sender recovery journals
   on their own sealing authorities.
1. Have the source owner issue three grants with separate IDs for the
   same tenant, Session and plan digest. The supervisor and outcome writer
   must be distinct services. The signed-in reader must be a person.
1. Use `trogon_model_access::provider_connection::session_rpc` to build
   `RegistryAssignmentPins` from the supervisor's `SupervisedSessionScope`,
   the independently resolved `ReadyLaunch` and `PrimaryAccessPins`, and
   the three `SourceAccessPins` in any order.
1. Call `ManagedAssignment::from_registry` with those pins, a read-only
   `AttemptApprovals` handle, the retained `RegistryReadyPlan`, the trusted
   turn host and the measured guest. It opens the source watches. The
   worker watches launch and primary approval before opening the Session
   and checks the lease again after admission. On replacement,
   [reopen the registry plan](#verify-the-agent-before-session-start)
   on a fresh reader connection and reuse the authorized pins.
1. In the gateway library, call `MonitoredSessionWriter::run_worker` with
   the three broker configurations, lease configuration, `SessionStorage`,
   assignment and shutdown token. It waits for the monitor to catch up,
   attaches the worker and serves one Session. Give the relay only the
   person's turn subject and reply inbox.
1. For multiple connections belonging to one person, use
   `MonitoredSessionWriter::run`. Inside its callback, attach each worker
   with `SessionStorage::attach_managed_worker` and await
   `ManagedSessionWorker::run_many`. Keep the workers inside the callback.
   Shutdown or loss of monitor health drops it. After losing authority,
   reconcile outstanding turns and start a fresh watch before resuming.
1. Send `RunSessionTurn` with the approved turn ID, Project, connection,
   revision and prompt. The worker reads the authenticated Started digest
   and checks the approval on each call, including retries. An altered
   prompt or withdrawn approval prevents delivery of a saved reply.

### Approve both sides of a managed handoff

Enable `trusted-acp-peer` in the gateway library. If you use
`trogon-model-access` directly, enable both `session-monitor` and
`trusted-acp-peer`. Prepare one `MonitoredHandoff` for each side using
the gateway's `monitored_session_writer` module.
Supply the monitor and writer identities described above, a restricted
Team store connection, Session storage and the worker's managed assignment.
Each side needs its own Ready Session, preissued assignment and fresh turn
ID. Keep the turn issuer separate from the workers.

Choose the role before reading any message. Give both active roles a
Session RPC configuration and a `PreissuedSessionReview` with separate
Peer and ACP responder connections. Open `TeamRuntimeInventory` with
read access to the ACP and directory records. For each active role, pass
that handle as `inventory` and the revision returned when the issuer
created that worker's assignment as `expected_revision`. Keep it separate
from the Session turn revision. After verifying Ready, the worker checks
the assignment against both runtime owners before enrollment. If the
receipt is stale, reconcile with the issuer before retrying.

- Use `HandoffRole::Recipient` with the expected sender and either
  `SignedReview` or `Autonomous`.
- Use `HandoffRole::Sender` with the direct assignment and a
  `SenderRecoveryJournal` backed by its own sealing authority.
- After losing a sender, use `HandoffRole::RecoverSender` with the same
  journal and a fresh `SenderReconnect`. Recovery requires the original
  live claim and matching sealed completion. It cannot resend the message
  or run the model.

When one supervisor owns both workers, call
`MonitoredSessionWriter::run_preissued_handoff_pair` with the sender,
recipient and a shutdown token. Use `DirectAssignment::when_enrolled`
so the sender can wait for the recipient to attach. The supervisor checks
for distinct Sessions and turn IDs in one account. Both workers verify
their own Ready and inventory records, then compare the Project, Team,
collaboration and exact sender and recipient Peer identities before either
enrolls. An error on one side stops the other. The pair returns success
only after both workers confirm completion.

For a registry-backed pair, use the gateway library's
`monitored_session_writer::run_registry_handoff_pair`. Supply the sender's
`ManagedHandoffWorker` and role first, then the recipient's worker and
role, followed by a shutdown token. Give each worker its own read-only
approval client, retained registry plan, turn host and `ManagedRelease`.
The release contains the Wasm bytes, provider lease, clock and workspace
root. The gateway checks each guest against its approved product digest
and checks launch authority before and after compilation. It opens the
source watches and calls the same paired supervisor. The host still
supplies the trusted inventory and credentials for each worker.

For a fresh exchange with [provider journal leases](../reference/provider-journal-leases.md),
enable the gateway's `trusted-acp-peer` feature and use
`handoff_journal_config::run_deployed_handoff` inside the supervisor that
holds both attempts' confirmation keys. A new process cannot reconstruct
these keys from the approval records.

1. For each broker-scheduled `SupervisedAttempt`, register the original
   supervisor and call `mark_ready_for_handoff` instead of `mark_ready`.
   It returns the stream position and a local `HandoffReady` handle only
   after the Ready write succeeds. Keep both execution owners alive.
   The handles alone cannot keep their confirmation keys alive.
   Build one `HandoffWorkerDeployment` per Session. Supply its handle,
   restricted registry reader, read-only approvals, assignment pins, registry inventory,
   managed primary resolver, outcome writer, installed driver, audience,
   custody client and measured release. Each side
   also needs its own Session monitor and writer, lease, Team context
   and Session storage.
2. Load the nine TLS identities with `handoff_journal_config::HandoffJournalConfig`.
   In the operator TOML, give each of `sender`, `recipient` and `recovery`
   its own `monitor`, `lease` and `storage` tables, such as `[sender.monitor]`.
   Each table takes an exact `tls://host:port` URL in `url`, either `creds`
   or both `client_cert` and `client_key`, and an optional `ca`. Use absolute
   file paths. The loader rejects repeated credential paths. Verify that
   the files also authenticate distinct broker identities.
3. Set `JournalIssuers.primary` and `JournalIssuers.recovery` to the two
   distinct issuer public keys. Both workers use the primary issuer.
   Only the sender can request recovery.
   Grant storage subscriptions under `_INBOX.sender-data.>`,
   `_INBOX.recipient-data.>` and `_INBOX.recovery-data.>` respectively.
4. Pass the configuration, issuer keys, the sender's deployment and
   `RegistryHandoffSender`, the recipient's deployment and
   `RegistryHandoffRecipient`, and a shutdown token. The gateway checks both
   deployments before opening either registry plan. Each supervisor must
   match its approved launch and use a distinct attempt confirmation key.
   The gateway retains each primary approval as it opens both plans
   concurrently. If either fails, it drops
   both and leaves journal storage unopened. The gateway derives
   the tenant and service identities from the two workers before opening
   storage. It calls `run_journaled_registry_handoff_pair` to install
   both completion journals and the sender's recovery journal inside the
   three active watches. The caller supplies no journal handles.

If the supervisor already holds two `JournaledHandoffWorker` values with
live registry plans, pass them to `run_configured_handoff` instead.

For separate supervisors, run `MonitoredSessionWriter::run_preissued_handoff`
on each side. Also use that single-worker entry point for `RecoverSender`.
Never start another pair to recover an uncertain outcome.

A result of `Ok(Some(()))` confirms the exchange. A signed decline also
completes the exchange without running the reviewer model. Shutdown takes
priority over resuming a pending callback, including sender recovery.
Cancellation (`Ok(None)`) or a monitor failure can arrive after the broker
commits an acknowledgment. Reconcile delivery before retrying. Never
resend a request solely because the worker stopped.

If you manage the writer watch directly, call
`ManagedSessionWorker::run_handoff_once` inside the monitored callback
on each side. Pass the Team store connection, the same typed role and
the shutdown future. Use `SignedReview` for a person's choice or
`Autonomous` for an assigned task that can proceed without input.
The sender accepts only the reply to its direct assignment.

Have the independent issuer check the received task and approve the
exact rendered prompt, including any signed review focus. For the
return turn, verify the reply against the send receipt before approving
the sender's prompt. Use the corresponding Session, actor, outcome
writer, attempt, plan digest and Started digest for each approval.

The signed choice alone cannot start the model. Each reserved turn waits
up to five seconds for its first approval. A mismatched, expired or
withdrawn grant ends the turn. A direct RPC call reports busy during the
reservation. Outside a reservation, RPC calls still require an approval
that already exists.

For an owner that issues an exclusive assignment at startup, call
`MonitoredSessionWriter::run_owned_handoff` with a `MonitoredOwnedHandoff`.
Resolve each worker's `OwnedSessionAssignment` from its own runtime
inventory and expiry. Both workers still need separate turn approvals.
Use `OwnedHandoffRole::Recipient` on the receiving side. On the sending
side, choose `OwnedHandoffRole::Sender` for a single exchange or
`OwnedHandoffRole::JournaledSender` to retain the request and both write
revisions before dispatch. Both one-shot roles retire the assignment
and binding when they return. Neither can be resumed afterward.

For connector replacement, supervise the sender inside
`run_with_owned_session_turn`. Call `turn.retain_owned_sender` before
the first send and keep that callback open until recovery finishes.
If the connector stops after sealing its turn, use
`OwnedHandoffRole::RecoverSender` with a fresh `SenderReconnect`,
independently resolved sender inventory and the original journal.
Give the replacement read access to the ACP Session and Team directory
records. It verifies both sources, the original assignment and the exact
binding before enrollment and again after confirming the sealed reply.
Both the supplied expiry and the original capped deadline must remain
live. Recovery cannot send, run the model, renew ownership or retire
either record. Preissued and exclusive journals are incompatible.

With preissued assignments, `HandoffRole::Sender` retains the sender's
request before dispatch. Bind the recovery journal
to its own sealing authority. If the request conflicts with a retained
request for the same attempt, the sender stops before sending.

### Retire an attempt after losing its supervisor

First withdraw the launch and primary approvals and confirm that the
worker stopped. A missing heartbeat alone cannot establish termination.
Keep the original Started digest in the execution inventory when the
attempt starts. It covers the recorded fact, whose fields differ from
the start command.

1. Have the exit observer verify the tenant, Session, execution service
   principal, attempt ID, outcome and time. Pair the exact end command
   with the inventory's Started digest in `RecoveredExitPins`.
1. Call `approve_recovered_exit` under the exit observer identity. This
   consumes the same decision slot as `approve_end`. If a different
   decision already exists, stop and reconcile the recorded outcome.
1. In the replacement service, use `watch_plan_sources` to reopen the
   approved plan with the executor and reader grants. Call
   `SessionRuntime::inspect_session` on a read-only store with the trusted
   plan digest. Compare the attempt ID and Started digest to the inventory.
   A recorded Ready fact cannot establish that a worker is still running.
1. Supply the tenant, Session key and authenticated executor principal
   independently to `SupervisedSessionScope::open` with the protected
   stream profile, plan owners and codec. Read the approval with
   `watch_recovered_exit` and pass it to `SupervisedSession::retire_after_loss`.
   A mismatch with the recorded Started fact prevents the append.
1. Retry an uncertain append with the original approval while it is
   live. After confirming retirement, revoke it with
   `revoke_recovered_exit` and the original approval revision. A new
   attempt needs a fresh ID, keys and approvals. Pass the scheduler's
   new start approval to `bind_attempt` on the same Session handle.

## Verify the Agent before Session Start

Use separate operator and runtime identities. Provision the Agent registry
and configuration streams with the helpers in `trogon-session-plan`. Use
explicit names, subject prefixes and replica counts. Give the Team host
read access to the registry. Keep writes with the Agent platform.

1. Verify the Agent identity, key possession, original configuration and
   any fork provenance. Store the exact bytes with
   `AgentConfigurationArtifactWriter::store_once`. Use
   `AgentRevisionWriter::provision` to create the first revision. Reuse
   the same command ID for a retry on that Agent.
1. Authorize the caller, current hierarchy placement, project and revision
   independently of the submitted plan. Open an `AgentRevisionReader`
   with the configuration reader. Pass it and the registered runtime
   interpreter to `AgentRevisionPlanSource::new`. Call `admit` with the
   authorized project, revision and deadline. The source checks the
   original provisioning parent. If the Agent has moved to another project,
   this source cannot establish access there.
1. For managed `ModelSelection` settings, build a `ManagedPrimaryResolver`
   from the authorized project, revision and provider route. Pass it to
   `RegistryReadyPlan::new` with the Session key, approved plan digest,
   retained revision and independent model policy lease. Obtain the
   digest from the launch inventory before reading Session history.
1. For a replacement worker, build `RegistryReadyPlanInventory` with the
   existing registry and configuration stream settings, Session key, plan
   digest, approved `ModelSelectionRuntime` and revision deadline. Call
   `RegistryReadyPlan::open` with a restricted JetStream context, that
   inventory, the resolver and a live model policy lease. It opens both
   stores and checks the active revision and original configuration within
   five seconds. A missing store, policy withdrawal or either deadline
   stops the read. The returned plan retains both authorities.
1. Have the access owner call `approve_source` for each caller. Under
   the reader identity, pass the registry plan and those `SourceAccessPins`
   to `watch_plan_sources`. The tenant, Session key and digest must match.
   Call `revoke_source` with the original revision to withdraw one caller
   while retaining the others. Reapproval needs a fresh grant ID and a
   new watch. Existing handles stay withdrawn.
1. After an archive, stream replacement or observation failure, stop
   the worker. Reopen the protected stores and obtain fresh authority
   before starting another worker.

## Generate client permissions for a tenant account

Run `team-grants` offline for each client connection. Use the same
tenant, caller and connection ID that the client will use. For example,
a dedicated channel reader and writer needs only the channel grant.

```sh
team-grants --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CHANNEL_CONNECTION_ID" --grant channel
```

Review the JSON and apply it as the NATS user's `permissions` block
inside that tenant's account. The command does not issue credentials,
change a broker or enroll a Session. Publish subjects identify the
caller. The tenant account provides isolation between tenants. Never
reuse this block in a shared account.

Repeat `--grant` for each service the connection needs. A private role
worker uses `--grant peer --grant private-role` and adds `--grant acp-client`
when it drives an ACP Session. Without ACP, the only subscription in
the generated block is the connection's reply inbox.

| Grant | Permitted requests |
| --- | --- |
| `peer` | Enrollment, heartbeat, detach, roster, send, status, batch preparation and acknowledgment |
| `channel` | List, join, leave, read, post and advance a reader cursor |
| `work` | List, get, claim, renew and complete ordinary work |
| `private-role` | List, get, claim private work and complete it |
| `job` | Get a job, submit a step result and submit a review |
| `input` | Request and read a review choice. Only a signed person can answer. |
| `acp-client` | Prompt and cancel one Session, receive client operations and read its dedicated streams |
| `acp-responder` | Consume commands on one dedicated prefix and publish text updates and responses for one Session |

The command rejects duplicate grants and combining `work` with
`private-role`. Use separate connections for those workers. The host
still checks the current assignment, membership and operation policy.

### Separate the review worker from the ACP responder

Assign a unique lowercase ACP prefix to one native Session. Provision
its streams before starting either process. The client subscription
and JetStream reads cover the entire prefix. Never share it between
Sessions, even when the Session IDs differ.

Generate a separate permissions block for each NATS user. The worker
can request a human review and prompt the assigned Session.

```sh
team-grants --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CONNECTION_ID" --grant peer --grant input \
  --grant acp-client --acp-prefix "$ACP_PREFIX" --acp-session "$NATIVE_SESSION_ID"
```

The text responder uses its own credentials. Omit `--caller` and
`--connection` and select `acp-responder` alone.

```sh
team-grants --tenant "$TENANT_ID" --grant acp-responder \
  --acp-prefix "$ACP_PREFIX" --acp-session "$NATIVE_SESSION_ID"
```

Set the responder's NATS `custom_inbox_prefix` to
`_INBOX.<tenant>.acp:responder.<prefix>` without a trailing wildcard.
The colon keeps this inbox separate from every allowed Peer caller ID.

For on-demand review, add `--acp-elicitation` to the responder command
and `--acp-replies` to the client command. The responder can then
request `elicitation/create` for the assigned Session and the client
can reply on the responder's inbox. The worker still requires the
approved review form and a fresh nonce for the current turn. Neither
flag authorizes a tool call or a human decision. Omit both flags for
review before the prompt.

## Run team-peer as a Kubernetes Job

Use the standalone `trogon-team-peer` chart to start one `team-peer` Job
against an existing approved ACP Session. Install the release in the
tenant's Kubernetes namespace. The chart mounts an existing NATS Secret
and passes only Session identity plus worker mode flags. It does not
provision hosts, guests, bindings, streams or credentials.

Prepare the trusted binding and keep the worker's NATS scopes dedicated.
Grant `peer` and `acp-client` to that connection. Add `input` for signed
review and `private-role` for a role worker. Follow the
[separate responder instructions](#separate-the-review-worker-from-the-acp-responder)
to provision the ACP responder under its own credentials. Use separate
Sessions and connections for `run` and `run-role`. Keep ordinary `work`
grants off a private-role connection, and keep an ordinary `run` worker
stopped on a Session that waits for private role offers.

Create one Secret in the release namespace with `credentials.creds`. Set
`ca: true` only when that Secret also holds `ca.crt` for a private CA.
Set `natsUrl` to the TLS broker endpoint alone. Never put credentials,
private request bodies, fencing tokens or tool permissions in values or
flags.

Supply exactly one complete `mode` object. Helm deep-merges maps, so do
not mix `run` and `run-role` keys in the same values file.

| Value | What to supply |
| --- | --- |
| `serviceImage.tag` and `serviceImage.digest` | Full build commit and `sha256:` digest of the matching `trogon-team-peer` image |
| `natsUrl` | TLS broker URL, for example `tls://peer.example.invalid:4222` |
| `credentialsSecret` | Name of the existing Secret with `credentials.creds` |
| `ca` | `true` to mount `ca.crt` from that Secret, otherwise `false` |
| `tenant`, `caller`, `connection`, `installation`, `session`, `collaboration` | Exact identity from the trusted binding |
| `mode.kind` | `run` or `run-role` |
| `mode.acpPrefix` | Dedicated lowercase ACP prefix for that Session |
| `mode.maxTurns` | Positive turn limit required for `run` |
| `mode.reviewProject` and `mode.reviewTeam` | Supply both for signed review in `run`. Omit both for autonomous turns |
| `mode.reviewOnDemand` | Set to `true` with both review fields and the elicitation and reply grants to let ACP request review during a prompt |
| `mode.role`, `mode.project`, `mode.team`, `mode.maxBudget`, `mode.waitSeconds` | Required for `run-role`. Use a positive integer budget up to 9007199254740991 and a wait of 1 to 300 seconds |
| `activeDeadlineSeconds` | Optional Job deadline from 1 to 86400 seconds |
| `imagePullSecrets` | Optional pull Secret names when the registry requires them |

```sh
chart=devops/helm/charts/trogon-team-peer
helm lint --strict "$chart" -f "$TEAM_PEER_VALUES"
helm install remy-run "$chart" -n "$NAMESPACE" -f "$TEAM_PEER_VALUES"
kubectl -n "$NAMESPACE" logs job/remy-run-trogon-team-peer
```

The Job requests one completion with `backoffLimit: 0` and `restartPolicy: Never`.
The chart never sets `ttlSecondsAfterFinished`. A finished Job does not
mean the assignment completed exactly once. Before another attempt,
confirm the previous Pod stopped, wait for the connector's ten-second
lease to expire, and inspect the Peer receipt or Work claim. Use
[Recover an uncertain turn](#recover-an-uncertain-turn) or
[Check an assignment after disconnecting](#check-an-assignment-after-disconnecting)
as needed. Uninstall the release, then install again only after that
check.

## Resolve the Team and native Session independently

Enable this check when the Team directory and the ACP provisioner can
publish separate records. The Team host will deny access if either record
is missing, revoked or inconsistent with the assignment.

1. Provision `TEAM_DIRECTORY` and `TEAM_ACP_SESSIONS` as protected native
   KV buckets in the tenant account. Follow the same storage restrictions
   as `TEAM_SESSIONS`. Keep delete markers. Disable purge and eviction.
   Never replace either bucket while a corresponding assignment exists.
1. Give the directory service write access only to `TEAM_DIRECTORY`.
   Call `TeamDirectory::register` with the logical tenant, Project,
   collaboration reference and Team ID. One reference identifies one
   Team within that tenant and Project.
1. Give the ACP provisioner write access only to `TEAM_ACP_SESSIONS`.
   After dedicating a native Session, issue a fresh caller ID.
   Call `AcpSessionInventory::provision` with a `ProvisionedAcpSession`.
   Include the authenticated broker account, logical tenant, Project,
   stable Agent ID and revision, provider Session
   namespace and ID, installation, native Session ID, caller,
   collaboration reference and exclusive Unix expiry in milliseconds.
   Obtain these values from the provisioning operation. Peer enrollment
   and the broker account cannot establish the logical tenant.
1. Give the Session owner and Team host read access to both buckets.
   Keep Peer workers and the relay out of both. In the Session owner,
   open `TeamRuntimeInventory` once. Call `resolve` with the verified
   plan, verified broker account, authenticated tenant and caller, and
   proposed assignment expiry.
   Use the returned runtime for the assignment below. For an exclusive
   handoff, call `OwnedSessionAssignment::from_inventory` with the
   verified Ready route, restricted connection and open inventory.
   The assignment must end by the ACP deadline.
1. Start every Team host, including replacements, with
   `--managed-peers --require-runtime-inventory`. This also requires
   assignment-backed bindings. On each resolution the host checks both
   records before and after checking Agent placement and membership.
   Without this option the existing assignment settings still apply.

Retain each revision. A retry with identical values returns the same
revision. Use the respective owner's `revoke` method with the original
record and revision. A revoked caller or collaboration reference cannot
be reused. An ACP revocation affects one caller. Revoking a directory
mapping affects every caller using that reference in that Project.
After a lost reply, read the current record before retrying.

### Publish or revoke a runtime record

Each owner can run `team-runtime-inventory` with its own TLS operator
TOML file. Use the `url`, `creds` and optional `ca` fields shown for the
hierarchy feeds, with separate credentials for each role. The command
opens existing buckets and accepts one JSON object of at most 4,096
bytes on standard input. It prints only the status and revision.

| Owner | Bucket | Subscribe |
| --- | --- | --- |
| Directory | `TEAM_DIRECTORY` | `_INBOX.teams.directory.>` |
| ACP provisioner | `TEAM_ACP_SESSIONS` | `_INBOX.teams.acp.>` |

For each owner, replace `B` with its bucket name. Allow publishing to
`$JS.API.STREAM.INFO.KV_B`, `$JS.API.STREAM.MSG.GET.KV_B` and the
owner's keys under `$KV.B.>`. Scope keys to the tenant using the first
hex component. The directory key continues with the Project and
collaboration reference. The ACP key continues with the caller.

Supply `tenant_id`, `project_id`, `collaboration_ref` and `team_id`
from the directory service. Record the returned revision.

```sh
team-runtime-inventory --operator-nats-file "$DIRECTORY_NATS_FILE" \
  directory register < "$DIRECTORY_RECORD"
```

From the authenticated ACP provisioning result, supply `broker_account`,
`tenant_id`, `project_id`, `agent_id`, `agent_revision`, `namespace`,
`session_id`, `installation_id`, `native_session_id`, `caller_id`,
`collaboration_ref` and `expires_at_ms`. The revision and expiry are
positive integers. All other fields are strings.

```sh
team-runtime-inventory --operator-nats-file "$ACP_NATS_FILE" \
  acp provision < "$ACP_RECORD"
```

Before enrollment, check each record against its original JSON and the
revision on its receipt. Each check needs the corresponding reply inbox
and permission to request stream information and read from the leader.
It needs no publish permission on `$KV.B.>`.

```sh
team-runtime-inventory --operator-nats-file "$DIRECTORY_READER_NATS_FILE" \
  directory check --expected-revision "$DIRECTORY_REVISION" < "$DIRECTORY_RECORD"
team-runtime-inventory --operator-nats-file "$ACP_READER_NATS_FILE" \
  acp check --expected-revision "$ACP_REVISION" < "$ACP_RECORD"
```

Each command prints `matched` and the revision only when the live record
matches all supplied fields. An expired ACP record fails the check.
A mismatch or unavailable read leaves the record untouched. Resolve it
with the record owner before proceeding. These are separate observations.
The Session owner must still verify the Team assignment, Ready evidence
and approvals at launch.

To withdraw access, use the original object and its returned revision.
Run only the command for the record you intend to revoke. A successful
revocation reports the revision it removed.

```sh
team-runtime-inventory --operator-nats-file "$ACP_NATS_FILE" \
  acp revoke --expected-revision "$ACP_REVISION" < "$ACP_RECORD"
team-runtime-inventory --operator-nats-file "$DIRECTORY_NATS_FILE" \
  directory revoke --expected-revision "$DIRECTORY_REVISION" < "$DIRECTORY_RECORD"
```

## Enable private assignments

Use one active Team host for a tenant account. Stop the old host before
starting a replacement. The host serializes operator decisions with batch
preparation within that process. Keep the host and worker credentials separate.

The packaged Team host reads Session bindings. Provision them in your
Session owner with the `team-sessions` feature of `trogon-model-access`.
Use [independent runtime records](#resolve-the-team-and-native-session-independently)
for the mapping. Your deployment supplies the provisioners, launch
authority and dedicated ACP Sessions.

1. Provision the Checkout Team and add Quinn and Remy by their stable Agent
   IDs. Give each a dedicated ACP Session with its own prefix, a running
   agent, and provisioned command, response and client operation streams.
1. Reserve writes to `TEAM_SESSIONS` for the trusted Session owner. Use the
   same KV protections as the hierarchy buckets. Keep delete markers and
   prevent purges or eviction while any corresponding Peer history exists.
   Issue a new caller ID for each Session. The grant and claim belong to
   the Agent. A broker caller ID identifies its Session and can differ
   from that Agent ID.
1. Provision `TEAM_SESSION_ASSIGNMENTS` with the same KV protections.
   Only the trusted runtime can write assignments. Give the Session
   owner and Team host read access. Keep both buckets private from
   workers. Upgrade the Team host before publishing version 2 or 3 bindings.
1. In the runtime, verify the active attempt with `SessionRoutes::verify_ready`.
   Open `trogon_team_nats::TeamSessionAssignmentPublisher` and call
   `create` with the verified plan identity, broker account from the
   launch, a `ReadyAttemptPin` from the attempt ID and start digest,
   and a `TrustedTeamSessionRuntime`. Set a short absolute expiry in
   Unix milliseconds within the deployment's authorization window.

   Resolve the logical tenant, Team, installation, native ACP Session,
   caller and collaboration reference from authenticated runtime state.
   Never use a broker account key as the logical tenant ID or copy
   worker enrollment flags into the assignment. Keep the returned
   inventory revision for revocation. Retrying identical inputs returns
   that revision. A replacement needs a new attempt and caller.
1. Run one owner per attempt. Call `SessionRoutes::bind_team_session`
   with the Session runtime, approved primary access and the owner's
   JetStream context. It verifies Ready again and publishes a version 3
   binding pinned to the assignment revision and Agent configuration.
   A second owner cannot adopt a live binding. If either source is
   unavailable, leave the worker stopped.

   For a Peer worker with independent directory and ACP owners, call
   `OwnedPeerLaunch::from_preissued_inventory` with the verified Ready
   route, broker account, open assignment publisher, restricted worker
   requester, open `TeamRuntimeInventory` and the nonzero revision from
   the issuer. The owner needs read access to all three buckets. This
   checks the live assignment before and after resolving both owners.
   It leaves the worker stopped if any record disagrees or the assignment
   outlives ACP approval. Keep `--require-runtime-inventory` on the Team
   host so it checks access again after enrollment.

   Deployments without these two independent records can still use
   `OwnedPeerLaunch::from_preissued` with the verified Ready route,
   broker account, owner JetStream context and restricted worker
   requester. Pass the launch to `SessionWorker::run_with_owned_peer`.
   It claims the binding itself, so skip the separate
   `bind_team_session` call. A different caller, tenant, assignment
   revision or runtime mapping prevents startup. Stopping this worker
   removes its binding and leaves the assignment for its issuer to revoke.
   Use a fresh attempt and caller for the next worker.

   If you called `bind_team_session`, keep the returned `TeamBinding`
   alive. Await `stop()` when the Session ends to confirm removal of
   that exact binding. Dropping the handle requests cleanup without
   waiting for confirmation.

   Both paths remove the binding when the Session source, plan, launch or
   primary approval is withdrawn, or the assignment expires. Renewing an
   approval cannot revive the old binding. The owner also rechecks Ready
   and the binding every five seconds. If an authorized turn advances
   the history during the check, the owner reads the evidence again within
   the same five-second deadline. A changed attempt or a failed authority
   read stops the worker.

   To stop access independently, revoke the assignment at its original
   revision with the original plan, broker account, attempt and runtime.
   The Team host checks the assignment during each authorization,
   including after reading membership. An expired, changed or missing
   assignment blocks access even if the owner crashed. After revocation,
   refresh Team activity. The Session and its handoffs disappear from
   the live view. The history remains in JetStream. A crash alone does
   not revoke access before expiry.

   By default, version 1 bindings remain readable without the inventory.
   They require explicit revocation by the original publisher and have
   no assignment expiry. For migration, revoke the old binding and issue
   a fresh caller. A version 1 record for Quinn under the lowercase hex
   key `<hex tenant>.<hex caller>` looks like this.

   ```json
   {
     "version": 1,
     "tenant_id": "demo",
     "project_id": "shop",
     "team_id": "checkout",
     "agent_id": "quinn",
     "session_id": "managed-quinn",
     "agent_revision": 1,
     "collaboration_ref": "checkout",
     "installation_id": "installation-quinn",
     "native_session_id": "session-quinn",
     "caller_id": "quinn"
   }
   ```

   The host checks current membership, placement and Agent lifecycle
   when reading a binding. Activating a newer Agent revision leaves the
   Session on its pinned revision. Archiving the Agent withdraws Team
   access and removes the Session from live activity. It does not end
   the Session or rewrite its history.
1. Grant each worker only its own Peer methods on
   `peer.v1.<caller>.PeerService.<method>` and replies under
   `_INBOX.<tenant>.<caller>.<connection>.>`. Generate the exact grants with
   [`team-grants --grant peer`](#generate-client-permissions-for-a-tenant-account)
   or `PeerPermissions::for_connection`. A running worker also needs its own
   ACP bridge permissions. Dedicate one prefix and its streams to each
   Session. The worker subscribes to `<prefix>.v1.session.*.client.>`
   and publishes `agent.prompt` and `agent.cancel` only for its native
   Session. Grant response-only replies for agent callbacks. Allow stream
   info, message lookup and pull consumer operations on that prefix's
   `CLIENT_OPS` and `RESPONSES` streams, plus acknowledgments on
   `RESPONSES`. The worker uses its own inbox partition for JetStream
   replies too. Never grant a worker `_INBOX.>`, access to other Sessions,
   Team or Peer histories, authority buckets or encrypted storage.
1. Grant the host access to the Peer event stream, snapshots, vault,
   direct routing history and operator decisions, and read access to the
   Session bindings. Inject
   `TROGONAI_PEER_VAULT_KEY_HEX` from the tenant's secret manager as a random
   32-byte key encoded in hex. Use the same key after restart. Losing the key
   makes pending messages unreadable.
1. Add `--managed-peers` to the Team host command above. Keep the hosted
   Console upstream unchanged.
1. To require a live assignment for every managed Session, first drain
   workers using version 1 bindings and settle their pending deliveries.
   Revoke those bindings and issue new callers through the runtime.
   Start the host with `--managed-peers --require-session-assignments`.
   Keep both flags on replacement hosts. A legacy caller can no longer
   enroll or use an existing attachment, even if the Agent remains a
   Team member. Removing the flag restores legacy admission for any
   version 1 bindings that have not been revoked.

The host accepts up to 128 retained Peer histories. Monitor storage and
history length before enabling long-running workers. Each heartbeat consumes
one event toward the 4,096-event Peer replay limit. At the limit the host
can still read the history and return an existing receipt after checking
the caller and the original request. It refuses any command that would
append another event, including a heartbeat, acknowledgment or retirement.
An active attachment can therefore expire before a retry. Move to a new
Session before the history fills. An unavailable authority stops delivery.

### Run a single trusted owner for both records

If the trusted launch runtime also owns Session bindings, enable the
`team-sessions` feature of `trogon-model-access` and use
`SessionRoutes::own_team_session` instead of calling `create` and
`bind_team_session` separately. Pass the Session runtime, approved primary
access, the owner's JetStream context, the authenticated runtime mapping
and an absolute expiry in Unix milliseconds. Only this owner needs write
access to both buckets. Keep that access away from Peer workers, the Team
host and the Console.

Upgrade the Team host before using this API. It writes version 2 assignment
records so a separate publisher cannot confirm the same assignment or bind
a second owner. The separate publication path still uses version 1 assignment
records. The single owner issues version 2 Session bindings. A supervisor
claiming a separate publisher's assignment issues version 3 Session
bindings. Older hosts reject those claims. Upgrade all readers first.

Start the worker only after the call returns a `TeamBinding`. The owner
caps expiry at the earliest authorization deadline. A competing start
cannot adopt an existing assignment. A failed binding retires the new
assignment without replacing the caller's existing binding. Once the owner
has written an assignment, even a failed start consumes the attempt.
Use a new attempt and caller for the next launch.

Pass a cancellation-safe worker future to `binding.supervise(worker)`.
When the owner detects withdrawal or expiry, the supervisor drops the
worker and waits for cleanup. On normal completion it returns the worker's
result only after both records have been retired. Handle the outer binding
error separately from any error returned by the worker.

Enable `team-sessions` in the authenticated Session owner. After
`SessionStorage::attach`, build `OwnedPeerLaunch` with the verified broker
account for the tenant, its trusted runtime mapping, the worker's
`PeerRequesterConfig` and the requested expiry. Keep the logical tenant ID
separate from its broker account key. The caller and logical tenant must
match the mapping, and the account must match the approved Ready launch.

For one Session and one Peer, call `SessionWorker::run_with_owned_peer`.
Pass the signed Session RPC's authenticated TLS configuration, the owner's
JetStream context, the launch and a separate restricted Peer connection
using the worker's reply inbox. Supply a cancellation-safe callback and
a shutdown signal. The RPC starts first. Only an admitted worker receives
the `PeerRpcClient`. Keep the owner's storage credentials out of the callback.

For an ACP worker, enable the `trusted-acp-peer` feature on
`trogon-model-access`. It includes `team-sessions`. Call
`launch.trusted_peer_run(prefix, max_turns)?` with the assigned ACP prefix
and a nonzero turn limit. Pass
`|rpc| async move { run_enrolled_attached(&rpc, acp, run).await }` as the
callback. Give `acp` only the worker's permissions for its assigned Session.
Never derive the prefix or Session ID from the message body.

To require a [signed review choice](#enable-signed-review-choices), call
`into_review_run` instead. Keep the returned launch and run together.

```rust,no_run
let (launch, run) = launch.into_review_run(
    prefix,
    max_turns,
    worker_client.clone(),
    &ready,
    ReviewPromptStrategy::BeforePrompt,
)?;
```

Pass this launch to `run_with_owned_peer` and this run to its callback.
The review uses the verified Ready project, the enrolled Team and the
worker's restricted requester configuration. A different broker account,
Session, attempt or plan prevents startup. Only enable this policy on a
worker dedicated to direct assignments. A reply or a mixed batch cannot
open a review request.

With `BeforePrompt`, a decline or expiry returns a fixed reply without
calling the model. Choose `ReviewPromptStrategy::OnDemand` only when the
Session should start immediately and may request a focus during the turn.
Without review enabled, the worker makes no input requests. A review choice
never authorizes a tool call.

### Run one review on the installed Session

When the launch owner hosts the measured guest, use
`SessionWorker::run_preissued_session_review_once` with the
`trusted-acp-peer` feature. Start from a worker with independent execution
and model approvals. The worker verifies its own Ready route, reads the
assignment from the issuer and claims that revision. It enrolls one Peer
with `BeforePrompt` and a limit of one turn.

```rust,no_run
let review = PreissuedSessionReview {
    broker: verified_account,
    peer: requester,
    client: restricted_peer_client,
    responder: acp_responder,
    acp_prefix,
    revision: connection_revision,
    turn_id,
};
let outcome = worker
    .run_preissued_session_review_once(&session_nats, &owner_js, review, shutdown)
    .await?;
```

Use the connection revision from the authenticated owner and a fresh,
nonzero turn ID. The restricted Peer connection needs both review input
and ACP client grants. Keep the owner credentials separate. The worker
releases its binding on completion and leaves the assignment for its issuer.

This path reserves the Session for the entire review. A direct
`RunSessionTurn` call returns `RESOURCE_EXHAUSTED` while the worker owns
the turn, including while it waits for a person to answer. Only the
in-process handle can start the guest. Use `run_with_owned_peer` for a
separate relay that needs the signed RPC endpoint.

Preprovision the streams for a dedicated ACP prefix. Use lowercase ASCII
letters, digits, underscores and hyphens. Never share a prefix between
Sessions because client subscriptions and stream reads span the prefix.

1. Add the grants from `trogon_team_rpc::AcpClientPermissions::for_assigned_session`
   to the client's own reply inbox permissions. Pass `None` for the responder
   inbox unless the Agent makes client requests. For those requests, pass its
   dedicated inbox prefix without a trailing wildcard.
2. Use a separate connection for the responder. Apply
   `acp_nats_agent::AgentPermissions::for_assigned_session` for the same
   prefix and native Session. The responder needs no Session RPC, model
   credential or Team storage access.

Use an inbox dedicated to one assignment. The worker rejects a batch
containing multiple messages. It waits up to 15 seconds for its own
command subscription to start and checks the reserved message ID, exact prompt and signed focus
before invoking the guest. It sends a Peer reply only when the ACP text
matches the guest's sealed answer. A declined review returns the fixed
reply without starting the responder. After committing a reply and
acknowledging the original, the worker keeps its attachment for up to
120 seconds while the sender processes the reply. Only an application
acknowledgment for that exact reply confirms delivery. A temporary status
lookup failure retries only the read within the same deadline. If the
wait fails, check the existing receipt before retrying. A
`ResponderShutdown` error means the sender acknowledged the reply but
the worker could not confirm ACP cleanup. Inspect the responder before
starting another one. Do not repeat the model turn.

Await the worker inside its supervisor. Stopping the owner cancels any
in-flight invocation. It cannot undo a provider call that already ran.

### Deliver the reply to the sender's installed Session

The lower-level `SessionWorker` calls below read the live assignment.
They do not check an independent issuer receipt against the ACP and
directory records. For that check, use the
[managed handoff roles](#approve-both-sides-of-a-managed-handoff)
on both sides. Never retry a rejected managed handoff through these calls.

Give each Session its own assignment, restricted Peer client, ACP
responder and prefix. The launch owner can attach both workers to
existing storage with `SessionStorage::attach_approved_worker`. Pass
the authenticated launch and model approvals, admission policy, codec,
turn host and measured guest for that Session. The owner checks the
guest digest and the live approvals before returning the worker. A
single watch channel cannot supply both approvals.

For a directed handoff, pin the receiver to the sender's authenticated
runtime mapping before starting either worker. The launch owner chooses
the input policy. For a signed review, use the following call.

```rust,no_run
let expected = ExpectedAssignment::for_session(&sender_runtime)?;
let policy = PreissuedAssignment::SignedReview(expected);
let outcome = reviewer
    .run_preissued_session_assignment_once(&session_nats, &owner_js, review, policy, shutdown)
    .await?;
```

When the owner allows the reviewer to work without human input, choose
`PreissuedAssignment::Autonomous(expected)` at launch and omit the
reviewer's Session input grants. Both modes require live execution and
model approvals. Never switch modes after a missing grant, a decline or
an input timeout. A different sender, a reply or a mixed batch stops the
receiver before it reserves a turn, requests input or acknowledges work.

Use the reviewer's authenticated runtime mapping to build
`DirectAssignment::for_session(&target, request_key, text)`. Only the
launch owner needs that mapping. Use a stable request key outside the
reserved `managed-reply-` namespace and up to 2,048 bytes of nonblank
text. To start both workers together, call `assignment.when_enrolled()`
and pass the returned assignment to the sender. It waits up to 120
seconds for the exact reviewer to advertise autonomous delivery on the
Peer roster. Neither worker needs access to the Console. For an existing
request, check its receipt first. Never use a display name to choose
the destination.

Pass the assignment, the sender's `PreissuedSessionReview` and a shutdown
signal to `SessionWorker::run_preissued_session_reply_once`. The sender
checks the tenant, Team and collaboration, claims its assignment and
enrolls once. It sends through the restricted Peer client and checks the
receipt against both Peer IDs, the collaboration and the message size.
If sending is unconfirmed, check activity before retrying. The sender
reads the status for the same key. If that exact reply was already
acknowledged, it returns `ReplyAcknowledged` before waiting or starting
another turn. Acknowledgment of the original request alone does not
prove that its reply was consumed.

The same attachment accepts only a reply from that reviewer to the
accepted message. The sender waits up to 120 seconds for a reply batch.
Empty polls and capacity retries share this deadline. If it expires,
check the receipt before trying again. The deadline does not interrupt
delivery, a model turn or acknowledgment once started.
The sender confirms reviewer presence before reserving a turn.
It passes the review text to the sender as untrusted
input without forwarding the reviewer's signed instructions. The sender
acknowledges the reply after its own turn finishes and sends no further
message.

Keep the sender's binding active while the reviewer reads the final
receipt. The sender checks the live roster for up to 120 seconds after
acknowledgment, then detaches when the one-turn reviewer leaves.
Roster absence only controls teardown. The reviewer still checks the
application acknowledgment itself. If the sender reports
`ReviewerShutdown`, check the reviewer and the receipt before restarting.
The sender has already acknowledged the reply.

If the acknowledgment response is lost, the worker retries only the
same batch on its current attachment while the lease remains live.
It checks the batch ID, ordered message IDs, preparation time and
acknowledgment timestamp. A denied request or mismatched receipt ends
the attempt. After a process crash, reconcile the installed Session
outcome before authorizing another turn. A reservation cannot prove
that the provider finished.

If the sender's installed turn returns an error while the owner is
still running, the owner can check for a lost response. After confirming
detach, it enrolls again and reads the outstanding reply once. It checks
the original message ID, reviewer, recipient and collaboration, then
reconstructs the exact prompt from the batch. The Session must confirm
the same turn ID, prompt digest, connection revision, sealed answer
and completed history under live approvals. Only then can the sender
acknowledge the reply. This check uses no new turn reservation, ACP
prompt or model call.

An unconfirmed completion leaves the reply pending. Keep manual retry
controls in effect. This automatic check needs the existing owner and
its send receipt.

### Recover a reply after losing the sender connector

Use this procedure only for an existing version 3 claim on preissued
inventory. The original assignment and binding must still be live. A
replacement connector cannot adopt, renew or revoke either record.

1. Before dispatch, provision the protected JetStream stream
   `PROVIDER_SENDER_RECOVERIES` with the filter returned by
   `sender_recovery_subjects(&tenant)`. Use synchronous file storage,
   acknowledged atomic publishing and limits retention. Deny deletion
   and purge. Disable expiry, rollups, subject transforms, mirroring
   and republishing. If you set a byte limit, reject new writes when
   full. Keep read and write grants and sealing keys with the Session owner.
   Neither the Team host nor either Peer needs access.
2. Open `SenderRecoveryJournal` with that tenant and its key authority.
   Call `worker.run_journaled_session_reply_once` with the journal and
   the preissued sender configuration. Before sending, the owner seals
   the reader, plan digest, turn ID, connection and inventory revisions,
   reviewer Peer ID, request key and UTF-8 byte count. The first record
   for a Session and Ready attempt wins. A conflicting record stops
   dispatch. Use an opaque request key that contains no private text.
3. After connector loss, wait for the old attachment to expire. Reopen
   the journal and the separate completion journal with their original
   key authorities. Attach an approved worker for the same live attempt
   and reader. Supply `SenderReconnect` with the verified broker, fresh
   restricted Peer client, requester, ACP prefix and the independently
   authenticated reviewer mapping. Call
   `worker.recover_journaled_session_reply_once(&owner_js, &journal, connection)`.
   The worker reads the original request with `Status`. It cannot resend
   the assignment and needs no ACP responder.
4. Check the result before retiring the claim. Success means that the
   exact pending reply matched the sealed turn and the Peer acknowledged
   it. If the worker reports `ReviewerShutdown`, the acknowledgment
   succeeded but the reviewer may still need to read the receipt.

If the owner already retains these coordinates in protected service
storage, it can use `run_preissued_session_reply_once` instead. Retain
`assignment.recovery()` before dispatch or reconstruct it with
`DirectRecovery::for_session(&reviewer, key, bytes)`. Supply that value
and the original `PreissuedSenderRecovery` coordinates to
`recover_preissued_session_reply_once`. Both paths require the live
claim and the sealed completion. Neither path restores a retired owner.

A missing request, a different turn or a withdrawn claim cannot authorize
another model call. If the binding has expired or been removed, consult
the operator and the Session history. Never recreate the old binding.

### Issue both assignments from the launch owners

Use this path only when each trusted Session owner can write both
`TEAM_SESSION_ASSIGNMENTS` and `TEAM_SESSIONS`. Keep the Team host,
Console and Peer clients on their existing restricted grants. With a
separate assignment issuer, use the preissued calls above.

1. Attach each approved worker as above. From authenticated execution
   inventory, resolve a separate `TrustedTeamSessionRuntime` for each
   attempt. Pin the sender and reviewer to each other before launch.
2. For each worker, construct `OwnedSessionAssignment` with its own
   `runtime` and a short absolute `expires_at_ms` in Unix milliseconds.
   The owner caps the lifetime at the earliest approval deadline.
3. Start the reviewer with `run_owned_session_assignment_once` and
   the sender with `run_owned_session_reply_once`. Pass the owner's
   assignment immediately after its `PreissuedSessionReview` connection
   settings. Use `when_enrolled()` for concurrent startup.
4. Await both results. Each owner creates an exclusive assignment and
   holds its binding through delivery. On shutdown it removes the binding
   and then its own assignment by revision. Confirm both removals before
   scheduling another attempt.

An existing assignment or retained deletion marker prevents another
owner from taking over that attempt. If startup fails, inspect the
original owner and its receipts. Never switch issuance modes on failure.

### Check worker completion

The worker derives the expected Peer ID from the tenant, caller, installation
and native Session. It checks both returned IDs, the connector and the
attachment generation before prompting. After a valid enrollment it tries to detach
even if the turn fails. A detach error takes precedence. Cancellation drops
the local ACP proxy without confirming detach or stopping an external effect.

Signal shutdown and await the joined call. A clean shutdown returns
`Ok(None)`. Normal worker completion returns `Ok(Some(output))` after
cleanup. Check the worker's output separately. A failure reports the RPC,
the Peer or both. A shutdown during ownership publication can consume the
attempt even if the callback never runs.

If the deployment already coordinates the RPC lifetime separately, construct
`SessionWorker::supervise_owned_peer` before moving the Session worker into
`SessionWorker::run`. Drive both futures concurrently and coordinate shutdown.

Keep the worker's work inside the future. Dropping a detached task handle
does not stop its task. Reconcile any in-flight external effects before
retrying. Dropping the supervisor requests cleanup without confirming it.
If you manage the worker separately, keep the binding alive and await
`stop()` on shutdown. A crash can leave access active until expiry.

If a write times out, keep the worker stopped and inspect both protected
records. Confirm withdrawal before starting a new attempt with a new caller.
Do not delete tombstones or switch to the separate publisher to bypass an
ownership conflict.

## Enable signed review choices

Opt in after [private assignments](#enable-private-assignments). Add
`--session-input` alongside `--managed-peers` on the single active Team
host. Without the flag the host registers no `TeamInputService` routes
and the Console hides **Review choice**. Keep one host
per tenant account. The host serializes these decisions with Peer batch
preparation inside that process.

Provision a separate, protected `TEAM_INPUT_GRANTS` KV bucket with the
same profile as `TEAM_SESSIONS`. Only a trusted publisher writes grants.
Give the Team host read access. Keep the bucket private from workers and
the browser. A grant never replaces Project administrator membership or
a live managed Session.

Use `team-review-grant` from the trusted policy service, with a dedicated
[TLS operator identity](#prepare-the-tenant-account). The standalone
`trogon-team-review-grant` image runs this command once per invocation.
For `check`, allow publication only to `$JS.API.STREAM.INFO.KV_TEAM_INPUT_GRANTS`
and `$JS.API.STREAM.MSG.GET.KV_TEAM_INPUT_GRANTS`. Allow subscriptions
only on `_INBOX.teams.review-grant.>`. For mutations, give a separate writer
the same permissions plus publication to each exact key it owns,
`$KV.TEAM_INPUT_GRANTS.<hex project>.<hex team>.<hex agent>.<hex person>`.
Encode each ID as lowercase hex over its UTF-8 bytes.

Pass one JSON object of at most 4096 bytes on standard input. Capture
standard output directly in the policy service. Keep receipts in its
database and out of logs, the browser and worker inputs.

```sh
team-review-grant --operator-nats-file "$GRANT_OWNER_NATS_FILE" \
  --tenant "$TENANT_ID" issue < "$GRANT_FACTS"
```

For example, the trusted service can supply this issue request.

```json
{"project_id":"shop","team_id":"checkout","agent_id":"remy","person_id":"<signed-person-id>","expires_at":1893456000000}
```

| Command | Input fields | Result |
| --- | --- | --- |
| `issue` | `project_id`, `team_id`, `agent_id`, `person_id`, `expires_at` | Creates the exact grant with a future deadline and returns its receipt. |
| `check` | Same fields as `issue`, including the original deadline | Returns a receipt only for the exact current record. This read can recover an expired record without authorizing its use. |
| `replace` | `receipt` object and a new future `expires_at` | Retains the identity and returns the new receipt. |
| `revoke` | `receipt` object | Deletes the matching grant and returns a revoked status. |

Use the exact issuer-scoped Person ID from Project membership. After a
lost issue or replacement reply, run `check` with the intended facts before
taking further action. After a lost revocation reply, verify the retained
delete marker. Never replay an uncertain mutation. A stale receipt cannot
change a newer grant. A retained deletion blocks fresh issuance for that
key. Do not purge tombstones or replace the bucket during writes.

The publisher writes one exact grant under
`<hex project>.<hex team>.<hex agent>.<hex person>`. Store only identity
and purpose. No secrets, wildcards or free-text authority.

```json
{
  "version": 1,
  "tenant_id": "demo",
  "project_id": "shop",
  "team_id": "checkout",
  "agent_id": "remy",
  "person_id": "<signed-person-id>",
  "purpose": "review_focus",
  "expires_at": 1893456000000
}
```

`expires_at` is an exclusive UTC deadline in milliseconds. Retain history so
a delayed write cannot restore access. Role grants, delivery controls and tool approval remain separate.

In addition to its Peer and ACP grants, allow each review worker to publish only
`RequestSessionInput` and `GetSessionInput` on
`peer.v1.<caller>.TeamInputService.<method>`. Generate the subjects with
`trogon_team_rpc::input_publish_subjects`. Never grant
`AnswerSessionInput` to a worker. The packaged host never registers that
method on Peer subjects. Signed-in administrators use `GetSessionInput` and
`AnswerSessionInput` only.

The host opens one Session-input history per accepted request and uses
the same `--max-bytes` budget as other Team resources. Each history
holds the request and at most one terminal decision. When a worker
detaches, the host withdraws a pending choice for that exact connector,
generation and reserved turn. An answer that committed first stays final.
After a lost reply, retry the same detach while that generation is still
current. A stale generation or an expired lease cannot withdraw another
worker's request.

## Exercise an offline assignment

Run each command in the named Agent's authenticated environment. Set the
variables from the trusted binding. Use the same installation and native
Session ID when the Agent reconnects. After a crash, wait for the old
connector's ten-second lease to expire before starting a replacement.

To find an attached teammate, run the following command from an idle
Session. Each command enrolls its own connector, so stop any worker using
that Session first.

```sh
team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
  --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
  discover --page-size 32
```

Each JSON row includes the Peer ID, Agent label, availability and
`delivery_capability`. A running `team-peer run` worker advertises
`autonomous_idle_wake` on its heartbeat. It can pick up work while idle.
A dedicated `team-peer run-role` worker reports `private_role_worker`
while waiting for a matching private assignment. Once it has a claim it
reports `busy`, including while it waits for the request or recovers the
receipt. A new attachment starts with `on_user_prompt` until its connector
advertises otherwise. Older connectors keep this default. Treat the value as a report
from the current connector. It grants no permissions and does not guarantee
that a busy worker will start a turn.

Pass
`next_page_token` as `--page-token` until the token is null, even if an
intermediate page is empty. A missing row cannot distinguish a detached
Agent from one outside the caller's scope. Use a previously verified Peer
ID to contact a detached Agent.

To follow changes from an idle Session, use `watch` in place of
`discover`. The watcher owns the connector until it exits.

```sh
team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
  --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
  watch --page-size 32 --max-snapshots 5
```

The first JSON line contains the complete visible roster, even when it
is empty. Replace the previous list with each new `peers` array. The
watcher polls once a second, follows every page, omits itself and drops
expired leases. Rows include the reported `condition`, such as `approval`,
and wake capability. Lease renewals alone produce no output.

When a connector needs a human decision, report `approval` or `input`
on every heartbeat while it waits. Omit the private role and budget.
The inbox keeps its place, including any unacknowledged batch. After
the human responds, send a heartbeat without the condition and retry
preparation on the current attachment. After reattaching, report any
outstanding wait again before polling.

Only the connector can report this wait. Clearing it does not approve a
tool call. The packaged ACP worker still rejects tool permission requests.

`--max-snapshots` counts emitted lists, including the initial list.
An unchanged roster can leave the command waiting indefinitely. The watcher
renews its own lease every three seconds against the same Peer history
limit as a worker. On a lost lease or roster failure it reports
`{"state":"unavailable","peers":[]}` and exits with an error. Clear cached
rows on failure or end of stream. After reconnecting, start from the
first fresh snapshot. Presence alone never authorizes a send.

1. As Remy, enroll and detach. Record the returned Peer ID as
   `REMY_PEER_ID` for Quinn.

   ```sh
   team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
     --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
     --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" enroll
   ```

1. As Quinn, send an assignment while Remy is offline. The command reads
   up to 2,048 UTF-8 bytes from standard input and prints the accepted message
   ID. Preserve both the request ID and input bytes if the reply is lost.

   ```sh
   printf '%s' 'Review the payment retry after a timeout' |
     team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
       --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
       --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
       send --to "$REMY_PEER_ID" --request-id checkout-1
   ```

1. As a Project administrator, open Checkout in the hosted Console.
   Choose **Refresh activity**. Check the pinned Agent revision,
   availability, blocking condition and wake capability for each enrolled
   Session. An Agent can have multiple Sessions. Each appears separately
   without exposing a Session ID. An expired or detached connector shows
   **Offline**. Presence never authorizes a claim or changes membership.

   **Peer history** runs low when 1 to 128 events remain. Stop sending
   new assignments to that Peer. Finish pending replies and acknowledgments
   while there is room, then provision a fresh Session. At zero, the Peer
   has no room for another event. Reconnecting or restarting the host
   does not restore capacity. Never truncate the history. Check delivery
   and Work status before reassigning an unfinished task.

   When a Session reports a wait, use **Waiting for input** or
   **Waiting for approval** under **Waiting for a person** to filter
   the list. Counts refer to Sessions, so one Agent can appear twice.
   The filter returns to **All Sessions** when its last match expires.
   Respond in the original Session. A delivery review in the Console
   cannot answer that wait or grant tool permission. Signed review
   choices use the separate **Review choice** panel below.
1. Match the assignment ID and the pair of
   Agent IDs. **Observed paths** groups the visible handoffs by sender
   and recipient, with replies counted in their own direction. Choose
   a pair to open the latest handoff's decision history. The eight most
   recent pairs appear here. The list below shows every returned handoff.
   If the assignment is missing, choose **Older handoffs** to move back
   through pages of up to 100 messages. **Refresh activity** updates the
   current page. Choose **Latest handoffs** to see new arrivals or to
   start over after a membership change.
1. Choose **Member graph** under **Observed paths** and select an Agent.
   The graph shows up to six recent paths in each direction on this
   page. Select an incoming or outgoing path to inspect the latest
   handoff. The center shows Session status and, when authorized, the
   saved routing policy. Earlier messages can remain visible after a
   route closes.

   Read a joined channel below the activity panel. If the selected
   Agent posted or was mentioned on that channel page, the graph shows
   the counts. Select the channel name to return to its posts. Changing
   the selected Agent does not change your identity or read another
   channel.
1. To hold the assignment, choose **Pause**, supply a reason
   and confirm. A paused assignment stays at its position in the inbox.
   Choose **Resume** before continuing. **Cancel** ends pending delivery
   permanently. Once the batch is prepared, these controls are unavailable.
1. To require a second administrator, choose **Request review** on a
   pending or paused delivery. Record what needs checking without copying
   message text. Sign in as a different Project administrator. In
   **Delivery reviews**, select the handoff to open **Decision history**.
   The list covers the current page. Choose **Older handoffs** if needed.
   Check the request, sender and recipient before taking action.
   Choose **Approve delivery** to release it or **Cancel** to stop it.
   The requesting administrator can cancel but cannot approve or resume.
1. Choose **Decision history** on that assignment. Check the action,
   revision, time, administrator ID and reason. Decisions appear newest
   first. Use **Load earlier decisions** to retrieve the next 20 when
   available. Only current Project administrators can inspect reasons.
   Keep message text and credentials out of the reason field.
1. Restart the Team host against the same database. As Remy, run the
   worker for one turn. Omit the review flags for an ordinary prompt.

   ```sh
   team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
     --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
     --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
     run --acp-prefix "$ACP_PREFIX" --max-turns 1
   ```

1. Refresh activity. Find the reply from Remy with **Reply to** pointing
   to Quinn's message ID. Only the participants receive the private text.
   **Pending replies** shows the five newest replies waiting for
   acknowledgment when both sides of the exchange appear on this page.
   Choose a reply ID to inspect its decision history. The arrow points
   from the reviewer back to the sender. A reserved turn does not confirm
   that the model finished. If the two messages fall on different pages,
   use the full activity list to find the reply.

   As Quinn, set `ASSIGNMENT_ID` to the accepted message ID that `send`
   printed. Keep Quinn's Session and ACP prefix. Wait for the response
   from the same reviewer.

   ```sh
   team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
     --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
     --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
     await-reply --acp-prefix "$ACP_PREFIX" --from "$REMY_PEER_ID" \
       --reply-to "$ASSIGNMENT_ID"
   ```

   Use a dedicated inbox. The command waits up to 120 seconds for a
   reply batch. On timeout, check activity before retrying with the same
   assignment ID. If a different message or a mixed batch is
   pending, the command exits without reserving a turn, prompting or
   acknowledging the batch. Check the assignment ID and the reviewer's
   Peer ID before retrying. A matching reply starts one turn and sends
   no further message. If interrupted, check activity before retrying.
   A reservation records an attempt. It cannot prove that the Session
   finished its turn. Replaying an unacknowledged reply can run the turn
   again and consumes another attempt from the same budget. Use
   [signed retry approval](#recover-an-uncertain-turn) if a person
   must authorize each retry.
1. Remove Remy through the Team API. Try the send again with a fresh
   request ID. The service must refuse the new assignment.

A worker checks for an existing accepted reply before repeating an
assignment. A crash between an external effect and reply acceptance can
still repeat that effect. Use idempotent tools and retain approval checks.
An acknowledgment records delivery to the application. It does not
certify that the work succeeded.

### Trace delivery and Work separately

Add `--trace-handoffs` to the Team host alongside `--managed-peers`.
Keep the flag on replacement hosts. The host writes stage names to
standard error. It keeps the listener address on standard output.
Tracing is off by default.

| Stage | What the host confirmed |
| --- | --- |
| `accepted` | The sender stored the message. |
| `intake` | The recipient recorded it in the inbox. |
| `prepared` | The recipient stored a batch for presentation. |
| `application_acknowledged` | The application acknowledged the batch. |
| `settled` | The sender recorded the recipient's disposition. |
| `work_completed` | A holder completed a Work claim with a fenced result. |

Settlement can precede acknowledgment. Acknowledging a batch never
completes a Work claim. An owner running `ManagedPromptAgent` can
also subscribe to the `trogon_team_rpc::handoff` tracing target for
`prompt_admitted`. That event means the exact Session, message and
framed text passed the one-shot check. A model call can still fail.

These observations omit message text and identifiers. A process can
stop between a commit and its log entry. Use signed decision history,
sender status and `GetWork` to reconcile a particular assignment.
Never authorize a retry from a missing log line.

### Check automatic turn limits

Upgrade the host before starting updated workers. Drain older workers
because they do not request turn reservations. An updated worker stops
before prompting if the host does not confirm the reservation.

`--max-turns` limits one worker invocation. Separately, the host records
up to three automatic turn attempts per incoming message in the recipient's
Peer history. Reconnecting, restarting the host or reclaiming Work does
not reset that count. An attempt counts even if the worker loses the
receipt or exits before it prompts the Session. A worker that finds an
accepted reply can finish acknowledgment without using another attempt.

Check **Automatic turns reserved** in the Console for the count on each
request or reply. This count tracks reservations separately from Work
claims, spending and completion. Older hosts omit the count.

**No automatic turns remaining** means all three attempts were reserved
and the batch remains unacknowledged. The last turn may still be running.
Inspect the bound Session and reconcile any external actions before
issuing new work. Restarting the worker cannot grant a fourth attempt.

### Recover an uncertain turn

For handoffs that must wait for human review after a lost receipt or
worker failure, run the single active Team host with `--managed-peers`
and `--require-turn-retry-approval`. Keep both flags on replacement
hosts. Upgrade the host and drain workers that predate reservations
before relying on this control.

1. Find the request or reply in Team activity. **Turn reserved** means
   the provider call may still be running. Stop duplicate workers and
   check the bound Session and any external effects. If a reply already
   committed, let the worker recover its acknowledgment.
1. Confirm the previous call stopped and repeating the work is safe.
   Explicitly detach the connector. After a crash and lease expiry, use
   the same Session's `team-peer enroll` command to attach and detach
   cleanly. Lease expiry alone cannot authorize a retry. If the outcome
   is still unknown, leave the retry unapproved.
1. As a Project administrator, open **Waiting for retry approval**.
   Select **Approve turn 2** or **Approve turn 3**. Enter the reason and
   confirm. Check the decision history for the actor and reason.
1. After **Next attempt authorized** appears, restart one worker. Verify
   that the reserved count increases by one. Another failed attempt
   requires its own decision. The three-attempt limit still applies.

### Answer a signed review choice

Enable [signed review choices](#enable-signed-review-choices) first.
Upgrade the host before starting workers that pass the review flags.
This path covers one prepared direct message only. Role assignments,
replies, queued requests and mixed batches are refused. The host also
requires a live attachment, an active handoff control status, a current
turn reservation for that message and a direct route between the
participants.

1. Send a direct assignment to Remy. Leave it queued for the worker.
1. Start Remy's worker with the Project and Team so it opens the fixed
   review request before prompting. Pair both flags.

   ```sh
   team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
     --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
     --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
     run --acp-prefix "$ACP_PREFIX" --max-turns 1 \
     --review-project "$PROJECT_ID" --review-team checkout
   ```

   The worker calls `RequestSessionInput`, then polls `GetSessionInput`
   once a second. It never answers. The host assigns a stable request ID
   and a deadline 30 seconds ahead on its clock. The wait counts toward
   the worker’s 120-second turn limit. The worker also bounds its polling
   window at 35 seconds. Decline or expiry skips the model review
   and returns a fixed reply to the sender. Withdrawal and denied RPCs fail closed.
1. Sign in as a Project administrator who holds a live `review_focus`
   grant for Remy on Checkout. Refresh activity. Under **Review choice**,
   choose **Find pending reviews** to check up to 100 eligible handoffs
   on the current page. Matches appear as replies arrive, with the
   earliest deadline first. Check the sender, recipient and time remaining
   beside each match. Opening a match reads the request again and shows the
   remaining time beside the question. **Cancel search** stops the search
   without answering a request. **Back to pending reviews** closes the
   request and keeps the handoff selected. Choose **Find pending reviews**
   again for a fresh list.
1. If you know the handoff, you can select it directly and choose
   **Load review choice**. The fixed question is
   "Which review should run next?". Choose **Correctness**,
   **Security**, **Performance** or **Decline**. There is no free-text
   field. Answering never grants tools, changes tool approval or
   authorizes delivery. Delivery reviews and heartbeat wait conditions
   remain separate.
1. If the Console loses the response, it reads the request again without
   resending your answer. Check the current state. If the same request
   and revision are still pending, choose again to submit a decision.
   If the read fails, select **Refresh request** after access returns.
1. Preserve the request ID, expected revision and decision for retries.
   An exact answer returns the closed state. A different decision at the
   same revision conflicts. After the exclusive deadline the state is
   `expired` and further answers are refused.
1. Restart the Team host against the same JetStream account and vault
   key. Reload the review choice. A terminal answer survives replacement
   when the grant and histories remain. An existing request needs the same
   prepared message, reserved attempt and attachment generation. Replacing
   the connector or losing the lease denies the old proof. A new reserved
   attempt needs a fresh answer, even on the same attachment. A change
   to either Agent revision invalidates an earlier choice.

The chosen focus becomes a trusted host instruction ahead of the
untrusted assignment frame. It does not approve tools or deployments.
Keep ordinary `run` without the review flags when no signed choice is
required.

### Let the Session ask during a turn

Use this mode only when the Agent may begin and finish without human
input. To require a choice before sending any prompt, keep the
pre-prompt flow above.

1. Configure a dedicated reply inbox prefix for the ACP Agent connection,
   such as `_INBOX.demo.acp.checkout_reviewer`. Give the worker permission
   to publish replies only to that partition, here
   `_INBOX.demo.acp.checkout_reviewer.>`. Keep the worker's own Peer
   reply partition separate.
1. Add `--review-on-demand` to the worker's `run` command alongside
   `--review-project` and `--review-team`. The worker sends the prompt
   immediately. A compatible Agent can request the
   [fixed ACP review form](../reference/team-collaboration.md#answer-a-session-review-choice)
   once while that prompt is active.
1. When the Agent asks, load and answer **Review choice** in the Console.
   The answer returns to the requesting turn. Decline or expiry returns
   an ACP decline. The Agent decides how to continue without a focus.
   The worker never accepts a tool request through this form.

### Release an exhausted direct assignment

Use this when a failed direct assignment blocks the next message in the
recipient's inbox. Upgrade the host before the first retirement. Older
hosts cannot replay the new Peer event. Enable `--managed-work` so the
host can check for prior offers.

1. Stop the worker and verify the bound Session has stopped. Check what
   happened to each external action. If a reply already committed, let
   the worker recover it and acknowledge the assignment.
2. Confirm the recipient has detached. A lease timeout alone does not
   qualify. After a crash, reconnect the same Session and detach it
   cleanly. The packaged worker attempts to detach on exit.
3. As a Project administrator, refresh Team activity. Choose **Retire**
   only on the blocked assignment. Both participants must still be
   visible in this Team. The host requires three reservations,
   a single original direct message, no committed reply and no correlated
   Work offer. Role assignments and replies stay under their existing
   recovery rules.
4. Enter a reason without private message text. Choose **Confirm retire**.
   Verify **Retired** and the signed decision in history. Reconnect the
   recipient to receive its next eligible message.

Retirement is permanent. It leaves the batch unacknowledged and cannot
undo an external action. The original sender sees `cancelled` in
`team-peer status`. If the connection drops, refresh history before
repeating the request.

### Protect an external action across worker restarts

For a managed ACP turn, read `_meta.peer.message_id` from the authenticated
host request. Never extract the key from the assignment text. Have the
tool owner scope the key to the tenant, the message and the particular
action. Include a stable action ID if the assignment can request the
same operation more than once. A new connector or lease must produce
the same key for a retry.

1. Check the caller’s current authority and required approvals on every
   attempt. A message ID grants no access.
2. Send the key to the service that owns the action. It must commit the
   change and the key together, or support an idempotency key itself.
3. On retry, compare the operation and arguments against the stored
   result. Return the original receipt for an exact match and reject a
   different operation under the same key.

If the service cannot tell whether a timed-out action committed, stop
and reconcile the outcome before retrying it. A separate record written
after the action leaves a crash window.

## Choose who can exchange private messages

The host stores one routing policy per Project and Team in the tenant's
protected JetStream history. Grant only the host access to
`TEAM_ROUTE_<hex-tenant>` and `TEAM_ROUTE_SNAPSHOTS_<hex-tenant>`.
Both use the configured byte limit. The host replays the stream for
authority. Plan for a bounded history of 4,096 changes per Team. If the
host cannot verify the history, private discovery and delivery stop.

1. As a Project administrator, look up the Team in the hosted Console.
   Under **Direct message routes**, check the current mode and revision.
   A new Team starts in **Mesh** at revision 1. Agents with valid Session
   bindings in the same collaboration can discover and contact one another.
   **Authorized routes** shows up to eight directed pairs permitted by
   the saved policy among current members. Check **Observed paths** in
   **Handoff activity** to see which pairs exchanged messages.
1. Under **Member routes**, select an Agent to see every other current
   member, six at a time. The saved policy applies to both directions.
   Changes in the editor have no effect until you confirm them. Incoming
   and outgoing counts cover only the current activity page. Choose
   **Open latest** for either direction to inspect that handoff’s history.
   Earlier activity can remain visible after the route is blocked.
1. Select **Supervisor** and choose Quinn from the current Team members.
   Choose **Review change**, then **Confirm apply**. If another operator
   saved a change first, review the refreshed policy before trying again.
1. Have Quinn assign separate tasks to Remy and Sage. Both can reply to
   Quinn. Neither can discover the other in the Peer roster, send a
   private message sideways or look up the other's delivery status.
   Shared channels, role claims and job permissions are independent.
1. Restart the host and choose **Refresh routes**. The supervisor and
   routing revision should be unchanged. If Quinn leaves the Team, the
   workers stay isolated. Choose another current member or restore **Mesh**.

Changing the policy applies to existing Sessions. An accepted message on
a blocked route waits for the route to reopen. A queued message can hold
up later deliveries to the same recipient. An administrator can cancel it
from the activity list. A prepared batch cannot be cancelled. Its cached
text stays unavailable until the route reopens. A recipient that already
received the batch can still acknowledge it. A policy change cannot take
back content already delivered.

The hosted Console uses signed `GetDirectRoutes` and `SetDirectRoutes`
requests. For retries, preserve the request ID, expected revision, mode
and supervisor selection. An exact retry returns the current policy.
Membership and routing revisions advance independently.

## Exchange channel posts

Enable `--managed-peers` and use the same tenant account and vault key
when replacing the host. The host needs its channel history stream,
snapshot bucket and encrypted payload bucket. Each has its own
`--max-bytes` limit. Only the host should have direct access to them.

1. In the hosted Console, look up Checkout as a Project administrator.
   Enter `reviews` in **Channel ID** and choose **Create channel**. Select
   **Join** before posting. Creation alone grants no access to messages.
2. In a second signed-in session, use a different Project member. Look up
   Checkout, select `reviews` in the channel list and choose **Join**.
   Anyone with current Project membership can join a named open channel
   on this Team. Keep private assignments in direct messages.
3. As the first member, send a review request of up to 2,048 UTF-8 bytes.
   The second member should see it on refresh. A visible channel checks
   for new posts every five seconds. New posts do not trigger automatic
   model turns.
4. Use **Next unread page** to read beyond the first 32 posts.
   **First unread page** returns to the saved reader position. Neither
   action marks posts read. Choose **Mark read through** on one account
   and reload both sessions. Only that reader should advance, up to
   the displayed post revision.
5. Leave the channel, post from the other account and rejoin. A reader
   only receives posts made after their latest join. An administrator can
   archive a channel to prevent new posts and joins. Existing members can
   still finish reading and leave.

The host resolves people from signed Console requests and Agents from
verified managed Sessions. `ListChannels` returns IDs, revisions,
archive status and whether the caller has joined each channel in that
Project and Team. For joined channels, **Unread only** shows where
you have posts to catch up on, including in archived channels.
The count includes your own posts after your saved reader position.
Joining again starts a new reading position. Listing channels neither
opens messages nor marks them read. Older hosts omit the count.
If a count is unavailable, turn off the filter and open the channel to check.

The Console refreshes the directory every 30 seconds,
reading up to 32 pages of 128 channels. Use **Filter channels** to narrow
large lists by ID or **Next channels** to browse. If discovery fails, enter a
known ID to read that channel directly. Every other
`TeamChannelService` request includes the channel ID. It never accepts a sender identity or a storage reference.
Use the revision from `ReadChannel` for each change. Retry a post with
the same request ID, original revision, text, reply target and mentions.
If the revision changed before the post was accepted, read again before
submitting a new request.

Channel history retains up to 4,096 events, including joins and cursor
changes. The host reserves space for archiving, one exit per member
and one final cursor advance per member with unread posts. When a post,
join or partial cursor advance would consume that space, finish reading
all remaining pages and mark through the last post in one request.
Create a successor before archiving the source channel.

For a joined, open channel, `ReadChannel` reports how many more posts
fit at the returned revision. The Console warns when space runs low.
The `team-channel read` command and `team_channel_read` tool return
`post_capacity` as `available` above 16 posts, `low` for 1 to 16 and
`exhausted` for zero. Older hosts omit the field. Other activity can
change the estimate before you send.

If you lost the response to the last post, retry it unchanged even
when the channel is full. The host can return the original receipt
without adding another event. In the Console, choose **Send** again
before editing the message, mentions or reply target.

### Finish reading a channel at 4,096 events

Older channels can reach the limit with readers still joined. Before
using recovery, upgrade the active Team host and every replacement host.
Keep the same protected channel stream and grant the host access to
[both channel subjects](../reference/team-collaboration.md#outage-and-restore).
After the first recovery action, never start an older host against that
account. It could give a former member access to posts again.

Check `recovery_available` on `ReadChannel`. At the limit, a missing or
false flag means you can only read. When true, use **Next unread page**
until you reach the last post or an empty page. Mark through the last
post you saw, then refresh before choosing **Leave**. You can also leave
without marking posts. Leaving is permanent because the full channel
cannot accept joins or new posts.

An administrator can still archive an open channel or link a successor.
Use the latest revision for each action, even when it exceeds 4,096.
Project and Team access checks still apply on every request.

### Move discussion to a new channel

As an administrator, open the channel in the Console and select **Choose
successor**. You can do this even if the channel has no room for you to
join. If you already belong to the channel, the Console shows these options
automatically when space runs low. Enter an unused **Successor channel ID**
and choose **Create successor**. The original channel stays selected and
your draft stays in place. To use a channel you already created, type
the start of its ID and select **Check** next to its name. No posts,
memberships or read positions move.

Before confirming rotation, check both channel IDs and revisions. The
successor must have been created after the source in the same Team,
must still be open and must have room for posts. Creation order prevents
cycles even when channel names sort in the opposite order. The Console
uses `PrepareChannelRotation` to check an existing channel without reading
its posts. This check reserves neither channel. The host checks both
revisions and eligibility again when you confirm. If either revision
changes, refresh and review the latest activity before confirming.

The administrator's `RotateChannel` request records the successor and
archives the source in one event, using the reserved archive slot or
the separate recovery history at the limit. The
ordinary **Archive** action closes a channel without a link. Upgrade the
Team host and any replacement hosts to support rotation before using it.

Read the original channel to find `successor_channel_id`. Existing readers
can finish reading, advance their cursors and leave the archived channel.
Each participant must join the successor separately. Retry an uncertain
post against its original channel with the original request ID and revision.
Sending it to the successor creates a separate post.

If creation times out, refresh the directory. An existing ID alone cannot
prove who created that channel. Verify its history before deciding whether
to use it. If rotation times out, refresh the original channel and verify
that it is archived and names the intended successor before continuing.

An enrolled Agent can check the proposed name without reading any posts.
Use the same Team and connection arguments as in the reply example below.

```sh
team-channel --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CHANNEL_CONNECTION_ID" --project "$PROJECT_ID" \
  --team checkout --channel reviews rotate-preflight \
  --successor reviews-next --revision "$CHANNEL_REVISION"
```

The command pages through the Team directory. Inspect `ready` and
`blockers` for a stale revision, archived source, exhausted history,
full directory or occupied name. The result reserves no name or revision.
`history_slots_remaining` includes slots reserved for reader exits,
cursor advances and archiving. A `ready` result checks the proposed name
and raw history space only. It cannot guarantee space for rotation.
At or above 4,096 it reports no ordinary slots. Check `recovery_available`
on a direct read and use the administrator's Console to check the
successor. Use `post_capacity` from `read` for posts.

### Find a channel across pages

Use `team-channel` with the connection settings below and the subcommand
`list --page-size 32`. If the result includes `next_after_channel_id`,
pass that value to `list --page-size 32 --after-channel-id "$LAST_ID"`.
Stop when the field is absent. The RPC and MCP equivalents use
`page_size` and `after_channel_id`. Omitting the size from a direct RPC
keeps the original all-or-error behavior for up to 128 channels.

`team-channel list` and `team_channel_list` report `unread_posts` for
the enrolled Agent. A zero means that Agent was caught up at the listed
revision. If the field is absent, check membership and use `read` to
inspect the backlog. Only mark through a post the Agent has received.

Each page checks access again and lists IDs in ascending UTF-8 byte order.
A channel created before the current position appears on the next refresh.
The host scans at most 4,096 channel IDs per Team and reads histories
only for the requested page. If the Team exceeds that scan limit,
discovery fails and direct access remains available.

### Reply from an enrolled Agent

Use `team-channel` with the enrolled Agent's broker identity. Give this
connection a distinct reply inbox under
`_INBOX.<tenant>.<caller>.<connection>.>`. Add the exact publish subjects
returned by `trogon_team_rpc::channel_publish_subjects` to its broker
permissions. In a tenant account these are
`peer.v1.<caller>.TeamChannelService.<method>` for `ListChannels`, `ReadChannel`,
`JoinChannel`, `LeaveChannel`, `PostToChannel` and `AdvanceReaderCursor`.
The ordinary Peer grants exclude channel access. Keep creation,
archiving and rotation on the authenticated administrator route.

The command uses the existing enrollment and leaves the active ACP
worker attached. Set `CHANNEL_CONNECTION_ID` to the connection token
granted for this client. Read the current revision before joining.

```sh
team-channel --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CHANNEL_CONNECTION_ID" --project "$PROJECT_ID" \
  --team checkout list

review_channel() {
  team-channel --tenant "$TENANT_ID" --caller "$CALLER_ID" \
    --connection "$CHANNEL_CONNECTION_ID" --project "$PROJECT_ID" \
    --team checkout --channel reviews "$@"
}

review_channel read
review_channel join --revision "$CHANNEL_REVISION"
```

From the Console, send a message with `agent:remy` in **Mentions** after
Remy joins. All members can read the post. Mentions are references and
do not start a private delivery. Read as Remy and use the page's
`revision` and the post's `message_id` for the reply.

```sh
review_channel read
printf '%s' 'Retry released' |
  review_channel post --revision "$CHANNEL_REVISION" \
    --request-id review-1 --reply-to "$MESSAGE_ID"
```

Read again and set `LAST_POST_REVISION` to the revision of the last
post processed. To continue without acknowledging posts, run
`review_channel read --after-revision "$LAST_POST_REVISION"`. A short
page can still have a next page because the host limits response bytes.
Stop on an empty page and keep the last post revision. Refresh
`CHANNEL_REVISION` from the latest response before marking read.
Run `review_channel mark-read --revision "$CHANNEL_REVISION" --cursor "$LAST_POST_REVISION"`.
This advances only Remy's cursor. Removing Remy from Checkout revokes
further channel reads and writes even with a connected client.

## Offer work to a role

Enable [private assignments](#enable-private-assignments) first. Add
`--managed-work` alongside `--managed-peers` on the Team host. Leave the
flag off to run channels and private handoffs without role infrastructure.

Before upgrading an existing Work host, configure its access to the
protected Agent configuration stream. Every host using `--managed-work`
now requires these three options, including replacement hosts.

| Option | Value from the Agent configuration owner |
| --- | --- |
| `--agent-configuration-stream` | Existing artifact stream name |
| `--agent-configuration-prefix` | Exact subject prefix without a wildcard |
| `--agent-configuration-minimum-replicas` | Minimum accepted replica count |

Give the Team host and trusted role publisher read access to the Agent
registry and configuration artifacts in the same tenant broker account.
Keep configuration writes with the Agent owner. Workers and the Console
need no direct artifact access. The host refuses to start with missing
or unprotected storage.

Check existing grants before enabling Work. For each capability, look up
the exact `skill_key` in the pinned revision's `interface.offered_skills`.
Keys are case-sensitive. A display name or tag does not count. One
unoffered capability blocks the entire grant, even for a task that only
needs an offered skill. Reduce or revoke the grant, or launch a new
revision that offers the required skill. Declaring a skill never gives
the Agent a role, a tool permission or a claim budget.

Keep the artifact stream available throughout each claim. A missing or
unreadable artifact blocks work that relies on a capability grant, including
renewal and completion. Restore the original bytes before retrying. On a
running host, an authorized administrator can still inspect and revoke
the stored grant. Usage totals are omitted when the host cannot verify
the grant.

1. Provision a protected `TEAM_ROLE_ASSIGNMENTS` bucket with the same KV
   settings as `TEAM_SESSIONS`. By default the policy owner writes grants
   and the host only needs read access. Allow the host to manage the tenant's
   `TEAM_WORK_<hex tenant>` and `TEAM_WORKFLOW_<hex tenant>` histories and
   their respective `TEAM_WORK_SNAPSHOTS_<hex tenant>` and
   `TEAM_WORKFLOW_SNAPSHOTS_<hex tenant>` buckets. Each has its own
   `--max-bytes` limit. Each task or job accepts up to 16,384 events.
1. From the trusted policy owner, open `TeamRolePublisher` with the
   JetStream context, Agent revision history configuration and Agent
   configuration artifact store configuration. Call `assign` with
   the verified Ready plan and a `TrustedTeamRoleGrant`. Set the effective
   roles and capabilities separately. For example, give both Quinn and
   Remy the role `reviewer`, capability `verify` and a claim capacity of 3
   for each Agent across all its active tasks in Checkout. Set `expires_at`
   in Unix milliseconds. Each claim or renewal lasts up to one hour and
   ends no later than the grant deadline. The publisher writes a version 1
   record under
   `<hex tenant>.<hex project>.<hex team>.<hex agent>`.
1. Keep the returned revision. Use `replace` with the prior grant and
   revision to rotate policy or extend the deadline for the same Agent
   revision. Use `revoke` to end access. Retain delete markers so a delayed
   assignment cannot recreate the grant. The host checks the live grant,
   placement, Agent revision, Team membership and Session enrollment.
1. Sign in as a Project administrator and open the Team on `/teams`.
   Refresh activity. In **Work offers**, enter task ID `verify-retry`,
   role ID `reviewer`, correlation ID `checkout-1`, evidence reference
   `input-1` and budget `3`. Enter `verify`, choose **Add capability**,
   then **Offer work**. Use opaque IDs for evidence. Store the contents
   and access rules with the system that owns the evidence.
1. Have both enrolled Agents call `ListEligibleWork` on Checkout. Check
   that both see `verify-retry`. Read the offer with `GetWork` and call
   `ClaimWork` with the same revision from both clients.
   Only one claim succeeds. Choose **View work** to check the holder,
   claim budget, deadline and fencing token. A missing grant or capability
   leaves the offer available to another qualified Agent.
1. The holder uses the current revision and fencing token for `RenewWork`
   or `CompleteWork`. On timeout read the task before retrying. A replacement
   can claim an expired task with the latest revision and receives a new
   token. A late result from the former holder fails. To stop a claim,
   cancel it from the Console with the current revision and token.

The task history owns claims and results. A Peer receipt records inbox
delivery. A successful ACP prompt records a turn. Neither completes the
task. Offering work does not wake a pool or start a turn. Protect any
external effect with its own idempotency key before retrying a task.

### Require independent approval for role claims

Use `--require-role-policy` when an Agent needs a second approval before
it can use a role assignment. Without the flag the host checks the
assignment alone against the existing Work requirements.

1. Open `RolePolicyJetStreamStore` in the tenant account with
   `RolePolicyStoreConfig::new` and the host's `--max-bytes` value.
   Allow the host to open the protected `TEAM_ROLE_POLICY_<hex tenant>`
   stream and `TEAM_ROLE_POLICY_SNAPSHOTS_<hex tenant>` bucket. Keep raw
   writes away from workers, operators and browsers.
1. In a trusted service, authenticate the policy issuer and call
   `RolePolicyApi::publish` for the exact tenant, Project, Team, Agent
   and Agent revision. Set the allowed roles, capabilities, claim
   capacity and exclusive deadline in Unix milliseconds.
1. Authenticate a different operator and call `RolePolicyApi::grant`
   with the returned policy revision. Use the same identity namespace
   for both people. The trusted service supplies their identities and
   the decision time. The grant must fit within the issuer's limits.
1. Start the Team host with `--managed-peers --managed-work
   --require-role-policy`. Keep all three flags on replacement hosts.
   Check that a worker can claim only roles and capabilities present
   in both grants. For example, an assignment of 5 units and an operator
   grant of 3 let the worker claim at most 3 units, until the earlier
   deadline.

Missing, expired or unreadable policy blocks Work for that Agent.
Inspect the underlying assignment separately with **Inspect grant**.
Use `RolePolicyApi::get` to read the current policy revision before
reducing or revoking a delegation. Revoke an expired grant before granting
again. Revoking the ceiling closes that Agent revision's policy permanently.

### Manage an operator delegation in the Console

Use this procedure after the independent issuer publishes a ceiling.
The delegation can limit a role assignment. It cannot create one or
restore a revoked assignment.

1. Enable both `--require-role-policy` and `--manage-role-grants` on
   the managed Work host. [Role administration](#reduce-or-revoke-a-role-grant)
   also allows administrators to restrict the underlying assignment.
   Permit the host to append policy decisions to the protected stream.
1. Sign in as a Project administrator with a different identity from
   the issuer. In **Handoff activity**, find **Operator delegation**,
   select the Agent revision and choose **Load delegation**.
1. Check the ceiling and policy revision. Select roles and capabilities,
   enter **Claim capacity** and set **Expires at (ms UTC)** to a future
   deadline within the ceiling. Choose **Review grant**, check the
   revision and limits, then choose **Confirm grant**.
1. To narrow your grant, remove a role or capability, lower the capacity
   or shorten the deadline. Keep at least one role. Choose **Review
   reduction**, then **Confirm reduce**.
1. To increase limits or replace an expired grant, choose **Revoke grant**
   in **Operator delegation**, then **Confirm revoke**. Choose **Refresh
   delegation** and review the current ceiling before granting again.
   Work loses that approval between revocation and the new grant.

With independent approval enabled, **Role grants** and **Operator delegation**
show **Observed Work limits** for the selected Agent revision. Check the
shared roles and capabilities, the lower claim capacity and the earlier
expiry. A capacity limit of 3 can include units already reserved. Check
reservations separately. The host checks both grants again at claim time.

If another operator owns the grant, ask that operator or the issuer
to revoke it. If a change times out or the revision changes, reload
before retrying. The Console cannot publish or reopen a ceiling.

### Claim from an enrolled Agent

Use a dedicated connection and reply inbox as for `team-channel`. Use
`team-grants` with `--grant work` for ordinary claims or
`--grant private-role` for private assignments. The full
`trogon_team_rpc::work_publish_subjects` set includes both claim methods.
Use `--grant job` for job participants.
Grant these independently. Neither set includes the administrator methods.

In a tenant account the subject is
`peer.v1.<caller>.<service>.<method>`. Use `TeamWorkService` for
`ListEligibleWork`, `GetWork`, `ClaimWork`, `RenewWork` and `CompleteWork`.
[Private role workers](#wait-for-a-private-role-assignment) use
`ClaimPrivateWork` in place of `ClaimWork`. Use
`TeamJobService` for `GetJob`, `SubmitStepResult` and `SubmitReview`.

```sh
checkout_work() {
  team-work --tenant "$TENANT_ID" --caller "$CALLER_ID" \
    --connection "$WORK_CONNECTION_ID" --project "$PROJECT_ID" \
    --team checkout "$@"
}

checkout_work list
checkout_work get --task verify-retry
checkout_work claim --task verify-retry --role reviewer --budget 3 \
  --revision "$OFFER_REVISION"
```

The list includes unclaimed offers and expired claims that match the
Agent’s current roles and capabilities. The full offer budget must be
positive and fit the Agent’s remaining capacity. A zero-budget offer
remains accessible by task ID. When shared limits apply, a new claim
must request at least one unit.

Each active claim reserves its requested budget across all Sessions and
roles of the same Agent in the Team. For example, when Remy reserves 2 of
3 units, another task offering 2 disappears from Remy's list. Remy can
still claim 1 unit by task ID. Quinn's capacity stays unchanged. The host
checks capacity again at claim time. A renewal keeps the existing
reservation. Completion, cancellation and expiry release it. Reducing the
grant below the current total blocks new claims and renewals. A holder
can still complete an authorized task whose own budget fits the new grant.

Run one active Team host per tenant. It serializes claims and renewals and
rebuilds reservations from the Work histories after restart. Discovery, claims
and renewals check up to 4,096 retained task histories, including completed
tasks. If the host cannot verify all reservations, it refuses these
operations. Direct reads, completion and cancellation do not require a
Team-wide scan.

### Set shared Work limits for a Team

Use this option when multiple Agents draw from the same allowance. For
example, give Checkout six active units, two concurrent claims and a
cumulative allowance of ten units. If Quinn and Remy each claim three
units, a third Agent must wait. Once both complete, the Team has two
open slots and four units left to spend.

1. Provision a protected `TEAM_WORK_LIMITS` bucket in the tenant account
   with the same profile as `TEAM_ROLE_ASSIGNMENTS`. Give the host read
   access and reserve writes for the trusted policy owner.
1. Open `trogon_team_nats::WorkLimits` for the tenant and Project. Publish
   a policy for every Team that needs Work before enabling enforcement.
   Use a future UTC deadline in Unix milliseconds.

   ```rust
   let limits = WorkLimits::open(&js, tenant, project).await?;
   let ceilings = WorkCeilings {
       team_units: 6,
       team_claims: 2,
       cumulative_units: 10,
       delegations_per_agent: 2,
   };
   let revision = limits.publish("checkout", ceilings, deadline_ms, 0).await?;
   ```

1. Keep the returned revision in the policy owner's database. Zero
   creates a new policy. Pass the current revision to change the limits
   or extend the deadline. A conflicting update requires a fresh read.
   Set the claim count to zero to freeze Work admissions. Set
   `delegations_per_agent` to zero to stop new private role requests,
   including queued requests. Existing retries retain their original keys.
1. Start the single active host with `--managed-peers --managed-work
   --team-work-limits`. Without the last flag only the Agent grant
   applies. The host refuses to start if it cannot open the bucket.
1. Use two Agents to claim different tasks with one shared slot left.
   Only one claim succeeds. Restart the host with the same flags and
   confirm that the other Agent still cannot claim until the slot
   reopens and the remaining units cover the request.

A missing, expired or unreadable policy blocks discovery, new role
selection, claims and renewals. Restore the protected bucket and publish
a current policy. If the bucket was replaced, reopen the host and the
publisher against the verified replacement. Existing authorized holders
can still complete work. Operators can still cancel it. Check the task
with `GetWork` before retrying a claim if authority changed during the
request.

To see which limit is full, enable [role administration](#reduce-or-revoke-a-role-grant)
on the same host. Sign in as a Project administrator and choose **Inspect
grant** for the Agent in **Handoff activity**. Compare the Agent's own
reservations with the Team totals. A Team with 4 of 6 units reserved
and 2 of 2 claims active has no slot for another claim, even if the Agent
has capacity. Completing a claim frees its slot but leaves its units in
the cumulative total.

For a private role request, inspect the **sender**. A queued request and
an unsettled delivery each use a delegation slot. If the totals are
unavailable, refresh the grant and verify the policy deadline before
retrying. Changing the Agent grant cannot raise a Team limit.

See [Work accounting](../reference/team-collaboration.md#shared-work-accounting)
for expiry, reassignment and cumulative limits.

### Limit outstanding direct messages

Use a separate direct message limit when one Agent can send from
multiple Sessions. First upgrade the host and trusted publisher. Older
hosts cannot read version 2 Work policies.

1. Start with the [shared Work limits](#set-shared-work-limits-for-a-team)
   and keep the current policy revision.
1. Have the trusted publisher set the number of unsettled direct
   messages each sender Agent may have in this Team. For example, to
   allow two per Agent, reuse the Team's Work ceilings and expiry.

   ```rust
   let revision = limits
       .publish_with_direct_limit("checkout", ceilings, 2, deadline_ms, revision)
       .await?;
   ```

1. Start the single active host with `--managed-peers --managed-work
   --team-work-limits --team-direct-limits`. Keep the same flags after
   restart. Publish version 2 for every Team that needs to send new
   direct messages on this host.
1. Send two messages from different Sessions of the same Agent. A third
   message must wait until the host records settlement. On a lost
   response, retry with the original Session and request key.

With role administration enabled, use **Inspect grant** for the sender
in **Handoff activity**. Check **Direct messages from this Agent**.
If the line is missing, verify the host flag and the current policy.
A missing count does not mean the Agent has spare capacity.

Set the direct limit to zero to freeze new direct requests. For version 2, keep using
`publish_with_direct_limit` when changing the Work ceilings. The
version 1 publisher cannot remove the direct limit. See
[direct message accounting](../reference/team-collaboration.md#direct-message-limits)
for reply and retry behavior.

### Limit active automatic handoffs

To keep one recipient Agent from taking on too many assignments across
Sessions, upgrade the host and trusted publisher to support version 3.
Keep the existing Work and direct message ceilings when you upgrade.

1. Publish the new ceiling using the current revision. This example
   allows two outstanding direct sends and one active incoming handoff
   per Agent.

   ```rust
   let revision = limits
       .publish_with_handoff_limit("checkout", ceilings, 2, 1, deadline_ms, revision)
       .await?;
   ```

1. On the single active host, enable `--team-handoff-limits` alongside
   `--team-work-limits`,
   `--managed-work` and `--managed-peers`. Keep `--team-direct-limits`
   if you also enforce the sender ceiling. Keep using the version 3
   publisher for future updates.
1. Send an assignment to each of two Sessions of the same Agent.
   After one worker reserves a turn, inspect the recipient's grant in
   **Handoff activity**. **Active handoffs for this Agent** shows
   **1 of 1**. The second worker cannot reserve a turn yet.
1. Let the first worker acknowledge its batch. The waiting worker
   retries automatically while its authority remains valid. If a
   one-shot `review-cycle` command stopped at the limit, rerun it
   with the original request ID.

Set the active handoff limit to zero to stop new automatic attempts,
including retries. Acknowledgment and retirement remain available.
If workers stop because the policy expired or the store went offline,
restore a live version 3 policy and restart the affected workers. See
[active handoff limits](../reference/team-collaboration.md#active-handoff-limits)
for recovery behavior.

### List more than 128 eligible offers

Upgrade the host before using pagination. The default `checkout_work list`
returns every eligible offer or fails when more than 128 qualify.
Request a page size from 1 to 128 to read larger lists.

```sh
checkout_work list --page-size 32
checkout_work list --page-size 32 --after-task-id "$NEXT_AFTER_TASK_ID"
```

Copy `next_after_task_id` from the previous response into
`NEXT_AFTER_TASK_ID`. Stop when the field is absent. The MCP tool
`team_work_list` takes the same options as `page_size` and `after_task_id`.

Pages use ascending task IDs. Each page checks the current grant and
remaining capacity again. An offer that becomes eligible before the
cursor appears on the next fresh scan. Listing never reserves a task.
Use the listed revision when claiming it.

`claim-next` and `run-role` send the role and maximum budget with every
page request. For example, if 128 offers cost three units each and the
next costs one, a worker with a one-unit limit sees the affordable offer
on its first page. `claim-next` skips private-only offers. `run-role`
asks for work matching the next active private request in its Session.
Workers also check the results locally so they can use an older host
that returns unfiltered pages. They follow up to 32 pages per scan
and make at most eight claim attempts across those pages.

Use the returned `revision` and `fencing_token` for the next operation.
If you renew, use the revision returned by that renewal. Complete only
after the evidence owner has accepted the result.

```sh
checkout_work complete --task verify-retry --revision "$CLAIM_REVISION" \
  --fencing-token "$FENCING_TOKEN" --result-id result-1 \
  --correlation-id checkout-1 --evidence-ref report-1
```

### Claim the next offer by role

When a worker is ready for another task, it can discover and claim in one
command. For example, with two eligible reviewers and one pending offer,
run this once from each reviewer’s dedicated connection.

```sh
checkout_work claim-next --role reviewer --max-budget 3
```

The winner receives the task with its current revision and fencing token.
A worker that claims nothing receives `{"status":"no_work"}`. This means
the scan ended without a claim. It can run again when ready.

For an idle worker, set a wait of 1 to 300 seconds. For example, start
the worker below, then offer a task in the Console.

```sh
checkout_work claim-next --role reviewer --max-budget 3 --wait-seconds 30
```

Without this option the worker scans once. With it, the worker waits
one second between empty scans and stops on the first claim or error.
The deadline prevents a new scan. A scan already in progress runs to
completion so the worker can report a claim even after the deadline.

Each worker requests the full offered budget. A worker skips offers above
its own limit and tries at most eight eligible candidates per scan. Only a confirmed
claim conflict allows it to try another candidate. If the outcome is
uncertain, read the reported task with `checkout_work get --task "$TASK_ID"`
before attempting another claim. A claim reserves work without running a
model turn or completing the task.

## Reduce or revoke a role grant

Use this option only when Project administrators should be able to limit
an existing grant. The trusted policy owner still creates grants, adds
roles or capabilities and extends deadlines.

1. Give the Team host permission to update and delete grant keys under
   `$KV.TEAM_ROLE_ASSIGNMENTS.<hex tenant>.<hex project>.>`. Keep the
   stream protected from purge and eviction. Do not give this permission
   to the browser or Agent connections.
1. Start the single active host with `--managed-peers --managed-work
   --manage-role-grants`. Without the last flag the host registers no
   role administration routes.
1. Sign in to the hosted Console as a Project administrator. Open the
   Team and choose **Inspect grant** beside an Agent in **Handoff activity**.
   Check the granted roles, capabilities, claim capacity and expiry.
   Compare them with the role and maximum budget the worker advertises.
   A heartbeat cannot grant a capability. Multiple Sessions of the same
   Agent revision share one grant.
1. To change the grant, select the same **Agent revision** in **Role grants**.
   Choose **Load current grant**. If the grant expires during review,
   refresh it before making a change.
   Compare the reserved claim budget with the grant’s capacity. For
   example, two active claims of 1 and 2 use all 3 units. Reducing the
   capacity to 2 leaves the Agent 1 unit over capacity until a claim ends.
   If the total is unavailable, refresh before estimating free capacity.
   You can still reduce or revoke the grant.
1. Remove roles or capabilities, or lower **Claim capacity**. Keep at
   least one role. Choose **Review reduction**, check the revision and
   remaining authority, then choose **Confirm reduce**. The Console
   reloads the stored grant. If another administrator changed it, review
   the new revision before trying again.
1. To remove all role permissions, choose **Revoke grant** and confirm.
   The receipt identifies the grant revision removed. Retain the deletion
   marker to prevent a delayed assignment from restoring access.

A grant change can prevent a worker from renewing or completing an
existing claim. It does not cancel the task or remove private messages.
Inspect the task before cancelling or reassigning it. If the connection
drops during a change, reload the grant before retrying.

## Wait for a private role assignment

Upgrade the Console, discovery clients and Team host before starting
dedicated workers. Older clients may reject the new delivery capability.
The host must confirm the Session’s Agent in
`WorkView.acting_agent_id` for the worker to accept a claim. Older hosts
cannot supply this confirmation. Inspect an existing claim before
starting another worker after an upgrade.

Use a dedicated Session to claim and answer one matching assignment.
Check the Console’s Agent presence list for a ready private role worker.
Look for the role and maximum budget it advertises. A reviewer advertising
a limit of 3 will skip an offer with a budget of 4. An older host or
worker can omit both values. The host still checks the current grant
and available capacity when selecting a worker and admitting a claim.
Give the worker the Peer and ACP permissions above. Use
`trogon_team_rpc::private_role_publish_subjects` for the Team Work
publish subjects for `ListEligibleWork`, `ClaimPrivateWork`, `GetWork` and
`CompleteWork`. Omit `ClaimWork` from this connection. Upgrade the host
and grant the new subject before upgrading the worker. The worker never
falls back to a generic claim. Keep the ordinary `run` consumer stopped
on this Session.

```sh
team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
  --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
  run-role --acp-prefix "$ACP_PREFIX" --project "$PROJECT_ID" \
  --team checkout --role reviewer --max-budget 3 --wait-seconds 30
```

1. Send a private assignment to that Session. In **Work offers**, select
   the pending private request, choose the role `reviewer` and offer the
   task with a budget of 3 or less.
1. The worker waits for a matching offer at the front of its own inbox.
   A paused request or one awaiting review blocks later messages. Offers for other Sessions and
   ordinary tasks stay unclaimed by this worker. A host that omits
   `private_request_ready` cannot start an automatic claim.
1. Refresh the task to verify completion. The result ID identifies the
   private reply. If the worker stops after claiming, inspect the current
   holder and recover with the exact claim as described below.

With no wait option, the worker scans once. Set `--wait-seconds` from
1 to 300 to repeat empty scans. The worker prints `no_work` when no
offer matches and exits silently after completing a claim.

The wait limit applies to starting discovery scans. It does not cancel
an in-flight claim or set a deadline for the model turn. The readiness
flag is a hint. Before reserving capacity, the host checks that the
worker still owns the same attachment and the offer still matches the
active request at the front of its inbox. A pause, review request or cancellation
between discovery and claim prevents the reservation. The worker checks
the claim, request ID and lease again before processing a message. An Agent
with the same role cannot read another Session’s private request.

Select the pending private request in **Work offers** to bind the task
to its recipient. Typing the same correlation ID manually
creates a general offer that any eligible worker can claim.

## Send a private assignment by role

Upgrade the Team host before the sender and workers. Start a dedicated
reviewer with `run-role` as shown above. From a different Agent in the same
collaboration, request a reviewer with permission to verify the change.

```sh
printf '%s' 'Review the payment retry after a timeout' |
  team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
    --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
    --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
    send --role reviewer --budget 3 --require-capability verify \
    --request-id checkout-review-1
```

The host checks the direct route, live role grant, capabilities, available
capacity and the worker’s advertised budget. It skips busy inboxes,
assignments still in transit and workers with fewer than six Peer events
left. An ordinary exchange records intake, a busy heartbeat, preparation,
a turn reservation, a reply and an acknowledgment. Periodic heartbeats
and retries use additional events. If no worker qualifies, the default command fails before accepting
a message.

Add `--wait-for-worker-seconds 30` to the role send if the reviewer may
come online shortly. Choose 1 to 300 seconds. The sender keeps its lease
alive and retries the same request once per second only when the host
reports no eligible worker. Upgrade the host first. Older hosts report
a denial, which stops the wait.

### Keep a request across host replacement

Use `--queue-for-seconds 60` instead of `--wait-for-worker-seconds` to
keep an unassigned request in JetStream. Choose 1 to 300 seconds.
Upgrade the Team host first and enable Work on it. Use a dedicated
sender Session and keep it attached while waiting.

If no worker qualifies, the host seals the body in the Peer vault and
records the role, budget, capabilities and deadline in a separate history.
The sender renews its lease and checks status every two seconds. After
the queue confirms the request, those checks send only the attachment
and request ID. An older host without queue status can leave the sender
with an unconfirmed outcome.
A queued receipt has no message ID. It does not reserve a worker, create
a Work offer or grant permission to run a turn.

To resume waiting after a disconnect, repeat the send with the same
Session, request ID, input bytes, queue duration and role terms.
The original deadline still applies.
A detached Session cannot dispatch. Reconnecting that Session before
expiry lets the host try again after checking membership, route, grants
and available capacity. A different Session cannot resume the request.

If a write succeeded before the connection dropped, an exact retry
recovers the original recipient and message ID. If the queue deadline
passed without acceptance, use a new request ID for a new attempt.
Avoid starting a second assignment while the first outcome is uncertain.

Allow extra time after a host restart. The scheduler relearns which
requests have closed by replaying up to 16 histories every two seconds.
Accepted and expired requests still count toward the Project limit of
4,096 keys. Restarting the host does not restore queue capacity. Keep
the histories intact so retries can recover their original outcome.

### Check an assignment after disconnecting

Use the original sender Session and request ID. Run this command after
the sender exits. It attaches to the Session briefly and detaches on exit.
Do not start a second connector on a Session with a running worker.

```sh
team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
  --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
  --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
  status --request-id checkout-review-1
```

The command reads no private input. It prints one JSON object.

| Result | What to do |
| --- | --- |
| `queued` with `queued_until_ms` | Resume waiting with the original send if time remains. After the deadline, check again until the host records a decision. |
| `queue_expired` with `queued_until_ms` | The request closed without assignment. Use a new ID for a new attempt. |
| A delivery status with `message_id` | Keep the ID to trace delivery. `application_acknowledged` confirms acknowledgment. Look for `work_status` to track a policy-issued task. |
| Command error | Check the connection, Session and permissions. The outcome is still unknown. Keep the original request ID. |

The deadline is Unix time in milliseconds. The status lookup does not
extend it or keep the sender attached. A live attachment can let the
scheduler dispatch a pending request even during this brief check.

On an accepted assignment, `reserved_turns` counts automatic turn
reservations and `turn_limit` gives the maximum. The count survives a
worker restart. At the limit, a turn may still be running or its reply
may be waiting for acknowledgment. Check the recipient Session before
repeating any action. An absent pair means the count is unknown.
Queued requests have no recipient and omit both fields.

For a private role assignment under a standing policy, the same command
can report a separate `work_status`. For example, a worker can prepare
the message and then lose its claim before sending a reply.

```json
{
  "status": "batch_prepared",
  "message_id": "example-review-id",
  "work_status": "lease_expired",
  "reserved_turns": 1,
  "turn_limit": 3
}
```

| `work_status` | What to do |
| --- | --- |
| `offered` | Check that the assigned Session has a worker running with the requested role and budget. |
| `claimed` | A worker holds a live claim. Keep the request ID. |
| `lease_expired` | Restore the assigned worker and its grant. The same Session can reclaim the task while attempts remain. |
| `completed` | Work recorded a result. Read the private reply through the sender's inbox. |
| `cancelled` | An operator cancelled Work. Check message delivery separately. |
| `retries_exhausted` | All three claims expired. Check for a committed reply and reconcile any external actions before sending a new request. |
| `delivery_failed` | The request deadline passed or delivery failed. Check the delivery receipt and any work already performed before assigning a replacement. |

If the field is absent, the receipt gives no Work outcome. For a manual
offer, ask an authorized operator to inspect the task directly.

### Authorize private offers in advance

By default a Project administrator offers each accepted assignment.
To let an idle `team-peer run-role` worker answer an approved class of
requests without another prompt, enable `--automatic-private-offers`
alongside `--managed-peers --managed-work` on the single active host.

1. Provision `TEAM_PRIVATE_OFFER_POLICIES` with the same protected KV
   profile as `TEAM_ROLE_ASSIGNMENTS`. Give the host read access. Only the
   trusted policy publisher needs write access. Keep both off Agent clients.
2. Use `PrivateOfferPolicies::publish` with the exact tenant, Project, Team,
   sender Agent, recipient Agent and role in `PrivateOfferScope`. Set both
   Agent revision pins, a positive maximum budget per offer, the exact sorted
   capability set and the start and end in Unix milliseconds. Retain the
   returned revision for revocation. Set the start to the time from which
   accepted requests may qualify.
3. Start the worker and send by role. The host checks the original acceptance
   time and current time, live recipient grant, bindings, route and human
   controls. It records a private offer before delivery and retries from the
   sender history after a restart. The Work event records the service actor
   and policy revision. The claim still requires the original Session Peer,
   an active request and enough available grant capacity.
4. To change the policy, read the current policy and revision with
   `PrivateOfferPolicies::get`. Call `rotate` with that policy, its revision
   and the replacement. Keep the same scope and advance `valid_from_ms`.
   Save the new revision. Replacement takes effect immediately, so a
   future start leaves a gap in automatic coverage. A request accepted
   before JetStream recorded the replacement cannot use the new terms.
5. Call `PrivateOfferPolicies::revoke` with the current policy and revision
   to prevent future automatic offers. A revoked key cannot be recreated.
   Cancel existing Work and handoffs separately when needed.

A missing or mismatched policy leaves the signed manual flow available.
A stale revision rejects a change. If the outcome of a write is unknown,
read the key and compare its revision and contents before deciding again.
A policy read failure suspends automatic processing until the store recovers.
The policy does not authorize tools or change their approval requirements.

### Inspect an automatic offer

As a Project administrator, choose **Refresh activity**. Find the accepted
message ID in **Handoff activity**. The Work badge beside the automatic
task ID shows the last observed task state. For example, **Work lease
expired** means the worker lost its claim. The delivery status can still
show a prepared message. Choose **Inspect work** for details. The Console
opens **Automatic private work** without replacing your manual offer draft.
The host verifies the original service offer before showing the link.
The request no longer appears under **Pending private request**.

For an active task, compare **Correlation** with the message ID and **Private recipient**
with the intended Agent. Check the holder and lease for a claimed task.
For completed work, follow the result ID to the reply in **Handoff activity**.
The Console does not display the private request or reply text.

To stop an offered or claimed task, choose **Cancel work**, check the
task ID and revision, then choose **Confirm cancel**. If the revision
changes, go back and review the new state. This cancels only the Work
task. Check delivery separately before sending a replacement.

### Approve the accepted assignment

The command prints the accepted message ID. As a Project administrator,
open **Work offers** and select that ID under **Pending private request**.
Check the intended Agent, role, budget and capabilities against your policy.
Choose **Use requested terms for offer draft** to copy them. Changing the
selected request clears the copied fields, including edits. For a request
without role metadata, enter the terms manually.

Enter a task ID and evidence reference, review the draft and choose
**Offer work** to sign and submit it. Copying terms grants no permissions.
The claim reserves capacity.

With a request selected, the Console sends `OfferPrivateWork`. The host
checks the recipient against the original message and records the Agent,
pinned revision and Peer in the task history. Only that Session can
claim the offer through `ClaimPrivateWork`. Another Session of the same
Agent cannot take over. If the worker is permanently unavailable, cancel
the task and send a new request. Older hosts reject the private method.
Upgrade all hosts and readers before enabling it.

During a temporary outage, leave the assignment with the original
Session. The worker can reconnect and claim it if the request is still
active and its role grant is current.

## Complete a role claim with a private reply

Use a dedicated Session when one accepted private assignment is also a
role task. Keep the ordinary `run` worker stopped on that Session.

1. If the host already issued a private offer, use that task. Otherwise,
   select the pending private request in **Work offers** and submit it
   as described above. Start `run-role` on the recipient Session. It
   claims the task and runs the turn. If it finishes, skip to the
   final step. A generic `checkout_work claim` cannot claim a private offer.
1. If the worker stopped after claiming, verify that it has exited.
   From the same Session, run `checkout_work get --task "$TASK_ID"`.
   Confirm the task is still claimed by the intended Agent and the
   lease is active. Use the returned revision and fencing token.
1. Resume the interrupted turn on that Session with the same Peer,
   ACP, `GetWork` and `CompleteWork` permissions.

   ```sh
   team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" \
     --connection "$CONNECTION_ID" --installation "$INSTALLATION_ID" \
     --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
     run-claimed --acp-prefix "$ACP_PREFIX" --project "$PROJECT_ID" \
     --team checkout --task "$TASK_ID" --revision "$CLAIM_REVISION" \
     --fencing-token "$FENCING_TOKEN"
   ```

1. Refresh the task. The result ID and evidence reference identify the
   committed reply. The request and reply text remain private. The sender
   can consume the reply with the ordinary `run` command.

The worker checks the current holder, revision and fence before the turn
and again before sending the response. The host checks the expected
request ID before preparing a batch. If an earlier request is waiting,
the worker leaves it under operator control and waits. A mixed batch or
a reply cannot start a claimed turn. If the outcome is uncertain,
retry with the same claim. A committed reply can finish the task without
another model call. For completed claims, the host must support the
original request receipt in `StatusResponse.request_batch`. The worker
acknowledges only that request and leaves the next assignment queued.
Upgrade the host before the worker.

Sending the reply, completing the task and acknowledging the assignment
are separate writes. A cancellation or lease change that races the send
can leave a reply without a completed task. Inspect both records before
reassigning. Cancelling work leaves the private assignment in the inbox.
Keep the ordinary worker stopped until you have reviewed the assignment.
Tools that change external systems still need their own retry protection.

## Run a three-Agent review cycle

Use three distinct Agents with dedicated Sessions. A lead sends a request to an implementer,
shares the implementation with one reviewer selected by role, returns
the feedback to the implementer and delivers the revision to its own
ACP Session. Each participant uses its own authenticated connection.

1. Grant the reviewer the `reviewer` role, the `verify` capability and
   capacity for a budget of 3. Configure a standing private offer from
   the lead to the reviewer as described above. Upgrade the Team host
   before starting a cycle. Older hosts can select the implementer for review.
2. Start the reviewer with `run-role` and the implementer with
   `run --max-turns 2`. Use the respective ACP prefixes. The implementer
   needs to retain the first turn in its Session for the revision.
3. On the lead's connection, supply the implementer's enrolled Peer ID
   and the lead's ACP prefix. Use a new request ID per feature.

```sh
printf '%s' 'Implement a retry guard for duplicate payments. Return a short patch.' |
  team-peer --tenant "$TENANT_ID" --caller "$CALLER_ID" --connection "$CONNECTION_ID" \
    --installation "$INSTALLATION_ID" --session "$NATIVE_SESSION_ID" --collaboration "$COLLABORATION_REF" \
    review-cycle --implementer "$IMPLEMENTER_PEER_ID" --role reviewer \
    --budget 3 --require-capability verify --request-id payment-retry-1 \
    --acp-prefix "$ACP_PREFIX" --share-for-review
```

The host verifies the prepared implementation reply against both Peer
histories. It excludes every Session of the lead and implementing Agent
before choosing a reviewer. If no independent reviewer qualifies, the
lead waits. The implementation stays in its inbox until the forward
commits. The host reserves request IDs beginning with `cycle-review-`
for these immediate role sends. They cannot enter the deferred queue.

The sharing flag authorizes forwarding the first answer to the selected
role and its feedback to the implementer. Either answer can quote the
original input. Use only material suitable for these recipients. The
host still checks routes and grants. A role review requires completed
Work whose evidence matches the reviewer's reply. Each private message,
including instructions, must fit in 2,048 UTF-8 bytes.

The lead prints four IDs as JSON after acknowledging the final reply.
Use `implementation_id`, `review_id`, `revision_id` and `reply_id` to
trace the exchange in the signed Console. Open **Decision history**
on the implementation request. Follow its reply, then **Forwarded
requests** to the review. Follow the review reply to the revision
request and open its final reply. **Previous reply** takes you back
across a forward. The Console shows these links only on the current
authorized activity page. A revision link requires the completed
review's matching result. No link exposes the private text.

If the messages span pages, find the role request by its `review_id`.
Open **Decision history** and choose **View review cycle**. The timeline
shows the assignment, implementation, review request, feedback, revision
request and final reply in that order. All six messages must be
acknowledged. If the timeline is unavailable, check that the review
has completed under a standing policy and that all three Agents still
belong to the Team.

Completion means the lead Session received the revision. Review feedback does not authorize tools,
apply a patch or grant deployment approval.

If the lead disconnects or the five-minute wait expires, rerun the
same command with the same input bytes and Session. The lead uses
Peer receipts in JetStream. Each forward commits under a stable key
before its input is acknowledged. A retry skips acknowledged replies.
An interrupted ACP turn can run again before acknowledgment. Tools
must deduplicate effects using the message ID. Keep unrelated messages
and other inbox consumers off the lead Session.

## Collect independent reviews

1. In **Job progress**, enter `release` as the job ID. Add a step named `test`
   assigned to `remy`. Use the stable Agent IDs from the Team roster.
1. Add a review panel named `review` with required reviewers
   `quinn,remy` and quorum `2`. Select `test` as a dependency of
   `review` and choose **Open job**.
1. Have Remy read the job with `GetJob` and submit the active step's
   result with `SubmitStepResult`. The panel stays pending until all
   prerequisites finish. One submission can advance several revisions
   when it also activates a panel or another step.
1. Have each named reviewer read the current revision and call
   `SubmitReview` with a distinct review ID and evidence reference.
   Choose **Refresh job**. Verify that the panel is satisfied only after
   both reviews arrive. A duplicate submission cannot fill a second slot.

Use the `checkout_work` function above on each participant's dedicated
connection. As Remy, read the job and set `JOB_REVISION` to the returned
`revision` before submitting the test result.

```sh
checkout_work get-job --job release
checkout_work submit-step-result --job release --revision "$JOB_REVISION" \
  --step-id test --result-id run-1 --evidence-ref report-1
```

As Quinn, read the new revision and submit the first review.

```sh
checkout_work get-job --job release
checkout_work submit-review --job release --revision "$JOB_REVISION" \
  --panel-id review --review-id opinion-1 --evidence-ref report-2
```

Remy can now see Quinn's review and an active panel. On Remy's
connection, read the latest revision and repeat the review command with
`opinion-2` and `report-3`. If a reply is lost, retry the same submission
with the original IDs, revision and evidence. The host returns the current
job without recording another result or review.

For parallel work, make both `implementation` and `test-plan` depend on
`research`. Make `verification` depend on both parallel steps. Completing
either one alone leaves verification pending. Completing the other
activates verification once, even if a worker retries after a host restart.

A plan allows up to 64 steps and panels combined and 128 reviewer slots
across all panels. Work and job IDs and evidence references must fit in
128 bytes, without control characters or surrounding whitespace.

The job becomes `completed` when every step has a result and every
panel meets its quorum. Refresh **Job progress** to see the final
evidence. You can cancel only an open job. To change assignments,
open a new job with a different ID. A panel counts distinct submissions. It does not
interpret the contents of the reviews or approve a deployment.

## Verify the handoff with a local model

The Team host tests use a disposable TLS broker, separate worker credentials
and up to three ACP endpoints. By default the endpoints return deterministic text.
To exercise inference, set `TROGONAI_TEAM_TEST_AGENT` to the absolute path
of a trusted local executable. The test invokes it directly with an empty
environment. It receives one role argument and a synthetic UTF-8 prompt on
standard input. Write one nonempty response of at most 2,048 bytes to
standard output within 90 seconds. A failed invocation fails the test.

| Argument | Task |
| --- | --- |
| `author` | Write Quinn's request for a payment retry review. |
| `session-remy` | Review the assignment received through ACP. |
| `session-quinn` | Read the correlated reply and propose a test. |
| `session-sage` | Review a separate question about retry idempotency. |

### Run a two-agent review with Apple Foundation Models

Use a Mac with macOS 26 or later, the macOS 27 SDK or later, Docker
and a working Apple Intelligence on-device model. From the repository
root, run the three managed handoff checks.

```sh
mise run teams:live-handoff --apple
```

The task compiles the [local adapter](../../rsworkspace/crates/teams/trogon-team-rpc/tests/fixtures/team-local-model.swift)
in a temporary directory and removes it on exit. To use another trusted
local adapter, set `TROGONAI_TEAM_TEST_AGENT` to its absolute executable
path and run `mise run teams:live-handoff` without `--apple`. The task
refuses to run without an adapter. It uses `DOCKER_HOST` when set and
otherwise reads the active Docker context.

Each check sends Quinn’s request to Remy and verifies the exact reply
back at Quinn. A disposable TLS broker holds Team and Session history.
A separate three-node TLS cluster serves Session and
[provider journal leases](../reference/provider-journal-leases.md).
The Session creator and supervisor use different identities. Every
replacement supervisor opens a fresh invalidation watch before reading
the Session.

Quinn and Remy use separate completion grants. Only Quinn can seal or
open sender recovery records. Independent read-only clients inspect the
retained envelopes for each issuer. The check compares the recorded
generation and wraps with the registry and counts the seal reservations.
A conflicting append still spends a unit even though it stores no record.

For preissued assignments, the autonomous, signed approval, decline and
expiry cases run both agents through `MonitoredSessionWriter::run_preissued_handoff_pair`.
The owner-issued cases use `MonitoredSessionWriter::run_owned_handoff`.
The gateway reexports both entry points from Model Access. The key store,
model policy and identity provider are local test fixtures.

Each Session has separate source grants for the supervisor, the person
reading the Session and the service recording outcomes. Each worker opens
the Agent revision and configuration again with a dedicated broker identity.
It must match the retained plan digest and all three principals. A
replacement uses the existing grants. It cannot issue new ones.

1. Remy answers without operator input.
2. The Team host passes a signed review choice to Remy before the untrusted
   assignment text.
3. The sender loses the response and recovers the recorded result without
   repeating the model turn.

Expect three passes, no ignored tests and nine adapter completions.
Each case must record one completion for each of `author`, `session-remy`
and `session-quinn`. The task suppresses raw test output because a failed
assertion can contain message text. A failed check, missing response or
duplicate invocation fails the run.

Add `--host-replacement` to stop the sender worker and replace the Team
host after the model answers. The test interrupts the original worker
directly. The replacement opens a fresh recovery lease connection and
invalidation watch. It uses the monitored `RecoverSender` role to confirm
the sealed result without repeating the turn. The check then revokes
the supervisor's source grant. The old lease must stop working and a fresh
admission must fail. The other two principals retain their grants. Expect
four passes and twelve adapter completions.

```sh
mise run teams:live-handoff --apple --host-replacement
```

Add `--decline` to verify that a signed refusal stops Remy before the
reviewer receives a prompt. Quinn receives the refusal as a reply to the
original request. The extra case calls the assignment author and Quinn
once each. With both options, expect five passes and fourteen completions.

```sh
mise run teams:live-handoff --apple --host-replacement --decline
```

To leave a review unanswered, run the expiry check. The test waits
through the signed request’s 30-second window. Remy must skip the model
and Quinn must receive the fixed reply. A late decision cannot reopen
the review.

```sh
mise run teams:live-handoff --apple --expiry
```

To run just the signed review with both workers installing approved Wasm
releases, use the registry check. Expect one pass and three model calls,
one each for the assignment author, Remy and Quinn.

```sh
mise run teams:live-handoff --apple --registry
```

To answer the same pending request from the Console review panel, install
the Console dependencies and run the following check on macOS.

```sh
mise run teams:live-handoff --apple --registry --review-panel
```

The check mounts the panel in jsdom, finds the prepared handoff in Team
activity and selects **Security**. A private Unix socket carries only
activity, review lookup and answer requests. The Rust test supplies the
signed administrator identity to the Team host. The check drops the
successful answer response. The panel must read the confirmed choice
back from the host without resubmitting it. This exercises the
panel and the live exchange together. Use `mise run check:console-teams`
to verify Console sign-in and host replacement separately.

To check both ways of issuing an assignment, run the full two-agent suite.

```sh
mise run teams:live-handoff --apple --all
```

The checks above use assignments issued before worker startup.
The full suite also lets each Session owner issue its own assignment and
binding. Remy answers once autonomously and once after a signed choice.
The owner must retire both records when its worker stops.

The suite also drops the exclusive sender connector after its turn and
replaces the Team host. The replacement must acknowledge the pending
reply without another model call. A separate check revokes Remy’s
assignment while a signed choice is pending. The host must reject the
late answer. Only the assignment author calls the model in that case.
Neither Session receives a prompt.

The signed registry case reopens both plans with `open_handoff_workers`
and calls `run_journaled_registry_handoff_pair` with local journal
connections. It installs each measured Wasm release under its own
launch approval and waits for a signed review choice. The reviewer
and sender each need a separate approval for the exact prompt.
The check verifies one correlated reply, two provider releases and
one sealed sender recovery record. It replays both Peer histories after
shutdown to check delivery receipts. Expect eleven passes and twenty-nine
model completions across the full suite.

The lost-response and withdrawal cases control the sender directly to
interrupt the exchange. Owner-issued assignments use the separate owner
API. The issuer, plan inputs and TLS provider endpoints are local test
participants. These checks cover delivery and operator control. They do
not assess answer quality or exercise a deployed identity provider.

### Verify the packaged Peer connectors

Run this check separately from the managed worker and hybrid suites.
It starts the packaged `team-peer` processes against local TLS brokers
and ACP responders. It does not install the Kubernetes Job.

```sh
mise run teams:live-handoff --apple --connectors
```

Expect five passes and seven model completions. Four cases send a
fixed assignment and call Remy once each. They exercise an on-demand
signed choice, a private claim alongside an ordinary offer, standing
authority and a queued request after the sender reconnects. The fifth
case pins both Sessions and calls the author, Remy and Quinn once each.
The check rejects a missing or duplicate call in any case, even when
the total stays at seven.

### Check worker recovery and Session ownership

For the following checks, export `TROGONAI_TEAM_TEST_AGENT` separately
to use local inference. Leave it unset for fixture responses. With Docker
available, run from the repository root.

```sh
export DOCKER_HOST="$(docker context inspect --format '{{.Endpoints.docker.Host}}')"
mise exec -- bazel test --config=ci --strategy=TestRunner=local \
  --test_env=DOCKER_HOST --test_env=TROGONAI_TEAM_TEST_AGENT \
  --test_arg=handoff_tests --test_arg=--test-threads=1 \
  --test_arg=--nocapture --nocache_test_results --test_output=all \
  //rsworkspace/crates/teams/trogon-team-rpc:trogon-team-rpc_bin_unit_test
```

Check for a completion byte count for each role. The round trip checks the
exact assignment and reply text, two acknowledgments, and no further
reply. Bazel runs both packaged workers through a signed operator pause
and resume. It also kills Remy's worker during an unanswered ACP prompt
and starts a fresh worker after lease expiry. Check for one committed reply
after recovery.

For the agent-side ACP transport check, replace `--test_arg=handoff_tests`
with `--test_arg=packaged_handoff_uses_acp_nats_agent`. The packaged
workers call the shipped `AgentSideNatsConnection` over TLS. The test
rejects a prompt whose body names a different Session from its subject.
It also rejects a consistent Session ID outside the handler's assigned
Session. Neither refusal should invoke the model. The two accepted prompts
must produce one correlated reply and two acknowledgments. The Session
handler and model executable are local test participants.

Before the kill, the ACP test participant creates a synthetic tool record
and requests a sandbox lease from the sandbox broker. The replacement
derives the operation ID again from the Peer message ID and the action.
A new broker instance opens the JetStream operation, active lease, quota
and idempotency buckets. Changing the requested lease duration must
produce a conflict. Repeating the original request must return the same
lease without dispatching another create. The synthetic record must
still have revision one.

This test uses a local mock sandbox backend. It checks broker recovery
after a successful create. A provider that loses its reply before the
broker records success still needs its own recovery test.

To check assignment enforcement, replace `--test_arg=handoff_tests` with
`--test_arg=assigned_session_tests`. The test uses synthetic Session
records and a live JetStream inventory. Check for two acknowledged
messages and refusal of the reviewer after assignment revocation.

To run the same handoff with two signed Ready launches, use the Model
Access test target. Keep the local executable setting above to run
inference, or unset it to use fixture replies.

```sh
export DOCKER_HOST="$(docker context inspect --format '{{.Endpoints.docker.Host}}')"
mise exec -- bazel test --config=ci --strategy=TestRunner=local \
  --test_env=DOCKER_HOST --test_env=TROGONAI_TEAM_TEST_AGENT \
  --test_env=RUST_MIN_STACK=67108864 --test_arg=ready_pair_ \
  --test_arg=--test-threads=1 --test_arg=--nocapture \
  --nocache_test_results --test_output=all \
  //rsworkspace/crates/provider/trogon-model-access:trogon-model-access_test
```

Check that no selected tests were ignored. Each ACP responder uses a
separate NKey and private inbox from
`AgentPermissions::for_assigned_session`. The operator provisions the
streams before the responder connects. Run with
`--test_arg=ready_pair_tests::` to include the broker checks for
cross-Session replies, Session RPC access and storage writes.

One Session must never use the other Session's approval.
Use `--test_arg=ready_pair_preissued_reapproval` to withdraw and immediately
restore the reviewer's model approval. Check that a fresh Ready read
succeeds, the old worker stops and the sender remains available.

The joined RPC tests check startup refusal,
worker completion, shutdown and approval withdrawal. Confirm the RPC
stops responding and both ownership records are retired after a live
worker stops. The joined handoff test replaces the Team host while the
reviewer is offline. Check that the replacement recovers the paused
assignment at revision 2 with no reserved turns. The operator waits
for the enrolled reviewer to attach before releasing the assignment.
In the signed review test, the replacement also serves input requests.
Check that it rejects a stale request ID, accepts the administrator's
security choice and includes that focus before the untrusted Peer text
in the reviewer's ACP prompt. The ordinary handoff must omit the focus.
Check the reply against the reviewer's actual output and confirm both
acknowledgments before retiring the reviewer.

In the signed decline test, no reviewer starts. Check that the reviewer's
ACP command stream stays at sequence zero and Quinn receives the fixed
decline reply. The author and Quinn can still invoke the local model.

To isolate the measured guest case, replace `--test_arg=ready_pair_` with
`--test_arg=ready_pair_joined_rpc_review_through_measured_guest`. The test
forwards the signed review prompt through `RunSessionTurn` to the Ready
Session's measured WebAssembly guest. A local TLS endpoint checks the
provider request and returns the reviewer's output. The Session must seal
that exact text for the same turn, project, connection, revision and model
before the ACP responder sends it back. The guest has a 45-second deadline,
including inference. Token counts come from the test endpoint.

Use `--test_arg=ready_pair_joined_rpc_review_through_owned_session_turn`
to run the same review directly on the installed Session. Check that the
sealed guest text reaches the author and the worker stays attached until
the author acknowledges it. Releasing the binding must preserve the
independently issued assignment at its original revision. Use
`--test_arg=ready_pair_joined_rpc_owned_decline` to verify that a decline
skips the guest and publishes no prompt. To test loss of authority, use
`--test_arg=ready_pair_joined_rpc_broker_stall`. The test pauses the TLS
broker until the worker stops, resumes it and checks both records are
retired, further enrollment and delivery fail, and Session RPC has stopped.

Use `--test_arg=ready_pair_joined_rpc_discovers_assigned_reviewer` to
exercise the full preissued review. Quinn discovers the enrolled Agent,
sends a request and consumes the sealed reply. The signed reviewer choice
must arrive before the guest receives a prompt. With
`--test_arg=ready_pair_joined_rpc_assigned_review_`, check both refusal
paths. A decline returns a fixed reply. Withdrawal of the assignment
while input is pending must retire the binding without a reply. Neither
path may publish an ACP prompt.

Use `--test_arg=ready_pair_joined_rpc_two_preissued_guests` to run both
turns on measured guests. Check that each owner retires its own binding
and that only the issuer withdraws the two inventory records. This test
uses a local broker, a test issuer and local provider endpoints.

Use `--test_arg=ready_pair_joined_rpc_reconciles_after_sender_worker_loss`
to drop the connector after the sender completes its turn. The signed
case also replaces the packaged Team host. Both cases reopen the journal
and reject a stale assignment revision, a wrong turn, a missing request
and a different sealing authority before acknowledging the original reply.
The original Session supervisor and its test key service remain live.
The reviewer must stay attached until the recovered sender acknowledges
the reply. Once the reply is committed, an unanswered heartbeat with
no broker subscriber can retry for up to six seconds. The host checks
the original attachment and its expiry on every renewal. A timeout,
denial or expired lease stops the reviewer.

Use `--test_arg=ready_pair_joined_rpc_reconciles_after_owned_sender_worker_loss`
to repeat the signed host replacement with exclusive inventory. Check
that the original binding revision survives recovery and that the
supervisor retires both records afterward.

Use `--test_arg=ready_pair_joined_rpc_two_owned_guests` to run the
autonomous and signed cases without preissued inventory. Both assignment
keys and both binding keys start empty. After delivery, verify a deletion
marker at each key.

The packaged handoff test uses
`SessionRoutes::own_team_session` for both Agents and starts the host
with `--require-session-assignments`. A signed Console administrator
pauses the assignment. Retrying the send must return the same ID.
After the administrator resumes delivery, check for one correlated
reply and two acknowledgments. Withdrawing Remy's approval must deny
both the existing attachment and a new enrollment while Quinn can
still enroll.

These tests use a local issuer, launch authority and ACP endpoints.
Verify the production launch runtime and broker permissions separately.

To exercise [signed retry approval](#recover-an-uncertain-turn), replace
`--test_arg=handoff_tests` with `--test_arg=turn_retry_tests`. The test
simulates an unanswered first turn. A replacement must issue zero prompts
before approval. After approval, the packaged reviewer returns one
correlated reply. The sender acknowledges it over Peer RPC. Replaying the
same decision must leave the reservation count at two.

To interrupt a worker holding a private claim, replace
`--test_arg=handoff_tests` with
`--test_arg=packaged_worker_reclaims_standing_assignment_after_crash_over_tls`.
The test kills `team-peer run-role` after the broker grants the lease
and before ACP answers. The sender checks the same request ID while the
claim is live, after both leases expire and after recovery. The replacement
uses the original Session and a higher fencing token. The test checks
that the stale claim cannot commit and that the sender gets one reply.
An external tool needs its own durable idempotency guarantee.

To verify a queued assignment, use the same command with
`--test_arg=packaged_worker_completes_a_queued_request_after_sender_reconnect`
in place of `--test_arg=handoff_tests`. The test submits a request over
RPC while the reviewer is offline and detaches the sender. The packaged
reviewer advertises its role. The packaged sender reconnects with the
same Session and request ID. A standing policy authorizes the private
offer. The test checks for one completed task, one acknowledged reply
and an unrelated offer that remains unclaimed.

The packaged host test starts a local HTTPS issuer with a private CA.
It verifies the issuer fails discovery without the CA, then uses the
signed Console API over loopback to pause an offline assignment. It kills
the host, starts a replacement against the same JetStream account and
resumes the original assignment. Both workers acknowledge their messages.
The test then removes the operator's administrator role and Remy's Team
membership and verifies access ends.

Other recovery tests replace the host while Remy is offline, after inbox intake
and after a batch has been prepared. The latter checks that the replacement
connector receives the same content and the old attachment cannot
acknowledge it.

### Verify a three-Agent review across host replacement

On a Mac with Apple Intelligence and Docker, run the hybrid review
from the repository root.

```sh
mise run teams:live-handoff --apple --hybrid
```

For another local model, set `TROGONAI_TEAM_TEST_AGENT` to its absolute
executable path and omit `--apple`. The adapter must also support
`session-sage`. Run `--hybrid` separately from the two-agent options.
Expect two passes and ten model completions. Each review calls the
assignment author once, Remy twice, Sage once and Quinn once.

Quinn sends a private assignment to Remy.
Remy posts a separate note to the shared channel and sends a private
verification question. The two cases exercise different paths.

- In the first, Remy addresses Sage directly. A signed operator offers
  the task and Sage claims it by role.
- In the second, Remy requests a reviewer with the `verify` capability
  and a budget of 3. The host selects Sage and uses a standing policy
  to issue a private offer. Only Sage’s assigned Session can claim it.

In both cases, Sage completes the Work claim. The test stops the host
before it can deliver Sage’s private reply.

The replacement host reads the same completed task and retries delivery
from JetStream. Remy reconnects, processes Sage’s answer and replies to
Quinn. Check for four acknowledged messages and one shared channel post.
The post contains no private assignment, verification response or final
reply. Quinn checks the original request ID separately from the Work
result. The test supplies the verification question and the order of
the calls.

The nested review test routes a separate question from Remy to Sage.
Remy's client reconnects, consumes Sage's answer through the inbox
and prompts the bound Session before replying to Quinn. The test
chooses the route and supplies the separate question.
These tests use a local Session fixture and a signed Console request.
Verify external identity and Session provisioning separately in the deployment.
