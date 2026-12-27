# trogon-agent-vault-service

The application service for the Agent Vault bounded context
([ADR 0119](../../../../docs/adr/0119-agent-vault-person-owned-items-used-without-plaintext.md)).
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
- `adapters`: the production processors: `stripe` (card capture and payment),
  `trusted_fill` and `sandbox_binding` (NATS request-reply workers).
- `secret_store`, `kv_profiles`, `kv_project_administration`, `config_admins`:
  the OpenBao-backed secret store, the key-value profile store, the live
  project membership reader and the fixed administrator list (local dev only).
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
trogon-agent-vault-service serve [--static-project-admins --project-admin project=principal...]
trogon-agent-vault-service processors
trogon-agent-vault-service processors --fake-processors   # local runs, `fake-processors` build
```

By default `serve` uses OpenBao for secrets (`OPENBAO_ADDR`, `OPENBAO_TOKEN`,
optional `OPENBAO_ALLOW_PLAINTEXT`, read by name from the environment), the
`AGENT_VAULT_PROFILES` bucket for profiles, and the `PROJECT_MEMBERSHIPS`
bucket for project administrators. The policy plane owns that bucket (key
`{hex(project)}.{hex(principal)}`, value `administrator` for an administrator);
the service only reads it, on every check, so removing an administrator takes
effect at once. It never creates the bucket and refuses to start without it.
`--static-project-admins` is the explicit local-dev fallback: administrators
come from `--project-admin project=principal` (or `AGENT_VAULT_PROJECT_ADMINS`,
comma separated) and never change while the process runs. `--project-admin`
without `--static-project-admins` is refused. `--in-memory-ports` swaps all
three for process memory.

`serve` and `processors` run the real processors by default. `--fake-processors`
(build feature `fake-processors`) swaps in the fakes for local runs.
`serve --no-processors` answers requests only; `processors` then runs them in a
separate process. The two share only NATS.

Processor configuration (flag or environment variable):

- `--stripe-base-url` / `AGENT_VAULT_STRIPE_BASE_URL`: the Stripe-compatible
  API, default `https://api.stripe.com/`.
- `--stripe-api-key-env` / `AGENT_VAULT_STRIPE_API_KEY_ENV`: the NAME of the
  environment variable that holds the API key, default `STRIPE_API_KEY`. The
  key is read from it at start, held in `trogon_std::SecretString` and sent
  only as the bearer credential. It is never logged or put in an error.
- `--trusted-fill-subject` / `AGENT_VAULT_TRUSTED_FILL_SUBJECT`, default
  `agent_vault.processor.trusted_fill.Execute`.
- `--sandbox-bind-subject` / `AGENT_VAULT_SANDBOX_BIND_SUBJECT`, default
  `agent_vault.processor.sandbox_binding.Bind`.

## Processor adapters

- Card capture and payment (`adapters::stripe`): a capture handle is a
  PaymentMethod id (`pm_...`) or a SetupIntent id (`seti_...`) from the hosted
  card form. Tokenize reads the method for last four and expiry; the token
  reference is the PaymentMethod id. Verify reads the method (missing is
  `Inactive`, not a card is `UnsupportedCard`, past expiry is `Expired`).
  Charge creates a confirmed off-session PaymentIntent and sends the port's
  idempotency key as `Idempotency-Key`; a `402` or an unfinished intent is
  `CardDeclined`, a missing method is `ItemUnavailable`, anything else is
  `ProcessorUnavailable`. Forget detaches the method; an unknown or never
  attached method succeeds.
- Trusted fill (`adapters::trusted_fill`): the repository has no browser or
  site-automation component an agent can drive (the harness tools and MCP
  crates have none; the `browser` code in the workspace is the product's own
  sign-in flow). So the adapter is a NATS request to a trusted-fill worker on
  the subject above, contract `proto/trogonai/agent_vault/processor/v1alpha1/trusted_fill.proto`.
  The request carries the `SecretRef` and `SecretVersion` the worker resolves
  itself, the login username, the website, the attempt's browser session id, the
  idempotency key and the contact fields, never a password. The worker is the
  `trogon-agent-vault-trusted-fill-worker` crate (sign-in only); with none
  subscribed every sign-in fails `FillIncomplete`.
