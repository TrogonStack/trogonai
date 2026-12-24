# Where a local guarantee stops

[Documentation](../README.md) · Illustrative examples for the [architecture](architecture.md)

## A contribution can be an argument

The [OpenGoat board](https://opengoat.com/pnp/board) illustrates a useful division of labor. The [reviewed contributor client](https://github.com/open-goat/homebrew-tap/releases/tag/og-v2.3.29) supports proposing a question and submitting child statements with a Lean implication. An owner may accept a suggestion. A checker can establish that the proposed children would suffice before anyone proves them. A worker can then take one question, return a proof or a refutation, report a dead end or split the work again.

For example, proving both `x ≤ y` and `y ≤ x` establishes equality for natural numbers. The theorem combining the inequalities can be checked before either inequality is known for the values at hand. The application still needs both facts. A report that labels the parent proved as soon as the split checks is wrong.

For this project, a work package would carry the statement, pinned subject, allowed files and tools, dependencies, previous attempts, acceptance method and budget. Workers could contribute a model, proof, scenario, trace, implementation binding or independent review. An automated checker should verify the exact submitted bytes. A note remains research context. A receipt confirms intake. A verdict must state what was checked.

## Schedule removal

| Given | When | Then | Suitable evidence |
| --- | --- | --- | --- |
| A removed schedule on a retained stream | Later well-formed events replay and a resume is requested | The lifecycle remains deleted and the command rejects resume | [Scheduler proof](../../../scheduler-proof/README.md) within its projection and assumptions |
| A paused incomplete schedule | Its owner resumes it | One correctly encoded resume event is possible | Positive control for an implementation that might reject everything |
| Two ordered command streams | Their commands interleave | Every enumerated execution preserves the asserted lifecycle and replay properties | [Hydro scenarios](../../../hydro-verification/tests/decisions.rs) |
| A writer holds an old revision | Removal commits before the stale append | The old guard must conflict | [Store contract](../../../decider-store-contract/README.md) plus actual binding and adapter evidence |
| An occurrence was already dispatched | Removal commits before the worker acts | We do not know whether this effect must be suppressed | Domain decision and a separate worker protocol |

An expert should decide what removal promises for dispatched work. Continue the lifecycle investigation independently. An old worker may be unable to settle a promise but still capable of calling an external service.

## Cancelled orders

Assume the proposed guarantee begins when cancellation is confirmed and covers physical handoff of every parcel. Ask the domain owner to confirm these meanings.

Suppose the order Decider rejects every new shipment after cancellation. A warehouse might already have read an authorization, checked an active order and queued the release. Cancellation can commit between the check and physical handoff. A perfect replay of the order stream cannot prevent that race.

A possible split requires an exclusive release permit, closure of new issuance before confirmation, reconciliation of every outstanding permit and enforcement at every handoff. A proof must cover a previously issued permit, a concurrently requested permit and any bypass such as manual release. A timeout alone cannot establish revocation. Add a warehouse with a manual process and the earlier coverage argument needs review. The order Decider theorem might still apply unchanged.

## A charge with a missing reply

Use a synthetic provider with an independent ledger. For this exercise assume one authorized full charge. A worker sends the request. The provider commits it. The worker crashes before the stream or child promise records success. A new worker sees no local result and retries. A fresh key could charge the customer again.

Ask separate workers to establish the Decider's authorization rule, storage append behavior, workflow task ownership and provider identity rule. Test recovery inside and outside the provider's duplicate protection window. Resume the stale worker. Withhold lookup replies. Check the actual external ledger as well as local event and promise counts.

A stable operation identity, compatible payload, sufficient retention and reconciliation of uncertain outcomes are application obligations. A delayed request may still arrive after a lookup. Until the provider can rule out the first operation or safely deduplicate a retry, preserve uncertainty. Require a normal successful charge as a positive control and a deliberately broken fresh-key retry as a negative control.

These examples are proposals for validation. They describe neither deployed integrations nor observed product defects.
