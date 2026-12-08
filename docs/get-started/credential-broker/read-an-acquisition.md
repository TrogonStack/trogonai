# Read a credential acquisition

When an agent uses a connected account, the execution project and the
project that owns the credential can differ. Use a checked-in example to
identify both projects, see which service may receive the credential, and
interpret a status lookup after an interrupted request.

You'll need a repository checkout and `jq`. Run the commands from the
repository root. They read a protobuf JSON fixture on disk and require no
provider account or running broker. [View the acquisition fixture](https://github.com/TrogonStack/trogonai/blob/main/tests/proto/credential_broker/fixtures/acquisition.json)

## Follow the grant to the account

```sh
fixture=tests/proto/credential_broker/fixtures/acquisition.json
jq '.templates.accepted.payload.accepted | {
  execution_project: .acquisitionRef.resourceParent.projectId.value,
  custody_project: .acceptance.connectionRef.resourceParent.projectId.value,
  grant: .acceptance.use.httpProxy.grantRef.grantId.value,
  destination: .acceptance.destination.host,
  recipient: .acceptance.recipient.principalId.value
}' "$fixture"
```

The acquisition belongs to `execution`. The account Connection belongs to
`custody`. The accepted use binds `grant-1` to an HTTP request for
`api.example.invalid`, with `relay-service` as its credential recipient.
That relay applies the credential to the permitted outbound request.

## Check when access ends

```sh
jq '.templates.access.payload | {providerExpiry, validUntil}' "$fixture"
```

The provider reports an expiry of `00:05:00Z`. The local validity ends a
minute earlier at `00:04:00Z`. Once the local window closes, the relay can
no longer use that access for the invocation.

## Interpret a pending result

```sh
jq '.templates.read_status.payload.status | {acquisitionRef, pending}' "$fixture"
```

The status names the original acquisition and reports
`ACQUISITION_PENDING_STAGE_CUSTODY_OUTCOME_UNKNOWN`. The broker has yet to
establish what happened in custody. Recover status using the acquisition
reference. A retry of the identical authorized invocation returns metadata.
It cannot release another credential or tell you whether the upstream
operation succeeded. The relay owns the record of the provider call.

[Explore a Linear request](../../product/credential-broker.md) ·
[Look up acquisition and reply states](../../reference/credential-broker.md#acquisition-identity-and-durability)
