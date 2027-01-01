# Agent Vault event model

Domain: a person stores items an agent can use. The person manages the vault.
The agent requests use. Trusted processors apply the item. Secret values never
appear on events, read models, logs, or model context.

Envelope actor and times stay on the platform envelope
([ADR 0069](../../adr/0069-event-envelope-records-issuer-and-times.md)). Payloads
carry domain facts only.

## 1. Role catalog

### Human roles

1. **Vault Owner**: the person who owns the vault items.
   - Key actions: open vault, add login, add card, add contact, add environment
     secret, replace a secret, revise a hint, disable, enable, destroy, grant
     use, revoke a grant.
   - Cannot: read a saved secret value, grant another person's vault, charge a
     card except through a granted agent use.
   - Identity: the Console acts as the person signed in to the Console relay,
     resolved per request from the session cookie. Signed out means refused
     (401 `SIGNED_OUT`); the console shows a signed-out state.

2. **Project Administrator**: administers the custody project. Membership is
   read live from the policy plane's project membership projection on every
   check, with no cache, so removal is immediate and an unavailable source
   refuses the command. A static list exists only as a local-dev opt-in.
   - Key actions: revoke a use grant, close a vault that has no live items.
   - Cannot: read secret values, add items to a person's vault, create a use
     grant on the owner's behalf.

### System actors

1. **Agent Session** (internal): an admitted agent session.
   - Triggers: request use of a vault item that matches the current task.
   - Cannot: read secret values, grant itself access.

2. **Secret Store** (internal): OpenBao behind the secrets service.
   - Triggers: store, replace, or destroy secret material; return a `SecretRef`.

3. **Trusted Fill Processor** (internal): fills a login or contact into a
   browser or form without exposing values to the agent.
   - Triggers: complete or fail a sign-in or contact fill.

4. **Sandbox Binding Processor** (internal): binds an environment secret into
   a lease as a masked env var.
   - Triggers: bind succeeded or bind failed.

5. **Card Capture Processor** (internal): accepts typed, scanned, or uploaded
   card input and hands PAN/CVV to the payment processor. Capture images and
   PAN never enter the event stream.

6. **Payment Processor** (external): tokenizes a card, reports validity, and
   charges a token.
   - Communication: API responses, later webhooks if settlement is async.

## 2. Stream roots

| Stream | Identity | Lifetime |
| --- | --- | --- |
| AgentVault | `vault_id` | From open until close |
| VaultItem | `item_id` | From reserve until destroy |
| VaultUseGrant | `grant_id` | From grant until revoke |
| VaultUseAttempt | `attempt_id` | One use of one item |

Project id is the custody parent on every stream. It is not a stream root.

## 3. Events

Past-tense domain facts. No secret values. No PII payloads. Mutable profile
records hold usernames, contact fields, billing addresses, and display labels.
Events store the profile id.

### AgentVault

- `AgentVaultOpened`: `{ vault_id, project_id, owner_principal_id, identity_version }`
- `AgentVaultClosed`: `{ vault_id }`

### VaultItem lifecycle

- `LoginReserved`: `{ item_id, vault_id, profile_id, websites }`
- `PaymentCardReserved`: `{ item_id, vault_id, profile_id, capture_ref }`
- `ContactReserved`: `{ item_id, vault_id, profile_id }`
- `EnvironmentSecretReserved`: `{ item_id, vault_id, variable_name, label }`
- `VaultItemSecretStored`: `{ item_id, secret_ref, secret_version }`
- `VaultItemSecretReplaced`: `{ item_id, secret_ref, secret_version }`
- `PaymentCardTokenized`: `{ item_id, processor_token_ref, last_four, expiry_month, expiry_year }`
- `PaymentCardVerified`: `{ item_id, processor_token_ref }`
- `PaymentCardRejected`: `{ item_id, reason }`
- `VaultItemActivated`: `{ item_id }`
- `VaultItemHintRevised`: `{ item_id, usage_hint }`
- `PaymentCardReplacementRequested`: `{ item_id, capture_ref, replacement_number }`
- `PaymentCardReplacementTokenized`: `{ item_id, replacement_number, processor_token_ref, last_four, expiry_month, expiry_year }`
- `PaymentCardReplacementVerified`: `{ item_id, replacement_number }`
- `PaymentCardReplacementFailed`: `{ item_id, replacement_number, reason }`
- `PaymentCardReplacementCompleted`: `{ item_id, replacement_number }`
- `VaultItemDisabled`: `{ item_id }`
- `VaultItemEnabled`: `{ item_id }`
- `VaultItemWriteAborted`: `{ item_id, reason }`
- `VaultItemDestructionScheduled`: `{ item_id }`
- `VaultItemDestroyed`: `{ item_id }`

