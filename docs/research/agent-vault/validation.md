# Agent Vault event model validation

## Completeness

### Role coverage

| Role | Swimlane | Commands | Read models | Scenarios |
| --- | --- | --- | --- | --- |
| Vault Owner | yes | open, add, replace, hint, disable, enable, destroy, grant, revoke | VaultItemList, VaultItemDetail, VaultUseGrantList | yes |
| Project Administrator | yes | revoke grant, close vault | VaultUseGrantList, AgentVaultSummary | yes |
| Agent Session | yes | RequestVaultItemUse | VaultUseAttemptView | yes |
| Secret Store | todo | store, abort, destroy material | VaultUseTodo | yes |
| Trusted Fill Processor | worker built | complete login and contact use | VaultUseTodo | yes |
| Sandbox Binding Processor | todo | complete env bind | VaultUseTodo | yes |
| Card Capture Processor | todo | tokenize | VaultUseTodo | yes |
| Payment Processor | todo | verify and charge | VaultUseTodo | yes |

### Field traceability

| Field | Origin | Destination |
| --- | --- | --- |
| vault_id | OpenAgentVault / system mint | all vault and item events, list views |
| item_id | add commands / system mint | item events, grants, attempts, list views |
| profile_id | add login/card/contact | item events, detail view join |
| websites | AddLogin | LoginReserved, list/detail, login use matcher |
| variable_name | AddEnvironmentSecret | EnvironmentSecretReserved, uniqueness model, bind event |
| secret_ref | Secret Store | VaultItemSecretStored / Replaced, custody only |
| usage_hint | add or revise hint | HintRevised / reserved metadata, list/detail |
| grant_id | GrantVaultUse | grant events, attempt start |
| attempt_id | RequestVaultItemUse | attempt events, attempt view |
| last_four, expiry | Payment Processor | PaymentCardTokenized, card list row |
| password, env value, PAN, CVV | owner command only | Secret Store or Payment Processor; never events or views |

Tab counts are calculated in `AgentVaultSummary` and `VaultItemList`. They are
not events.

### Workflow contracts

1. Open vault → `AgentVaultOpened`. Later adds require an open vault.
2. Reserve item → kind-specific reserved event. Secret write or card
   tokenization may start.
3. Store or tokenize → secret ref or processor token exists. Activation may
   start.
4. Activate → item is usable. Grants may be issued.
5. Grant → agent may request use.
6. Attempt start → processor performs trusted use.
7. Use outcome → attempt view updates. Agent learns only the outcome.

### Gaps accepted for this model

- Password-manager import is out of scope.
- Exact contact profile fields are deferred to product design; the model only
  requires a mutable `profile_id`.
- Asynchronous payment settlement webhooks can be added later as translations
  onto `PaymentCardCharged` / `PaymentCardChargeFailed`.
- Uniqueness of websites per login is not required; one login may name several
  websites.

No command input that must be remembered is missing from events or the mutable
profile. Secret inputs are remembered only as store or processor refs.

## Validation report

### Checks

- Events are past-tense facts.
- Secret values are absent from events.
- PII is referenced by `profile_id`.
- Commands have role attribution.
- Each command has its own decision state.
- Read models are separate from command state.
- Failure and compensation paths exist: write abort, card reject, use failure,
  grant revoke, destroy.
- Streams do not write each other.

### Warnings

1. Card `last_four` and expiry are display metadata derived by the processor.
   They are recorded as facts of tokenization, not as a live calculation.
2. `variable_name` uniqueness is enforced from the
   `LiveEnvironmentSecretNames` projection at command time. Two concurrent
   adds of the same name need a uniqueness reservation in implementation.
3. Trusted fill sign-in and contact fill are implemented by
   `trogon-agent-vault-trusted-fill-worker` (Chrome DevTools Protocol, origin
   checked before typing, a shared NATS KV ledger so a key types once across
   workers and restarts). A contact item names no website, so the
   use request supplies the origin; it is validated, recorded on the attempt and
   sent as `allowed_origin`, and a contact use without one is refused. Sandbox bind is
   specified, not implemented.
4. Payment processor integration is specified, not implemented.
5. Conway team ownership was skipped; system boundaries are recorded instead.

### Verdict

**PASS WITH WARNINGS**

The model is ready to drive ADR 0119 and later implementation. It is not a
claim that the product exists. Warnings 3 and 4 are delivery gaps, not model
holes. Warning 2 must be designed before concurrent env-secret adds ship.

Delivery notes on identity and administration:

- Project administrator membership is written by the project membership
  service (ADR 0120), which keeps the `PROJECT_MEMBERSHIPS` projection the
  service reads live and fails closed on. A project's first administrator is
  established by a service principal; the process that applies
  `ProjectCreated` and calls it does not exist yet, because the projects domain
  records no creator (ADR 0069 would carry the actor in the event envelope).
  Until then an operator runs `trogon-project-membership-service establish
  --project <id> --administrator <principal> --service-principal <id>` with
  NATS credentials allowed to publish as that service principal; the command
  prints established, already established, or the refusal reason.
- The Console takes the person from the relay session, not from configuration.
  A fixed principal is a local-dev override only.

Ready for implementation after ADR 0119 accepts the stream names, PII split,
and trusted-use paths.
