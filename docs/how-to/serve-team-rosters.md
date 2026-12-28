# Serve Team rosters in the hosted Console

Use this guide to let Project members inspect an existing Team. The hosted
Console exposes only `GetTeam`. Administrators create teams and change
membership through the [NATS service](../adr/0116-team-membership-and-agent-identity.md#serving-a-roster).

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
   `RESOURCE_HIERARCHY`. The Team host only reads this bucket. You need a
   separate publisher to keep it current.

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

## Start the Team host

Run the host on the same machine as the hosted Console. Configure
`NATS_URL` and authenticated TLS using the service's `NATS_CREDS` setting
and, for a private CA, `NATS_CA`. Use the issuer and audience of the
signed credential forwarded by the Console and its exact HTTPS origin.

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
listener on loopback.

Monitor both the tenant's storage usage and each Team's revision. A full
event stream rejects new writes and retains the recorded roster. Each
edit can replay up to 16,384 events, so the last accepted edit can reach
revision 16,385. You can still read that revision. Further edits fail,
including removals. A longer history returns an error on read. Never
truncate history to make room for new edits.

If a write times out, read the roster before retrying. The write may
have committed. For example, a removal at revision 3 followed by a new
addition at revision 4 grants a new membership. Do not automatically
retry the old removal with revision 4.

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

## Verify access and recovery

1. Sign in as a Project member, open `/teams` and enter the Project and
   Team IDs. Choose **View roster** and record the revision and Agent IDs.
2. With no concurrent edits, replace the Team host against the same
   JetStream account. Choose **Refresh**. The revision and IDs should match.
3. Revoke the test viewer's Project role through the membership service.
   After the projection updates, refresh again. The Console should deny
   access and clear the roster. If storage is unavailable, it should show
   an error without displaying a previous result.
