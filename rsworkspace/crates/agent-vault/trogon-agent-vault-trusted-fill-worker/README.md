# trogon-agent-vault-trusted-fill-worker

Answers Agent Vault trusted-fill sign-in requests on
`agent_vault.processor.trusted_fill.Execute` (queue group
`agent-vault-trusted-fill-worker`). The contract is
`proto/trogonai/agent_vault/processor/v1alpha1/trusted_fill.proto`; the client
is `trogon-agent-vault-service`'s `adapters::trusted_fill`.

## How a sign-in runs

1. Validate the request.
2. Locate the page: the session id is the page's DevTools target id, mapped to
   `--browser-endpoint` (`ws://127.0.0.1:9222/devtools/page/{session}`).
3. Check the page's origin from `Page.getNavigationHistory`. A mismatch with the
   allowed origin (`https://<website>`, or the request's `allowed_origin`)
   refuses before the secret is read or anything typed.
4. Read the password (`SecretRef` and `secret_version`) as a `SecretString`,
   which zeroizes its buffer when the last copy drops.
5. Focus the username field, type with `Input.insertText`, re-check the origin,
   focus the password field, re-check, type, press Enter.
6. Poll until the login form is gone (success) or the settle time ends
   (`credentials_rejected`). The browser's error page is `site_unreachable`.

The password appears only in `Input.insertText`, never in `Runtime.evaluate`.

## How a contact fill runs

The request carries the contact's name, email, phone and structured postal address, the session,
an idempotency key, a required `allowed_origin` and an optional `submit`.

1. Validate, locate the page and check the origin, as for a sign-in.
2. Probe the page, with constant scripts that carry no value, for the field
   marked with each autocomplete token of a value the contact holds: `name`,
   `email`, `tel`, `address-line1`, `address-line2`, `address-line3`,
   `address-level2` (city), `address-level1` (region), `postal-code` and
   `country` (then `country-name`). Each must match exactly once among the visible, editable
   inputs and textareas. A missing or ambiguous field refuses before anything is
   typed.
3. For each value: focus its field, re-check the origin, type with
   `Input.insertText`.
4. Press Enter only when `submit` is true.

The values are personal data and never logged. Empty address parts are not
filled. The country is an ISO 3166-1 alpha-2 code, typed as the code into
`country` and as its English name into `country-name`.

## The idempotency ledger

`KvLedger` keeps one entry per key in the `AGENT_VAULT_TRUSTED_FILL_LEDGER` KV
bucket (created with a time limit when missing, `--ledger-ttl-seconds`, 24 hours
by default). A worker claims the key with a KV create, which fails when the key
exists, so of two workers racing on a key one types. The claim is replaced by the
final outcome and a repeat returns it, across workers and restarts. A claim
older than `--in-progress-seconds` (5 minutes) is a worker that died mid fill: it
is reported as `fill_incomplete` and never retyped automatically. A refusal
before anything was typed deletes the claim and may be retried. If the bucket is
unreachable nothing is typed. `MemoryLedger` is the in-process version for tests.

## Limits

- A contact item names no website, so the origin comes from the use request,
  and the service refuses a contact use that has none. The service never sets
  `submit`: the use request has no such flag.
- A copy of a value in the WebSocket library's buffers is not zeroed.
- An origin refusal reaches the service as `fill_incomplete` because the wire
  enum has no origin reason.

## Tests

`cargo test -p trogon-agent-vault-trusted-fill-worker` runs unit tests, a fake
DevTools server and NATS tests (two workers racing on one key, a restart, a
stale claim, and a secret written through the vault's `CredentialSecretStore`
over the in-memory store). `TROGONAI_REQUIRE_CHROME=1` also runs a real
headless Chrome against a local login and contact page (`TROGONAI_CHROME` overrides the
binary); without it that test skips with a message.