- Sandbox binding (`adapters::sandbox_binding`): the sandbox crates bind a
  masked secret (`SecretBinding`, target `Env`) only in the sandbox spec when a
  lease is created, and the credential broker
  (`trogon-sandbox-credential-broker`, client `trogon-sandbox-credential-client`)
  issues pull tokens keyed by provider and tenant, not by lease. No request
  attaches a masked environment variable to a running lease. So the adapter is
  a NATS request to the sandbox side on the subject above, contract
  `sandbox_binding.proto`, carrying the `SecretRef`, variable name, session id
  and idempotency key. No such responder is implemented here; with none
  subscribed every bind fails `LeaseUnavailable`.

## Secret store mapping

`CredentialSecretStore` backs `VaultSecretStore` with the `trogon-secret-store`
put, rotate and destroy ports. There is no Agent Vault source kind in
`trogon-credential-domain`, so each item takes the credential slot owner
`agent-vault`, source `webhook`, integration id equal to the item id, kind
`secret-token`. The identity is derived from the item id alone, the domain
`SecretRef` is `vault-item/<item id>`, and the credential version equals the
domain `SecretVersion`. A dedicated source kind is a follow-up.

## Queries

Every query is a case of `AgentVaultQuery` on the one query endpoint:
`get_vault_summary`, `list_items`, `get_item`, `list_grants`, `get_attempt`,
`my_vault` (the caller's vault for a project, or not-found; persons only),
`list_attempts` (owner, administrator or service see all attempts on the
vault, an agent sees its own; filter by item and by status `pending`,
`succeeded` or `failed`) and `list_vault_history` (newest first; `page_size`
defaults to 50 and is capped at 200; `page_token` is the `next_page_token` of
the previous page, empty at the end). Views carry `google.protobuf.Timestamp`
fields taken from the store's recorded time.

## Durability

A service built with `AgentVaultService::following_with_snapshots` keeps its
projection in the `AGENT_VAULT_PROJECTION` bucket (created by `provision`): one
gzip-compressed JSON value holding the read models and the checkpoint, written
as a single put so the two never disagree. A restart loads it and replays only
the events after the checkpoint; the tail saves again after it has applied 200
more events. History grows the saved value, so a long-lived vault approaches
the limit sooner. A missing, corrupt or version-mismatched value, or a checkpoint
ahead of the stream, falls back to a full replay. The value must fit the
bucket's payload limit (about 1 MiB compressed); a save that does not fit is
logged and skipped, and replay remains the fallback. Instants are not saved:
pending admissions restart their timers on load. `AgentVaultService::following`
still replays from sequence 1.

Processor work is the projection's todo list, so a restart resumes it. Before a
port call a processor appends a claim event (`VaultUseAttemptDispatched`,
`PaymentCardEffectDispatched`) with a stream write precondition; only the
winner calls the port, with a key derived from the attempt or the item and
effect. A claim with no outcome after 60 seconds is claimed again with the same
key. Decider snapshots are off: each stream has a handful of events, so replay
is cheaper than a snapshot.

## What is real and what is not

- Real: the deciders, the stores (JetStream or in memory), the authorization,
  the compensation flows, the NATS host, the codec, the restart-safe
  projection, the OpenBao secret store adapter, the profile bucket and the
  config-backed project administrators.
- Real adapters, tested against a mock HTTP API and a NATS server: the card
  and payment processor, and the trusted-fill and sandbox-binding clients.
- Not built: the sandbox-side responder the sandbox-binding client talks to.
  The trusted-fill worker fills logins only; contact fill is not built. The card adapter has not run against a live Stripe account.
- `trogon-secrets-client` is release-side only: it releases secrets to a
  holder and cannot write, version or destroy them, so it cannot back
  `VaultSecretStore`.

## Limits

- The trusted-fill request carries the login username and the contact fields
  from the profile, because the port hands the adapter a `Profile`, not a
  profile id. They are personal data, not secrets.
- The card adapter charges a PaymentMethod as an off-session PaymentIntent,
  passing the customer the method is attached to. A method with no customer is
  charged once without one.
- External effects are at-least-once toward the provider, exactly-once only
  where the provider honours the idempotency key. A takeover after the claim
  timeout reuses the key. Sign-in carries the attempt's key and the worker keeps an
  in-process ledger of final outcomes (see its README); contact fill carries none.
- Attempt claims are not folded into the in-memory projection used without a
  tail; they are folded when the projection follows the stream.
- Project administrators are static configuration, not a live project
  directory; none exists in the repository.
- No decider snapshots are taken, so the `AGENT_VAULT_SNAPSHOTS` bucket the
  store builder requires stays empty.
- An aborted card needs an owner destroy.
- The generated request types derive `Debug` and hold plaintext strings. The
  codec moves each value into `Plaintext` right after decoding and never
  formats a request, but the raw NATS payload cannot be zeroed.