`websites`, `variable_name`, `label`, `usage_hint`, `last_four`, and expiry are
matching or display metadata, not secret material. `capture_ref` is the opaque
handle the Card Capture Processor issued for the hosted capture; it is not the
PAN or CVV and is valid only at the processor. It sits on the reserve event so
the tokenize processor can resume after a restart without a side table. Username, cardholder name,
and contact fields stay in the mutable profile identified by `profile_id`.

### VaultUseGrant

- `VaultUseGranted`: `{ grant_id, vault_id, item_id, agent_id, use_kind, identity_version }`
- `VaultUseGrantRevoked`: `{ grant_id }`

`use_kind` is `login_sign_in`, `environment_bind`, `contact_fill`, or
`card_charge`.

### VaultUseAttempt

- `VaultUseAttemptStarted`: `{ attempt_id, grant_id, item_id, agent_id, project_id, session_id, use_kind, charge, origin }`
- `VaultUseAttemptDispatched`: `{ attempt_id, dispatch_id, claim_number }`
- `LoginSignedIn`: `{ attempt_id, item_id, website }`
- `LoginSignInFailed`: `{ attempt_id, item_id, reason }`
- `EnvironmentSecretBound`: `{ attempt_id, item_id, variable_name, lease_id }`
- `EnvironmentSecretBindFailed`: `{ attempt_id, item_id, reason }`
- `ContactFilled`: `{ attempt_id, item_id }`
- `ContactFillFailed`: `{ attempt_id, item_id, reason }`
- `PaymentCardCharged`: `{ attempt_id, item_id, processor_charge_ref, amount, currency }`
- `PaymentCardChargeFailed`: `{ attempt_id, item_id, reason }`

`VaultUseAttemptDispatched` is the claim a processor appends before it calls a
port. Claim numbers rise by one; the next claim is accepted only when the caller
has seen the current number, and a stale claim is refused. The attempt's
idempotency key is `agent-vault:attempt:<attempt_id>` for every claim.

`origin` on `VaultUseAttemptStarted` is the bare `scheme://host[:port]` the
agent asked a contact fill to run on. A contact use must carry it; a login use
may repeat its own origin; other uses refuse it. It is the worker's
`allowed_origin`.

`charge` on `VaultUseAttemptStarted` is the amount and currency the agent asked
to charge. It is present only for `card_charge` and absent for every other
`use_kind`, so the Payment Processor reads the amount from the attempt stream
and the outcome event repeats it.

## 4. Business rules

- A vault belongs to one owner and one custody project.
- An item belongs to one vault. Kind never changes.
- Secret values are write-only after save. Recovery is replace, never read-back.
- An environment secret `variable_name` is unique among live items in a vault.
- A login must name at least one website.
- A card is usable only after tokenization and verification.
- A card is replaced by a new capture on an active card, one replacement at a
  time. The new card is verified with the payment processor before it takes
  over; a decline keeps the old card and records a typed reason. The displaced token is forgotten before the replacement completes, and
  destruction waits for a pending replacement.
- Contact items store no secret material.
- Use requires an active grant for that agent, item, and use kind.
- Use requires an active item in an open vault.
- The agent never receives the secret, PAN, CVV, or filled field values.
- Destroy is allowed only after disable or after a failed write abort path.
- A vault closes only when it has no live items.
- ADR 0023 password-hash rule applies to TrogonAI account passwords, not to
  retrievable third-party login passwords.

## 5. Plot

### Open vault and add an environment secret

```text
AgentVaultOpened
  -> EnvironmentSecretReserved
    -> VaultItemSecretStored
      -> VaultItemActivated
```

Failure after reserve:

