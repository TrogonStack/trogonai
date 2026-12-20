# trogon-agent-vault-trusted-fill-worker

Answers Agent Vault trusted-fill sign-in requests on
`agent_vault.processor.trusted_fill.Execute` (queue group
`agent-vault-trusted-fill-worker`). The contract is
`proto/trogonai/agent_vault/processor/v1alpha1/trusted_fill.proto`; the client
is `trogon-agent-vault-service`'s `adapters::trusted_fill`.

## How a sign-in runs

1. Validate the request. Contact fill is not supported and fails `fill_incomplete`.
2. Locate the page: the session id is the page's DevTools target id, mapped to
   `--browser-endpoint` (`ws://127.0.0.1:9222/devtools/page/{session}`).
3. Check the page's origin from `Page.getNavigationHistory`. A mismatch with the
   allowed origin (`https://<website>`, or the request's `allowed_origin`)
   refuses before the secret is read or anything typed.
4. Read the password (`SecretRef` and `secret_version`) into a zeroizing buffer.
5. Focus the username field, type with `Input.insertText`, re-check the origin,
   focus the password field, re-check, type, press Enter.
6. Poll until the login form is gone (success) or the settle time ends
   (`credentials_rejected`). The browser's error page is `site_unreachable`.

The password appears only in `Input.insertText`, never in `Runtime.evaluate`.

## Limits

- The idempotency ledger is in process (15 minute time limit, 4096 entries).
  Only final outcomes are kept; refusals before typing may be retried. A restart
  or another worker instance forgets it.
- A copy of the password in the WebSocket library's buffers is not zeroed, and
  the Secret Store's `SecretString` is not zeroizing, so it is copied.
- An origin refusal reaches the service as `fill_incomplete` because the wire
  enum has no origin reason.

## Tests

`cargo test -p trogon-agent-vault-trusted-fill-worker` runs unit tests, a fake
DevTools server and a NATS test. `TROGONAI_REQUIRE_CHROME=1` also runs a real
headless Chrome against a local login page (`TROGONAI_CHROME` overrides the
binary); without it that test skips with a message.
