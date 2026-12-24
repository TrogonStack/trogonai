# Recover an interrupted payment

A booking reserves a seat and calls a payment provider. The worker disappears
before recording the receipt. **Look up the original charge before retrying it
or releasing the seat.** Durable settlement records what the workflow knows.
Only the provider can confirm whether it accepted a payment whose response
was lost.

## Give each charge a stable key

Before dispatch, save the key with the payment ID, provider account, amount
and currency. Send it as the provider's idempotency key. Check how long the
provider retains keys and how to look up a payment if the response is lost.
If a payment can span multiple workflow runs, persist its identity independently
of the run.

- In Rust, call `ctx.provider_key()` inside the charge child and send
  `key.as_str()`. The [key](../sdks/rust/durable-nats-sdk/src/provider.rs)
  includes the origin, root run ID and executing child ID in its digest.
  On interruption, the parent can reconstruct it with
  `ctx.provider_key_for_step(&child_id)`. Pass that key to the lookup step.
  Calling `ctx.provider_key()` inside the lookup would identify a different operation.
- In TypeScript, Python and Elixir, pass an application key to both steps.
  The booking examples use `<run>/charge` for one charge per run. In production,
  encode the origin, run and logical operation unambiguously. Give each
  installment its own stable identifier.

Keep the key across attempts and worker replacement. Never derive it from a
retry count, worker identity or clock. Give a release or refund its own key.

## Configure the charge handler

All four SDKs assume a registered function is safe to repeat by default.
For a charge that requires reconciliation, configure both interruption handling
and application retries. Disable automatic retries in the payment client too.

| SDK | Registration | What the parent handles |
| --- | --- | --- |
| Rust | `client.register_with_options("charge", charge, RegistrationOptions::new().not_idempotent().retry_policy(RetryPolicy::no_retry()))` | `ClientError::Interrupted { child_id }` |
| TypeScript | `client.register("charge", charge, { idempotent: false, retry: new Never() })` | `InterruptedError` with `childId` |
| Python | `worker.register("charge", charge, idempotent=False, retry=NeverRetry())` | `EffectInterruptedError` with `child_id` |
| Elixir | `%{"charge" => {charge, idempotent: false, retry: DurableNats.RetryPolicy.never()}}` | `{:error, %DurableNats.InterruptedError{child_id: id}}` |

Keep the provider call in a separate child. In TypeScript, use an ordinary or
async function for the effect because generators resume workflow logic. In
Elixir, dispatch the registered function with `Context.run(ctx, "charge", args)`.
Keep replacements within the supported [worker affinity contract](compatibility.md#worker-affinity-is-a-separate-contract).

On recovery, a recorded child result can survive a lost acknowledgement.
For a non-idempotent child with an unfinished attempt, the SDK checks the
pending inline child or queued task's `<child>/inflight/<n>` marker and
reports [an interruption](replay-semantics.md#interrupted-effects) through
`workflow:error=interrupted`. The marker can precede the provider call.
A timeout **returned by the payment client** can instead count as an
application failure and trigger the configured retry policy. Reconcile either
case when the provider outcome is uncertain.

## Reconcile in a separate read-only step

Query the provider with the original payment reference. Check the account,
key, amount and currency against the saved request before acting.

| Provider evidence | Booking decision |
| --- | --- |
| A matching charge committed | Reuse the receipt. Confirm the booking if still authorized. Otherwise reconcile a separate refund. |
| The provider confirms a final decline | Release the seat and end the booking. |
| The provider confirms the request was never accepted and cannot still commit | Release the seat or, if the booking is still authorized and the provider allows it, retry the identical request with the same key within the retention window. |
| Lookup timed out, returned a possibly stale miss or mismatched record, or the key expired without conclusive evidence | Keep the payment unresolved. Block automatic charges, refunds, seat releases and booking confirmation. |

Record unresolved payments where an operator can find them even after the
workflow ends. A replay reuses a recorded lookup result. Schedule a new
read-only step for fresh evidence, using the original charge key.
[Cancellation](cancellation.md) and workflow timeouts cannot establish whether
money moved. Preserve the terminal workflow result and track any needed
[compensation](compensation.md) separately. Reconcile an interrupted refund
by its own key before attempting it again.

## What the examples verify

The [Rust](../sdks/rust/durable-nats-sdk/tests/booking_compensation_test.rs),
[TypeScript](../sdks/ts/test/bookingCompensation.test.ts),
[Python](../sdks/python/tests/test_booking_compensation.py) and
[Elixir](../sdks/elixir/durable_nats_sdk/test/durable_nats/booking_compensation_test.exs)
booking tests each use a simulated provider. The Rust example also distinguishes
confirmed absence from an inconclusive lookup. It keeps the seat reserved
and returns `payment_unknown` with the original key. Run the
[recovery quickstart](../README.md#recover-an-order-on-a-replacement-worker)
to exercise real process replacement with a local inventory ledger.
The [Rust key tests](../sdks/rust/durable-nats-sdk/tests/provider_key_test.rs)
also exercise key stability across worker replacement. Verify the real
provider's retention and lookup guarantees before treating a missing receipt
as proof of absence.

## Retry safety for new APIs

Existing registration defaults stay unchanged for compatibility. New opt-in
effect APIs should require an explicit choice at registration.

- **Safe to repeat.** Allow replay and bounded retries, as for a read-only lookup.
- **Provider deduplicates.** Require a stable key and a documented retention
  window. Reconcile if the window expires or the request changes.
- **Reconciliation required.** Stop on uncertainty and require an authoritative
  lookup or operator decision before any further attempt.

Current SDKs leave this choice to the application. Use the controls above
and check provider guarantees before enabling a retry.