```text
EnvironmentSecretReserved
  -> VaultItemWriteAborted
    -> VaultItemDestroyed
```

### Add a login

```text
AgentVaultOpened
  -> LoginReserved
    -> VaultItemSecretStored
      -> VaultItemActivated
```

### Add a card

```text
PaymentCardReserved
  -> PaymentCardTokenized
    -> PaymentCardVerified
      -> VaultItemSecretStored   # processor token, not PAN
        -> VaultItemActivated
```

Replace a card (the card in use stays usable until the new one is tokenized):

```text
PaymentCardReplacementRequested
  -> PaymentCardEffectDispatched (replace_tokenize)
    -> PaymentCardReplacementTokenized
      -> PaymentCardEffectDispatched (replace_forget)
        -> PaymentCardReplacementCompleted
```

A refused capture ends with `PaymentCardReplacementFailed` and leaves the card
in use unchanged.

Rejected card:

```text
PaymentCardReserved
  -> PaymentCardTokenized
    -> PaymentCardRejected
      -> VaultItemWriteAborted
```

### Add contact info

```text
ContactReserved
  -> VaultItemActivated
```

### Grant and use

```text
VaultItemActivated
  -> VaultUseGranted
    -> VaultUseAttemptStarted
      -> LoginSignedIn
         or EnvironmentSecretBound
         or ContactFilled
         or PaymentCardCharged
```

Failed use:

```text
VaultUseAttemptStarted
  -> LoginSignInFailed
     or EnvironmentSecretBindFailed
     or ContactFillFailed
     or PaymentCardChargeFailed
```

### Lifecycle alternatives

```text
VaultItemActivated -> VaultItemHintRevised
VaultItemActivated -> VaultItemDisabled -> VaultItemEnabled
VaultItemDisabled  -> VaultItemDestructionScheduled -> VaultItemDestroyed
VaultUseGranted    -> VaultUseGrantRevoked
all items destroyed -> AgentVaultClosed
```

Replace a secret:

```text
VaultItemActivated -> VaultItemSecretReplaced
```

## 6. Storyboard

Swimlanes follow the role catalog.

### Vault Owner

**Vault list** (matches the screenshot jobs)

- Tabs: All, Logins, Payments, Contact info, Env secrets, with counts
- Search
- Add item: Login, Card, Contact info, Environment secret
- Row: display label, secondary line, kind icon
- Counts come from `VaultItemList`
- Secret values never appear

**New login**

- Fields: website, additional websites, username or email, password, hints
- Command: `AddLogin`
- After save, password is gone

**New card**

- Fields: capture or typed number, expiry, security code, name, nickname,
  optional billing address, hints
- Command: `AddPaymentCard`
- After save, PAN and CVV are gone; list may show last four and nickname

**New contact**

- Fields: profile fields the product later defines
- Command: `AddContact`

**New environment secret**

- Fields: variable name, optional label, secret value, hints
- Command: `AddEnvironmentSecret`

**Item detail**

- Metadata, hint, grant list, disable / enable / replace / destroy
- No reveal of secret values

**Grant use**

- Choose agent and use kind
- Command: `GrantVaultUse`

### Project Administrator

**Grant administration**

- List grants in the custody project
- Command: `RevokeVaultUseGrant`

**Vault close**

- Command: `CloseAgentVault` when no live items remain

### Agent Session

**Use request** (no secret form)

- Agent names the task need: website, env var, contact fill, or payment
- Command: `RequestVaultItemUse`
- Result shown to the agent: signed in, bound, filled, charged, or failed
- Values are absent from the result

### Processors

**Secret Store todo:** `*Reserved` or replace request → store material →
`VaultItemSecretStored` / `VaultItemSecretReplaced` or abort.

**Card Capture todo:** `PaymentCardReserved` plus capture → processor tokenize
→ `PaymentCardTokenized` then verify → `PaymentCardVerified` or
`PaymentCardRejected`.

**Trusted Fill todo:** `VaultUseAttemptStarted` with `login_sign_in` or
`contact_fill` → fill → success or failure event.

**Sandbox Binding todo:** `VaultUseAttemptStarted` with `environment_bind` →
masked env bind → `EnvironmentSecretBound` or fail.

