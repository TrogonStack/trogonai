# trogon-agent-vault-service

The application service for the Agent Vault bounded context
([ADR 0116](../../../../docs/adr/0116-agent-vault-person-owned-items-used-without-plaintext.md)).
It runs the domain deciders from `trogon-agent-vault-domain`, the compensation
flows around them, the processors that finish asynchronous work, and a NATS
request-reply host with a protobuf codec.

## Layout

- `service`: `AgentVaultService<S>`, generic over the decider store ports. One
  method per command, each authorized through `CommandAuthorizer`.
- `query`: read models answered from an in-process projection, joined with the
  profile store at query time.
- `processors`: card tokenize/verify/activate, item destruction, attempt use,
  and the admission sweep. Every step re-reads its streams and is safe to
  repeat.
- `ports`, `memory`, `fake_processors`: the outside-world ports, their
  in-memory implementations, and fakes behind the `fake-processors` feature.
- `secret_store`, `kv_profiles`, `config_admins`: the OpenBao-backed secret
  store, the key-value profile store and the configured administrators.
- `tail`: the stream-following projection feed.
- `plaintext`: `Plaintext` (no `Debug`, `Display`, `Serialize` or `Clone`;
  zeroed on drop) and `CaptureHandle`. A card request carries only a handle.
- `wire`, `host`, `serve`, `subjects`, `topology`: the protobuf codec, the
  endpoints, the server loop, the event subject resolver and the JetStream
  provisioning.

## Subjects

- Events: stream `AGENT_VAULT_EVENTS`, subjects `agent_vault.events.>`.
- Requests: `agent_vault.{kind}.{id}.AgentVaultService.Execute` and
  `agent_vault.{kind}.{id}.AgentVaultService.Query`, queue group
  `agent-vault-service`. The caller is the principal named in the subject.
- Refusals reply `FAILED_PRECONDITION` with an `ErrorInfo` carrying the domain
  reason code.

## Running

```sh
trogon-agent-vault-service provision
trogon-agent-vault-service serve [--project-admin project=principal]...
trogon-agent-vault-service processors --fake-processors
```

By default `serve` uses OpenBao for secrets (`OPENBAO_ADDR`, `OPENBAO_TOKEN`,
optional `OPENBAO_ALLOW_PLAINTEXT`, read by name from the environment), the
`AGENT_VAULT_PROFILES` bucket for profiles, and the `--project-admin` list
(or `AGENT_VAULT_PROJECT_ADMINS`, comma separated) for project administrators.
`--in-memory-ports` swaps all three for process memory.

No production card, payment, trusted-fill or sandbox processor exists, so the
processors run only with `--fake-processors`, in a build with the
`fake-processors` feature. Without it nothing finishes a reserved card or a
started use. `processors` runs them in a separate process from `serve`; the two
share only NATS.

## Secret store mapping

`CredentialSecretStore` backs `VaultSecretStore` with the `trogon-secret-store`
put, rotate and destroy ports. There is no Agent Vault source kind in
`trogon-credential-domain`, so each item takes the credential slot owner
`agent-vault`, source `webhook`, integration id equal to the item id, kind
`secret-token`. The identity is derived from the item id alone, the domain
`SecretRef` is `vault-item/<item id>`, and the credential version equals the
domain `SecretVersion`. A dedicated source kind is a follow-up.

## Durability

A service built with `AgentVaultService::following` derives its projection only
from `AGENT_VAULT_EVENTS`. It replays from the first event on start and again
before every read and every processor pass, so a restarted process, or a second
instance, sees the same items and pending work. Processor work is the
projection's todo list, so a restart resumes it. A started attempt is guarded by
the stream write precondition: only one outcome is ever recorded.

## What is real and what is not

- Real: the deciders, the stores (JetStream or in memory), the authorization,
  the compensation flows, the NATS host, the codec, the restart-safe
  projection, the OpenBao secret store adapter, the profile bucket and the
  config-backed project administrators.
- Fake only: the card, trusted-fill and sandbox-binding processors.
- `trogon-secrets-client` is release-side only: it releases secrets to a
  holder and cannot write, version or destroy them, so it cannot back
  `VaultSecretStore`.

## Limits

- No exactly-once for external effects. Two processor instances can both read
  an attempt as started and both call a port before either appends the outcome.
  Only one outcome is recorded, because the domain has no claim event.
- The projection is rebuilt from sequence 1 on every start; there is no
  persisted checkpoint, so start up time grows with the stream.
- Project administrators are static configuration, not a live project
  directory; none exists in the repository.
- No snapshots are taken. No decider declares a snapshot policy, so the
  `AGENT_VAULT_SNAPSHOTS` bucket the store builder requires stays empty.
- An aborted card needs an owner destroy.
- The generated request types derive `Debug` and hold plaintext strings. The
  codec moves each value into `Plaintext` right after decoding and never
  formats a request, but the raw NATS payload cannot be zeroed.
