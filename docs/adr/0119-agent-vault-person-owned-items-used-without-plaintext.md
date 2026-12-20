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

### 10. A claim event makes each external effect idempotent

A processor never calls a port from a bare read of the projection. It first
appends a claim event to the stream it works on, with a `StreamUnchanged`
precondition: `VaultUseAttemptDispatched` on the attempt stream and
`PaymentCardEffectDispatched` on the item stream (card tokenize, verify and
forget). Each claim carries a `dispatch_id` (the processor instance) and a
claim number. Only the instance whose append wins calls the port; a loser
re-decides, is refused, and skips.

The port call carries an idempotency key derived from the stream, not from the
instance: `agent-vault:attempt:<attempt id>` for a charge or a sandbox bind and
`agent-vault:item:<item id>:<effect>` for a card effect. A claimed effect with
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
