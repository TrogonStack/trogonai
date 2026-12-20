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
trogon-agent-vault-service serve --in-memory-ports [--fake-processors]
```

`serve` refuses to start without `--in-memory-ports` because no production
adapter exists yet. `--fake-processors` needs a build with the
`fake-processors` feature. The processors must run in the same process as
`serve`, because the projection is process-local.

## What is real and what is not

- Real: the deciders, the stores (JetStream or in memory), the authorization,
  the compensation flows, the NATS host and the codec.
- In memory only: the secret store, the profile store, the project directory
  and the intent side table (charge amount and capture handle per item or
  attempt, lost on restart).
- Fake only: the card, trusted-fill and sandbox-binding processors.
- `trogon-secrets-client` is release-side only: it releases secrets to a
  holder and cannot write, version or destroy them, so it cannot back
  `VaultSecretStore`.

## Limits

- The projection starts empty after a restart and has no catch-up from the
  stream. Run one instance.
- No snapshots are taken, although the snapshot bucket is opened.
- An aborted card needs an owner destroy.
- The generated request types derive `Debug` and hold plaintext strings. The
  codec moves each value into `Plaintext` right after decoding and never
  formats a request, but the raw NATS payload cannot be zeroed.
