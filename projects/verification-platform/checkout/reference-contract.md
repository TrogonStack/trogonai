# Checkout reference integration contract

This contract is the owner-approved reference boundary for the verification
slice. It gives the fixture a complete, deterministic external contract without
changing the original Rust Decider. A vendor-specific integration must satisfy
this contract before it can be substituted for the reference provider.

## Provider messages

The provider adapter uses HTTPS JSON with these versioned message names.

- `checkout.authorize.request.v1`
- `checkout.capture.request.v1`
- `checkout.provider.result.v1`
- `checkout.provider.lookup.v1`

Every request contains `order_id`, `attempt_id`, `amount_minor`, `currency`,
`effect_key`, `operation` and `deadline`. Capture also contains the retained
`authorization_id`. The currency is an uppercase ISO-4217 code. The amount is a
positive integer in minor units.

`effect_key` is deterministic and operation-specific. It is the SHA-256 digest
of the UTF-8 string

```
checkout/v1/<order_id>/<attempt_id>/<operation>
```

The provider stores the first result under that key and returns the identical
result for every retry. Authorization and capture use different keys. A lookup
by key returns the stored result or `absent`, and never creates an effect.

The result contains `status`, `order_id`, `attempt_id`, `effect_key` and an
optional `provider_reference`. The allowed statuses are `authorized`,
`declined`, `captured` and `absent`. Malformed, mismatched or expired requests
are rejected without a provider effect.

## Database projection

The database is a rebuildable read model. It is never a Decider authority.

The reference PostgreSQL projection stores the same facts as the SQLite
projection in two tables.

- `checkout_projection_receipts` has the stream position, event ID, event type
  and encoded payload. Position and event ID are unique.
- `checkout_projection_payments` has the order ID, serialized state and the
  last applied stream position. The checkpoint references a receipt.

Applying one envelope runs in one transaction. The transaction validates the
stream ID, event type, encoded payload and retained predecessor, inserts the
receipt and updates the payment state and checkpoint atomically. Re-delivery of
the identical receipt is idempotent. A conflicting re-delivery, gap, wrong
stream or malformed payload rolls back and leaves the prior projection intact.

The projection can be dropped and rebuilt by replaying the retained JetStream
history in stream-position order.

## Qualification boundary

The reference provider and PostgreSQL service are local qualification fixtures.
They prove the declared wire and persistence contracts. They do not prove a
third-party provider's implementation or a production database deployment.