**Payment Processor todo:** tokenize, verify, charge. Domain records only
refs, last four, expiry, amount, currency, and outcome.

## 7. Commands

Commands use verb + noun ([ADR 0014](../../adr/0014-command-and-query-naming.md)).

### Vault Owner

| Command | Input | Event |
| --- | --- | --- |
| `OpenAgentVault` | `project_id` | `AgentVaultOpened` |
| `AddLogin` | `vault_id`, `websites`, profile fields, `password`, `usage_hint` | `LoginReserved`; secret write follows |
| `AddPaymentCard` | `vault_id`, capture handle, profile fields, `usage_hint` | `PaymentCardReserved` |
| `AddContact` | `vault_id`, profile fields | `ContactReserved` then `VaultItemActivated` |
| `AddEnvironmentSecret` | `vault_id`, `variable_name`, `label`, `secret_value`, `usage_hint` | `EnvironmentSecretReserved` |
| `ReplaceVaultItemSecret` | `item_id`, new secret | `VaultItemSecretReplaced` |
| `ReplacePaymentCard` | `item_id`, new capture handle | `PaymentCardReplacementRequested` |
| `ReviseVaultItemHint` | `item_id`, `usage_hint` | `VaultItemHintRevised` |
| `DisableVaultItem` | `item_id` | `VaultItemDisabled` |
| `EnableVaultItem` | `item_id` | `VaultItemEnabled` |
| `DestroyVaultItem` | `item_id` | `VaultItemDestructionScheduled` |
| `GrantVaultUse` | `item_id`, `agent_id`, `use_kind` | `VaultUseGranted` |
| `RevokeVaultUseGrant` | `grant_id` | `VaultUseGrantRevoked` |

`AddLogin` and `AddEnvironmentSecret` accept plaintext only on the command.
The handler sends it to the Secret Store and never copies it onto an event.

### Project Administrator

| Command | Input | Event |
| --- | --- | --- |
| `RevokeVaultUseGrant` | `grant_id` | `VaultUseGrantRevoked` |
| `CloseAgentVault` | `vault_id` | `AgentVaultClosed` |

### Agent Session

| Command | Input | Event |
| --- | --- | --- |
| `RequestVaultItemUse` | `session_id`, `item_id` or matcher, `use_kind`, `charge` (card only) | `VaultUseAttemptStarted` |

### Processors

| Command | Actor | Event |
| --- | --- | --- |
| `StoreVaultItemSecret` | Secret Store | `VaultItemSecretStored` or `VaultItemWriteAborted` |
| `ActivateVaultItem` | Secret Store / contact path | `VaultItemActivated` |
| `TokenizePaymentCard` | Card Capture Processor | `PaymentCardTokenized` |
| `ClaimVaultUseAttempt` | Any processor | `VaultUseAttemptDispatched` |
| `ClaimPaymentCardEffect` | Card Capture / Payment Processor / Secret Store | `PaymentCardEffectDispatched` |
| `TokenizeReplacementCard` | Card Capture Processor | `PaymentCardReplacementTokenized` or `PaymentCardReplacementFailed` |
| `CompleteCardReplacement` | Payment Processor | `PaymentCardReplacementCompleted` |
| `RecordPaymentCardVerification` | Payment Processor | `PaymentCardVerified` or `PaymentCardRejected` |
| `CompleteLoginSignIn` | Trusted Fill Processor | `LoginSignedIn` or `LoginSignInFailed` |
| `CompleteEnvironmentSecretBind` | Sandbox Binding Processor | `EnvironmentSecretBound` or `EnvironmentSecretBindFailed` |
| `CompleteContactFill` | Trusted Fill Processor | `ContactFilled` or `ContactFillFailed` |
| `CompletePaymentCardCharge` | Payment Processor | `PaymentCardCharged` or `PaymentCardChargeFailed` |
| `CompleteVaultItemDestruction` | Secret Store | `VaultItemDestroyed` |

Processor todo pattern: a reserved item or started attempt is work. Success
appends the success fact. Failure appends the failure fact. Retry keeps the
same attempt or write identity.

