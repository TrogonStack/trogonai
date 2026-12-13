# Replay

`DurableNats.Replay` re-runs a stored workflow with the code currently in the
registry. It reads the root promise and the journal, then checks each context
call against the recorded children. It does not settle a child, create a
promise, suspend a task, or publish a delivery.

## Read-only transport

`DurableNats.Replay.ReadOnly.wrap/2` is the network-level boundary for replay.
Only `promise.get` and `promise.search` reach the wrapped provider. Every other
request returns

```elixir
{:error, %DurableNats.Replay.WriteAttemptError{operation: operation}}
```

before the provider is called. `Replay.replay/4` and
`Replay.replay_pending/4` install this wrapper on the client they pass to the
replayed function.

The optional `:spy` function observes each request offered to the wrapper. It
receives the operation name and request data, including requests rejected as
writes. A spy can therefore count both the reads that reached the provider and
the write attempts that did not.

```elixir
parent = self()

spy = fn operation, _data ->
  send(parent, {:replay_request, operation})
end

{:ok, report} =
  DurableNats.Replay.replay(client, registry, "order-1", spy: spy)
```

## Ambient authority

The read-only wrapper is not a process sandbox. The replayed function runs in
the caller's process with the caller's ambient authority. It can still use a
captured client, open a network connection, write a file, or send a process
message. Only requests made through the wrapped replay client are blocked.

Pass the same client used for replay to the function and keep other write-capable
clients out of its closure when replay must stay read-only. Replay reports the
function's return value or exception; it cannot classify an out-of-band side
effect as a replay write.

## Corrupt protected Values

In a protected origin, replay authenticates and decrypts every stored Value it
reads. A root param, settled root value, or child value that cannot be
authenticated or decrypted produces:

```elixir
{:corrupt, %DurableNats.Replay.Corrupt{type: type, reason: reason}}
```

`type` is the stable protection error name, such as `"AuthenticationFailed"`
or `"KeyNotFound"`, and `reason` is its stable reason atom. The corrupt outcome
contains no plaintext, ciphertext, alias, or raw crypto error. Batch replay
continues with the next run, increments `counts.corrupt`, and makes
`safe_to_deploy` false.

Protected reports and summaries keep typed values for the authorized
in-process caller. `inspect/2`, `to_string/1`, and JSON encoding redact those
values and any protected failures before rendering. Timeout and cancellation
lifecycle settlements are not decoded as protected Values.

A replay that cannot decode stored data returns
`{:error, {:decode_error, exception}}` when the failure is not classified as
protected corruption. For example, reading a protected Value without the
protection configuration returns `{:decode_error,
%DurableNats.UnsupportedEnvelope{reason: :protection_not_configured}}`.
Registry and provider failures keep their own `{:error, reason}` shape.

## Rules and tests

| Rule | Test |
| --- | --- |
| The wrapper admits reads and rejects writes before the provider | `the wrapper admits reads and rejects writes before the provider` |
| Replay spies every provider call and uses only reads | `replay spies every provider call and uses only reads` |
| A write through the replay client fails | `a write through the replay client fails` |
| A captured client keeps ambient authority | `a captured client keeps the caller's ambient authority` |
