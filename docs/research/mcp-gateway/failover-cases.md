# Proving MCP failover without a second send

These proposed acceptance cases test [session recovery](./session-recovery.md)
through the managed route. The [existing executor tests](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/rsworkspace/crates/connector/trogon-connector-relay/src/execution/journaled_mcp/tests.rs#L573-L785)
cover replay and lost acknowledgements with controlled dependencies.
The missing evidence is what a second process can actually observe after
the first one disappears.

## Make a duplicate observable

Use two bridge replicas and two relay workers with independent process
lifetimes. Connect both workers to the same replicated journal and audit
stream. Use an isolated HTTP provider whose test tool increments a durable
counter on every invocation, even for identical inputs. Provider-side
deduplication would hide a second send.

Count incoming `tools/call` requests separately from committed increments,
protocol setup, discovery and audit delivery. Record the receipt phase and
what each client received. Use explicit barriers at journal and provider
boundaries so the test can select the failure point without timing guesses.

Start each case with a fresh grant and invocation. First prove an uninterrupted
call increments once and returns a result. Reset the fixture. Keep the same
invocation identity throughout each failure and recovery sequence. A status
read must not invoke the tool.

## Interrupt the original owner

Each row assumes the indicated transition is durable. Check totals after
reconnection, reconciliation and any delayed completions. Count only the
test tool in the sends column.

| Failure point | Total sends | Total increments | Expected evidence |
| --- | ---: | ---: | --- |
| Stop the relay after claim, before acceptance | 0 | 0 | Fence the owner and record `NOT_SENT`. No credential was acquired. |
| Stop after audit acceptance, before send intent | 0 | 0 | Reconcile acceptance and prove no intent committed before recording `NOT_SENT`. |
| Commit send intent but drop the acknowledgement before the worker can write | 0 | 0 | No replacement send. Recover as unknown after fencing the worker. |
| Stop the worker after it receives intent acknowledgement but before its first write | 0 | 0 | The journal cannot distinguish this crash from a lost response. Recover as unknown. |
| Commit the provider increment, then drop the response and stop the worker | 1 | 1 | Report unknown without a definitive terminal receipt. Never return a fabricated success. |
| Stop the HTTP bridge after durable completion but before client delivery | 1 | 1 | The original completion remains discoverable by an authorized reader. No response body is replayed. |

The fixture knows whether the provider incremented. Recovery must use only
the evidence available to the deployed system. The unknown cases deliberately
produce the same status despite different counter values.

## Exercise independent failures

- **Bridge loss during a live send.** Hold the provider reply, stop only the
  bridge and reconnect through its peer. Release the reply. The original
  relay can complete once. The new transport must receive no unsolicited
  result, even when it reuses the JSON-RPC request ID.
- **Competing workers.** Deliver the same valid invocation to both workers
  concurrently. Require one durable claim winner, one send and one increment.
- **Stale worker.** Pause the original worker before intent. Fence it,
  reconcile the receipt as `NOT_SENT`, then resume the worker. Its stale
  transition must fail. Require zero sends and zero increments.
- **Revocation during reconnect.** Withdraw permission and wait for both
  replicas to observe it. The new catalog omits the tool. A different
  principal cannot retrieve the receipt, and a new grant cannot inherit it.
- **Audit outage.** Stop completion publication after a durable terminal
  write. Restore delivery and require a single logical completion under the
  original event identity. Only the audit append may repeat.
- **Journal rollback.** Restore an older snapshot in the isolated fixture.
  Follow the [restore procedure](../../reference/connector-relay-recovery.md#renewal-pruning-and-restoration).
  Old grants and workers must stay fenced even if a consumed ID appears
  absent. If the independent epoch cannot be verified, admission stays closed.

Before enabling failover, require every case to pass and record the build, profile,
failure point, observed phase sequence, send count, increment count and
client-visible outcome. Exclude payloads and credentials as required by the
[invocation audit proposal](./invocation-audit.md).