Claim before act: before a port call, the processor appends the claim event
with a `StreamUnchanged` precondition. Only the winner calls the port, with an
idempotency key derived from the attempt (`agent-vault:attempt:<id>`) or the
item and effect (`agent-vault:item:<id>:<effect>`). A claim with no outcome
after the claim timeout (60 seconds in the service) is claimed again with the
same key. `PaymentCardEffectDispatched` is `{ item_id, effect, dispatch_id,
claim_number }` on the item stream, for tokenize, verify and forget, and for the
replacement tokenize and forget (key
`agent-vault:item:<id>:replacement:<n>:<effect>`).

## 8. Read models

Counts, status, and last-four display are projections, not events.

| Read model | Purpose | Source events |
| --- | --- | --- |
| `AgentVaultSummary` | Vault header and tab counts | vault and item lifecycle events |
| `VaultItemList` | Screenshot list and filters | reserve, activate, disable, destroy, hint, tokenize |
| `VaultItemDetail` | Item page without secrets | item events plus mutable profile |
| `VaultUseGrantList` | Who may use an item | grant and revoke |
| `VaultUseAttemptView` | Outcome of one use | attempt events |
| `LiveEnvironmentSecretNames` | Uniqueness of `variable_name` | env secret reserve, destroy |
| `VaultUseTodo` | Processor work queue | reserved items, started attempts |
| `VaultHistory` | Owner-visible audit timeline, newest first, paged | vault, item, grant and attempt events |

Times are not on events. The service stamps views from the store's recorded
time of each event: vault `created_at` and `updated_at`, item `created_at` and
`updated_at`, grant `granted_at` and `revoked_at`, attempt `started_at` and
`finished_at`. A history entry carries only the event kind, subject ids, use
kind, failure reason and `occurred_at`. Claim events are bookkeeping and stay
out of history.

`VaultItemList` joins `profile_id` to mutable metadata for username, contact
label, and card nickname. The join is a query concern. Events stay free of
those PII fields.

Secret values, PAN, and CVV are absent from every read model.

## 9. Boundaries

Conway team mapping is skipped: no team structure was given. System
boundaries still apply.

| System | Owns | Talks to others by |
| --- | --- | --- |
| Agent Vault | vault, item, grant, attempt metadata | events |
| Secret custody | secret material and `SecretRef` | store commands and refs |
| Trusted use | fill and bind execution | attempt events |
| Payments | tokenize, verify, charge | processor refs and outcomes |
| Mutable profiles | PII and labels | `profile_id` |

No stream writes another stream. Processors append to the stream they own
after reading events.

Credential vault streams remain a separate bounded context.

## 10. Stream design and command state

Each command folds only the state it needs. There is no shared aggregate
object.

```text
AddEnvironmentSecretState { vault_open, live_variable_names }
StoreVaultItemSecretState { item_id, kind, lifecycle }
ActivateVaultItemState { item_id, lifecycle, secret_stored, card_verified }
RequestVaultItemUseState { grant_active, item_active, vault_open, use_kind }
DestroyVaultItemState { item_id, lifecycle }
CloseAgentVaultState { vault_id, live_item_count }
GrantVaultUseState { item_active, owner_matches, existing_grant }
RevokeVaultUseGrantState { grant_id, grant_active }
```

State transitions for a secret-bearing item:

```text
(empty) -> Reserved -> SecretStored -> Active
Reserved -> WriteAborted -> Destroyed
Active -> Disabled -> Enabled
Disabled -> DestructionScheduled -> Destroyed
Active -> SecretReplaced (stays Active)
```

Contact item:

```text
(empty) -> Reserved -> Active
```

Card item:

```text
Reserved -> Tokenized -> Verified -> SecretStored -> Active
Tokenized -> Rejected -> WriteAborted
```

## 11. External translations

| External fact | Domain event |
| --- | --- |
| Processor returns token, last four, expiry | `PaymentCardTokenized` |
| Processor says card valid and active | `PaymentCardVerified` |
| Processor declines or finds card inactive | `PaymentCardRejected` |
| Processor charge succeeds | `PaymentCardCharged` |
| Processor charge fails | `PaymentCardChargeFailed` |
| Site accepts filled login | `LoginSignedIn` |
| Site rejects login or fill cannot complete | `LoginSignInFailed` |

Capture photos and processor raw bodies are not domain events.
