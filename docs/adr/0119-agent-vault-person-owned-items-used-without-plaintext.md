---
number: "0119"
slug: agent-vault-person-owned-items-used-without-plaintext
status: draft
date: 2026-12-20
---

# ADR#0119: An Agent Vault Holds a Person's Logins, Cards, Contact Info and Environment Secrets, and Agents Use Them Only Through Trusted Processors

## Context

People want an agent to sign in to a website, fill a contact form, pay with a
card, or run a tool that needs an API key, without pasting the secret into the
conversation. The project **credential vault** does not fit: it holds machine
credentials (API tokens, OAuth tokens, webhook secrets) that a project owns and
a release path hands to a workload
([ADR#0047](./0047-event-sourced-credential-metadata.md),
[ADR#0095](./0095-connection-credential-custody-and-refresh.md)). A person's
login or card is owned by the person, is used on the person's behalf, and must
never reach the agent at all, not even as a released credential.

The event model in
[docs/research/agent-vault](../research/agent-vault/README.md) records the
roles, events, commands, read models and scenarios for this product. Its
validation passed with warnings and named this ADR as the gate before
implementation. Two warnings need a decision here:

1. `variable_name` uniqueness was enforced from a projection, which two
   concurrent adds can both pass.
2. Several command states read more than one stream (`vault_open` for an add,
   `live_item_count` for a close, `grant_active` plus `item_active` for a use),
   and the decider runtime appends to exactly one stream per command.

The project has no deployments and no stored data, so the contracts are chosen
cleanly without migration.

## Decision

### 1. Agent Vault is its own bounded context

The bounded context is **Agent Vault**. Its Rust crates live under
`rsworkspace/crates/agent-vault/` and its protobuf packages under
`trogonai/agent_vault/*`, following
[ADR#0034](./0034-rust-crate-domain-grouping.md) and
[ADR#0045](./0045-event-sourced-service-module-layout.md):

- `trogon-agent-vault-domain` is wasm-clean: value objects, one decider per
  command, per-stream state, and pure read-model folds.
- `trogon-agent-vault-service` is the application service: it sequences
  commands across streams, owns the secret, profile and processor ports, runs
  the processors, and serves the NATS endpoints.

It does not extend the credential vault's kinds, and the credential vault does
not learn about agent vault items.

### 2. Four streams, one JetStream stream

| Stream | Identity | Subject |
| --- | --- | --- |
| `AgentVault` | `vault_id` | `agent_vault.events.vault.{vault_id}` |
| `VaultItem` | `item_id` | `agent_vault.events.item.{item_id}` |
| `VaultUseGrant` | `grant_id` | `agent_vault.events.grant.{grant_id}` |
| `VaultUseAttempt` | `attempt_id` | `agent_vault.events.attempt.{attempt_id}` |

All four live in one JetStream stream, `AGENT_VAULT_EVENTS`, bound to
`agent_vault.events.>`. The project id is carried on the vault and item events
as the custody parent ([ADR#0046](./0046-project-anchored-resource-hierarchy.md));
it is not a stream root.

### 3. Identities are derived where uniqueness matters

- `vault_id` is a UUIDv5 of `(project_id, owner_principal_id)`. "One open vault
  per owner and project" is then the vault stream's own state: a second open
  of an open vault is rejected, and a closed vault may be opened again on the
  same stream.
- `grant_id` is a UUIDv5 of `(item_id, agent_id, use_kind)`. A second grant of
  a live grant is rejected, and a revoked grant may be granted again on the
  same stream.
- `VaultIdentityVersion` and `GrantIdentityVersion` declare the exact rules in
  the proto contract, and the code that derives both ids is generated from them.
- `item_id` and `attempt_id` are minted UUIDv7 values and their first command
  requires an empty stream.

### 4. The vault stream is the membership and uniqueness boundary

The event model's vault stream carries only `AgentVaultOpened` and
`AgentVaultClosed`. This ADR adds two vault-stream facts:

- `VaultItemAdmitted { vault_id, item_id, item_kind, variable_name? }`
- `VaultItemReleased { vault_id, item_id }`

Every add first admits the item on the vault stream, then reserves it on its
own item stream. Admission is rejected when the vault is not open, and for an
environment secret when a live item already holds the variable name. Close is
rejected while any admitted item remains. When an item is destroyed, the
service releases it from the vault, which frees its variable name.

Because admission, the name check and close are decided against one stream's
state with `StreamUnchanged`, two concurrent adds of one variable name cannot
both succeed, and an add cannot race a close. This resolves validation warning
2 without a separate reservation stream or a projection read at command time.
`LiveEnvironmentSecretNames` stays as a read model for screens.

No stream writes another stream. The service issues the vault-stream command
and the item-stream command separately, each through its own decider.

### 5. Cross-stream preconditions travel as evidence and are re-checked at use

A grant or a use command needs facts from other streams: the item is active,
the vault is open, the caller owns the vault, the grant is live. The service
reads those streams, and the command carries what it read as typed evidence.
The decider rejects evidence that does not satisfy the rule, and decides its
own stream's part (a live grant already exists, an attempt already started)
from its own state.

The window between reading evidence and appending is accepted, and closed on
the side that matters: every processor re-reads the grant and item streams
before it performs a trusted use, and completes the attempt as failed with
`item_unavailable` or `grant_revoked` when either changed. A disable or revoke
therefore stops every use that has not yet reached the processor.

### 5a. The trusted-fill worker types the secret and checks the origin first

The login sign-in effect is answered by `trogon-agent-vault-trusted-fill-worker`
on the trusted-fill subject. The request names the secret by `SecretRef` and
`SecretVersion`, the attempt's browser session (the page's DevTools target id),
the idempotency key and, optionally, the allowed origin. It never carries a
password. The worker reads the password from the Secret Store into a
`SecretString`, which zeroizes its buffer on drop, and drives the page over the Chrome DevTools Protocol:

- The origin (scheme, host, port) is read from the browser's navigation history
  and compared with the item's allowed origin, `https://<website>` unless the
  request names one on the same host. It is checked before the secret is read,
  after the username is typed and before the password is typed. A mismatch
  types nothing and reaches the service as `fill_incomplete`; the typed
  failure stays in the worker's logs and library API.
- The password reaches the page only through `Input.insertText`. It is never
  placed in a script sent with `Runtime.evaluate`, and never logged or returned.
- A repeat with the same idempotency key does not type twice, across workers
  and restarts. The ledger is a NATS KV bucket
  (`AGENT_VAULT_TRUSTED_FILL_LEDGER`, with a time limit, created by the worker
  when missing). A worker claims the key with a KV create, which fails when the
  key exists, before it types, and replaces the claim with the final outcome.
  A repeat returns the recorded outcome. A claim whose worker died is a typed
  failure (`fill_incomplete`) once it is older than the grace period and is
  never retyped automatically, because the form may be half filled. A refusal
  before anything was typed frees the key and stays retryable. If the ledger is
  unreachable nothing is typed.
- Contact fill uses the same checks. The contact's name, email, phone and
  structured address (address lines, locality, region, postal code and an ISO
  3166-1 alpha-2 country, parsed once into a `PostalAddress` value object) are
  typed into the fields the page marks with the `name`, `email`, `tel`,
  `address-line1`, `address-line2`, `address-line3`, `address-level2`,
  `address-level1`, `postal-code` and `country` (or `country-name`, tried when
  `country` matches nothing) autocomplete tokens, located by constant scripts
  that carry no value, each exactly once on the page or nothing is typed. The
  values go only through `Input.insertText` and are never logged. Enter is
  pressed, after an origin re-check, only when the use request set `submit`
  (default false, contact uses only; any other kind refuses it with
  `SUBMIT_NOT_APPLICABLE`, since a login always submits). The flag is recorded
  on `VaultUseAttemptStarted`. The request must carry the
  allowed origin, which a contact item cannot supply. The origin comes from the
  use request instead: a normalized `scheme://host[:port]` that must be https
  (plain http only for `localhost`, `*.localhost`, `127.0.0.1` and `[::1]`). The
  decider refuses a contact use with no origin (`ORIGIN_REQUIRED`) before any
  dispatch, records the origin on `VaultUseAttemptStarted`, and the processor
  sends it to the worker as `allowed_origin`. A login keeps its own stored
  origin: a request origin that differs from it is refused
  (`ORIGIN_MISMATCH`), and any other use kind refuses an origin
  (`ORIGIN_NOT_APPLICABLE`). The attempt view and history show the origin. An
  attempt started before the field existed has none and ends `fill_incomplete`.
- Success means the login form is gone (or a configured path is reached);
  a form that stays is `credentials_rejected`.

### 6. Plaintext exists only in the command handler

Login passwords and environment secret values arrive on the service request,
are held in a type that has no `Debug`, `Display` or serialization and zeroes
on drop, and are written to the Secret Store before any event names them. The
domain commands never contain plaintext. The add sequence is:

```text
AdmitVaultItem (vault) -> Add* (item) -> Secret Store write
  -> StoreVaultItemSecret (item: stored or aborted) -> ActivateVaultItem (item)
```

A Secret Store failure appends `VaultItemWriteAborted`, after which the item
can only be destroyed. Replace writes the new version to the Secret Store
first and then appends `VaultItemSecretReplaced`; an append that loses a race
leaves an unreferenced version that the destroy path removes with the item.

A card never carries a PAN through the service. `AddPaymentCard` names a
capture handle issued by the Card Capture Processor, which tokenizes and
verifies with the Payment Processor. The vault stores the processor token
reference, not card material. A rejected verification appends
`PaymentCardRejected` and `VaultItemWriteAborted` in one decision.

### 6a. A card is replaced by a second capture, not by an edit

The owner replaces the card in use by submitting a new capture handle
(`ReplacePaymentCard`, owner only; never a PAN). The card in use stays usable
and keeps its token and display metadata until the replacement is tokenized.
The replacement then runs on the item stream in four events and three claimed
calls:

```text
PaymentCardReplacementRequested { replacement_number, capture_ref }
  -> claim ReplaceTokenize -> Card Capture Processor tokenize
  -> PaymentCardReplacementTokenized { token, last_four, expiry }   (held as pending, card in use unchanged)
  -> claim ReplaceVerify -> Payment Processor verify (Stripe: SetupIntent confirm, off session)
  -> PaymentCardReplacementVerified   (the new card now takes over)
  -> claim ReplaceForget -> Payment Processor forget (the displaced token)
  -> PaymentCardReplacementCompleted
```

- One replacement is pending at a time (`CARD_REPLACEMENT_PENDING`), and only an
  active card can start one. A disabled card finishes a replacement already
  begun, and destruction waits for it (`DestroyVaultItem` is refused while one
  is pending) so the displaced token is never left behind.
- The idempotency key is
  `agent-vault:item:<item id>:replacement:<n>:<effect>`, where `n` is the
  replacement sequence. A retry after the claim timeout reuses the key; the
  next replacement has a new one. Claim numbers restart at each phase boundary,
  so claim-before-act holds for every replacement.
- A processor that refuses the capture (`PortError::Rejected`) appends
  `PaymentCardReplacementFailed` and the card in use is untouched. An
  unreachable processor is retried by the same claim and key. This differs from
  the first tokenize, which aborts the write on any error, because a failed
  replacement must not cost the owner a working card.
- If the new capture tokenizes to the token already held, nothing is displaced
  and nothing is forgotten, since forgetting would detach the new card.
- A replacement is verified before it becomes the card in use. A verification
  the processor declines (or a port `Rejected`) appends
  `PaymentCardReplacementFailed { reason }` with a typed reason
  (`capture_refused`, `card_declined`, `card_inactive`, `card_expired`,
  `card_unsupported`). The old card stays active and the declined token is
  forgotten. The item view shows `replacement_status` and
  `replacement_failure`, and the console shows the outcome. The verify claim
  and its idempotency key follow the same rule as the other effects. The Stripe
  adapter's `verify` confirms a SetupIntent with an `Idempotency-Key` header;
  the first capture of a card goes through the same verify.

Contact items store no secret material: their fields live in the mutable
profile store, named on events only by `profile_id`.

Secret values, PAN, CVV and profile field values never appear on an event, a
read model, a log line, a NATS reply, or an agent's result. This is
[ADR#0023](./0023-secret-management-and-key-custody-direction.md) and
[ADR#0048](./0048-one-time-plaintext-exposure.md) applied to a new product:
there is no reveal, and recovery is replace.

### 7. Use kinds are bound to item kinds

| Item kind | Use kind | Processor |
| --- | --- | --- |
| Login | `login_sign_in` | Trusted Fill Processor |
| Contact | `contact_fill` | Trusted Fill Processor |
| Environment secret | `environment_bind` | Sandbox Binding Processor |
| Payment card | `card_charge` | Payment Processor |

A grant whose use kind does not match its item's kind is rejected. The agent
learns only the outcome event: signed in, bound, filled, charged, or failed
with a reason.

### 8. Roles

- The **Vault Owner** is the vault's `owner_principal_id`. Only the owner adds,
  replaces, revises, disables, enables, destroys and grants.
- A **Project Administrator** of the custody project may revoke a grant and
  close a vault with no live items, and may do nothing else. Administrator
  membership is answered by a port, not stored in the vault.
  - The service's default adapter reads the policy plane's project membership
    projection, the `PROJECT_MEMBERSHIPS` KV bucket, on every check. A key is
    `{hex(project_id)}.{hex(principal_id)}` and the value is the role, with
    `administrator` the only role that counts. There is no cache: a stale yes
    would let a removed administrator act, so a removal or demotion is seen by
    the next request. The adapter fails closed: a missing bucket or an
    unreachable store is an error that refuses the command, never an empty
    membership, and the service never creates the bucket. The policy-plane
    writer of this projection is the project membership service of
    [ADR 0120](./0120-project-membership-is-an-event-sourced-policy-plane-capability.md),
    which creates the bucket and keeps it from membership events. A project
    whose first administrator has not been established has no administrators.
    Until an automatic bootstrap exists, an operator names the first
    administrator with the membership service's `establish` subcommand
    (ADR 0120), sent as the service principal.
  - A static `--project-admin project=principal` list is an explicit local-dev
    fallback behind `--static-project-admins`. It is off by default and the
    service refuses `--project-admin` without the flag.
  - The person a request acts as is the signed-in person, never a value the
    browser sends. The Console's server bridge asks the Console relay's
    `POST /auth/session`, forwarding only the relay's session cookie, and
    addresses the vault as the principal the relay returns. It asks on every
    request, so a sign-out takes effect at once, and a request with no signed-in
    person is refused with 401 `SIGNED_OUT` before it reaches NATS. A fixed
    principal (`TROGONAI_AGENT_VAULT_PRINCIPAL_ID`) remains only as an explicit
    local-dev override and cannot be combined with the session lookup.
- An **Agent Session** may request use only under a live grant naming its own
  agent.

### 9. Trusted use and payments ship as ports

The Trusted Fill, Sandbox Binding, Card Capture and Payment Processor
integrations are ports in the service crate. The service ships the processor
loops that consume started attempts and reserved cards, call the port, and
append the outcome; it ships in-memory fakes behind a `fake-processors` feature
for tests and local runs. Production adapters (the browser fill runtime, the
sandbox lease binder, a payment processor) are separate later changes that
implement those ports without touching the domain.

The sandbox side of the Sandbox Binding port lives in the sandbox egress proxy,
behind its `vault-binding` feature, because the registry of sentinels and real
values is in that process and the secret is never copied out of it. The vault
adapter requests on `agent_vault.processor.sandbox_binding.Bind` with the secret
reference, variable name, session id and idempotency key, and never a value.
Each lease has its own proxy, and each subscribes without a queue group: the
proxy whose lease serves that session reads the value through the secret store,
adds a masked binding to its registry while it runs, and replies `Bound` with
its lease id. Other proxies stay silent, so a session nobody serves times out
and the vault records `LeaseUnavailable`. A secret that cannot be read is
`SecretUnavailable`. A repeat of one idempotency key returns the same answer,
reads no secret and registers nothing more. The inject hosts come from the lease
owner's configuration, never from the request, so a requester cannot widen where
the real value is sent. The binding applies to connections opened and requests
made after it. The sentinel reaches a process by its environment: the proxy
answers `sandbox.egress.runtime_env.{lease_id}` with the sentinels of its runtime
bindings, and a worker layers them into the environment of every command it
starts in the lease afterwards, over the lease's start environment and under the
command's own. The subprocess worker does this for terminals and the Docker
worker for synchronous, detached and supervised commands and terminals, through
one shared helper. Paths with no proxy daemon that serves the subject (policy
exec, the actor agent, Proxmox, Firecracker, the API-exec providers) do not ask,
and the proxy README lists each with its reason. A process that is already running keeps the environment it
started with and never sees the binding. That channel carries sentinels only:
its type is built from sentinels and decoding refuses any value that is not
sentinel-shaped, so the real value cannot travel on it. The proxy daemon serves
the responder only when configured with `EGRESS_PROXY_VAULT_BINDING_*`, which the
subprocess worker passes when it is configured with the vault NATS server, the
OpenBao address and the name of the variable holding the token (the token goes by
environment only), and the owner sets `spec.vault_binding` on the lease.
The binding pairs a session ID with a nonempty list of destinations
covered by the lease's network policy. Commands cannot change either value.
Reusing a named lease requires the same binding. A fork cannot inherit
a binding because two proxies would answer for one session.
If the configured responder cannot start, the lease fails. The responder
needs the `vault-binding` cargo feature,
off by default so that sidecars that do not serve the vault do not link the
contract and the secret store client.

### 10. A claim event makes each external effect idempotent

A processor never calls a port from a bare read of the projection. It first
appends a claim event to the stream it works on, with a `StreamUnchanged`
precondition: `VaultUseAttemptDispatched` on the attempt stream and
`PaymentCardEffectDispatched` on the item stream (card tokenize, verify and
forget, and the replacement tokenize and forget). Each claim carries a `dispatch_id` (the processor instance) and a
claim number. Only the instance whose append wins calls the port; a loser
re-decides, is refused, and skips.

The port call carries an idempotency key derived from the stream, not from the
instance: `agent-vault:attempt:<attempt id>` for a charge or a sandbox bind and
`agent-vault:item:<item id>:<effect>` for a card effect (a card replacement
adds its sequence, `agent-vault:item:<item id>:replacement:<n>:<effect>`). A claimed effect with
no outcome after the claim timeout (60 seconds, measured by the service, since
the domain holds no clock) is claimed again by the next instance with the next
claim number and the same key, so a provider that honours the key charges once.
The first claim stays authoritative until then. Once an attempt is claimed, the
grant and item pre-checks are not repeated: the attempt was judged when it was
claimed and is finished, not re-judged. A `Complete*` command still refuses a
second outcome.

Login sign-in and contact fill carry no key: they have no external effect that
a repeat could duplicate.

### 11. The projection is persisted with its read position

The service projection is saved as one value in the `AGENT_VAULT_PROJECTION`
key-value bucket, created by `provision`, holding the read models and the
checkpoint (the last applied stream sequence) together. One put is atomic, so a
value is always consistent with its own checkpoint. A restart loads it and
replays only the events after the checkpoint. A missing, unreadable or
version-mismatched value, or a checkpoint ahead of the stream, falls back to a
full replay. The value is gzip-compressed JSON and a bucket value is capped near
1 MiB; a save that does not fit is logged and skipped, which leaves replay as
the fallback. Decider snapshots stay off: each stream holds a handful of events,
so replaying one costs less than reading and writing a snapshot.

### 12. Secrets are stored under their own source kind

The Secret Store entries for login passwords and environment secrets use the
credential identity source kind `agent_vault` (`CREDENTIAL_SOURCE_AGENT_VAULT =
18`), added for this product. They do not borrow another kind's slot, so the
credential tooling that lists by source kind tells them apart.

## Consequences

- Every add touches two streams, so an add that fails between admission and
  reservation leaves an admitted item with no item stream. The service
  releases the admission on that path; a sweep that releases admissions with
  no reserved item covers a crash in between.
- The vault stream serializes all membership changes for one person's vault.
  That is a deliberate contention point, sized for a person's write rate, not
  for bulk import (out of scope).
- Evidence-carrying commands accept a bounded stale-read window that the
  processor re-check closes before any trusted use.
- The attempt and item streams gain two claim events, one per effect owner. A
  charge or a bind that dies between claim and outcome waits out the timeout
  before another instance takes it over.
- The research model gains two vault-stream events. The event model documents
  remain the reference for everything else.
