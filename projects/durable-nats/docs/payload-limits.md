# Request payload limits

This guide records the request-side limits measured for workflow inputs, step
results, settlement values, and failures. It covers the two engine transports:
NATS JSON requests and Connect-RPC JSON over HTTP. The measurements are in
`tests/fixtures/payload-limits/measurements.json`; the live probes are in
`tests/payload_limits_test.rs`.

## Method and vocabulary

The value under test is the raw byte string placed in the protocol `Value.data`
field after standard base64 encoding. Each probe uses a fresh origin and the
same fixed-size identifiers. The encoded request size is the full NATS JSON
envelope or the full HTTP JSON request body, not just the value.

The broker configurations are:

| Name | NATS `max_payload` | State budget |
| --- | ---: | ---: |
| default | 1,048,576 bytes | 1,048,320 bytes |
| small | 32,768 bytes | 32,512 bytes |

The state budget is the broker `max_payload` minus 256 bytes for JetStream KV
write headers. The engine checks the serialized ordinary state against this
budget before saving. Host-owned timer migration metadata has a separate
budget, which is why a root can be chunked even when the ordinary state fits.

Every mutation row below has evidence label `measured`. Formula-derived values
are identified separately. A boundary is the largest raw value that received a
success reply and the smallest raw value that received the typed state refusal
in the measured run. The random outbox lease owner can change the serialized
state by a few bytes, so the live test compares state boundaries with a
64-byte tolerance. Transport boundaries and deterministic envelope sizes are
compared exactly.

### Refusal names used in the tables

- `state refusal (NATS)`: the request reached the engine. The reply has status
  400 and string `data` containing
  `resulting state of N bytes exceeds the M byte payload limit`.
- `state refusal (HTTP)`: HTTP 400, Connect code `invalid_argument`, and the
  same message.
- `transport refusal (NATS)`: the broker did not deliver the request and the
  engine sent no reply. The caller sees a timeout, not a typed error.
- `transport refusal (HTTP)`: HTTP 429, Connect code `resource_exhausted`, and
  message `request body size exceeds limit 4194304`.

The state refusal names the observed state size and the limit without echoing
the value. The HTTP transport refusal names the limit but not the observed body
size because the HTTP library rejects the body before the service sees it.

## Mutation limits

The encoded sizes use the fixture's fixed origin, promise ID, and child ID.
Different identifiers, tags, headers, or additional values change the encoded
size and the state size.

### Default broker

| Mutation | Transport | Broker `max_payload` | Largest accepted raw | Largest accepted encoded | Smallest refused raw | Smallest refused encoded | Caller sees | State changed | Evidence |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |
| `promise.create param` | NATS | 1,048,576 | 785,580 | 1,047,687 | 785,581 | 1,047,691 | state refusal (NATS) | no | measured |
| `promise.create param` | HTTP | 1,048,576 | 785,580 | 1,047,569 | 785,581 | 1,047,573 | state refusal (HTTP) | no | measured |
| `promise.settle resolved value` | NATS | 1,048,576 | 785,841 | 1,048,018 | 785,842 | 1,048,022 | state refusal (NATS) | no | measured |
| `promise.settle resolved value` | HTTP | 1,048,576 | 785,850 | 1,047,912 | 785,851 | 1,047,916 | state refusal (HTTP) | no | measured |
| `promise.settle rejected value` | NATS | 1,048,576 | 785,844 | 1,048,022 | 785,845 | 1,048,026 | state refusal (NATS) | no | measured |
| `promise.settle rejected value` | HTTP | 1,048,576 | 785,850 | 1,047,912 | 785,851 | 1,047,916 | state refusal (HTTP) | no | measured |
| `task.create child param` | NATS | 1,048,576 | 784,995 | 1,047,157 | 784,996 | 1,047,161 | state refusal (NATS) | no | measured |
| `task.create child param` | HTTP | 1,048,576 | 784,998 | 1,046,916 | 784,999 | 1,046,920 | state refusal (HTTP) | no | measured |
| `task.fulfill resolved value` | NATS | 1,048,576 | 785,601 | 1,047,909 | 785,602 | 1,047,913 | state refusal (NATS) | no | measured |
| `task.fulfill resolved value` | HTTP | 1,048,576 | 785,607 | 1,047,625 | 785,608 | 1,047,629 | state refusal (HTTP) | no | measured |
| `task.fulfill rejected value` | NATS | 1,048,576 | 785,601 | 1,047,909 | 785,602 | 1,047,913 | state refusal (NATS) | no | measured |
| `task.fulfill rejected value` | HTTP | 1,048,576 | 785,607 | 1,047,625 | 785,608 | 1,047,629 | state refusal (HTTP) | no | measured |
| `task.fence promise.create param` | NATS | 1,048,576 | 784,564 | 1,046,596 | 784,565 | 1,046,596 | state refusal (NATS) | no | measured |
| `task.fence promise.create param` | HTTP | 1,048,576 | 784,599 | 1,046,436 | 784,600 | 1,046,440 | state refusal (HTTP) | no | measured |
| `task.fence promise.settle resolved value` | NATS | 1,048,576 | 785,592 | 1,047,898 | 785,593 | 1,047,902 | state refusal (NATS) | no | measured |
| `task.fence promise.settle resolved value` | HTTP | 1,048,576 | 785,607 | 1,047,707 | 785,608 | 1,047,711 | state refusal (HTTP) | no | measured |
| `task.fence promise.settle rejected value` | NATS | 1,048,576 | 785,593 | 1,047,902 | 785,594 | 1,047,902 | state refusal (NATS) | no | measured |
| `task.fence promise.settle rejected value` | HTTP | 1,048,576 | 785,607 | 1,047,707 | 785,608 | 1,047,711 | state refusal (HTTP) | no | measured |
| `schedule.create promiseParam` | NATS | 1,048,576 | 785,493 | 1,047,630 | 785,494 | 1,047,634 | state refusal (NATS) | no | measured |
| `schedule.create promiseParam` | HTTP | 1,048,576 | 785,493 | 1,047,511 | 785,494 | 1,047,515 | state refusal (HTTP) | no | measured |

### Small broker

| Mutation | Transport | Broker `max_payload` | Largest accepted raw | Largest accepted encoded | Smallest refused raw | Smallest refused encoded | Caller sees | State changed | Evidence |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | --- |
| `promise.create param` | NATS | 32,768 | 23,724 | 31,879 | 23,725 | 31,883 | state refusal (NATS) | no | measured |
| `promise.create param` | HTTP | 32,768 | 23,724 | 31,761 | 23,725 | 31,765 | state refusal (HTTP) | no | measured |
| `promise.settle resolved value` | NATS | 32,768 | 23,988 | 32,214 | 23,989 | 32,218 | state refusal (NATS) | no | measured |
| `promise.settle resolved value` | HTTP | 32,768 | 23,994 | 32,104 | 23,995 | 32,108 | state refusal (HTTP) | no | measured |
| `promise.settle rejected value` | NATS | 32,768 | 23,985 | 32,210 | 23,986 | 32,214 | state refusal (NATS) | no | measured |
| `promise.settle rejected value` | HTTP | 32,768 | 23,994 | 32,104 | 23,995 | 32,108 | state refusal (HTTP) | no | measured |
| `task.create child param` | NATS | 32,768 | 23,141 | 31,353 | 23,142 | 31,353 | state refusal (NATS) | no | measured |
| `task.create child param` | HTTP | 32,768 | 23,140 | 31,108 | 23,141 | 31,108 | state refusal (HTTP) | no | measured |
| `task.fulfill resolved value` | NATS | 32,768 | 23,745 | 32,101 | 23,746 | 32,105 | state refusal (NATS) | no | measured |
| `task.fulfill resolved value` | HTTP | 32,768 | 23,751 | 31,817 | 23,752 | 31,821 | state refusal (HTTP) | no | measured |
| `task.fulfill rejected value` | NATS | 32,768 | 23,745 | 32,101 | 23,746 | 32,105 | state refusal (NATS) | no | measured |
| `task.fulfill rejected value` | HTTP | 32,768 | 23,751 | 31,817 | 23,752 | 31,821 | state refusal (HTTP) | no | measured |
| `task.fence promise.create param` | NATS | 32,768 | 22,710 | 30,788 | 22,711 | 30,792 | state refusal (NATS) | no | measured |
| `task.fence promise.create param` | HTTP | 32,768 | 22,743 | 30,628 | 22,744 | 30,632 | state refusal (HTTP) | no | measured |
| `task.fence promise.settle resolved value` | NATS | 32,768 | 23,738 | 32,094 | 23,739 | 32,094 | state refusal (NATS) | no | measured |
| `task.fence promise.settle resolved value` | HTTP | 32,768 | 23,751 | 31,899 | 23,752 | 31,903 | state refusal (HTTP) | no | measured |
| `task.fence promise.settle rejected value` | NATS | 32,768 | 23,738 | 32,094 | 23,739 | 32,094 | state refusal (NATS) | no | measured |
| `task.fence promise.settle rejected value` | HTTP | 32,768 | 23,751 | 31,899 | 23,752 | 31,903 | state refusal (HTTP) | no | measured |
| `schedule.create promiseParam` | NATS | 32,768 | 23,637 | 31,822 | 23,638 | 31,826 | state refusal (NATS) | no | measured |
| `schedule.create promiseParam` | HTTP | 32,768 | 23,637 | 31,703 | 23,638 | 31,707 | state refusal (HTTP) | no | measured |

Base64 encoding makes the encoded size advance in four-byte steps. A raw
boundary can therefore have the same encoded size on both sides when one raw
byte does not complete a new base64 quantum. That is expected, not a missing
measurement.

## Transport ceilings

The mutation tables stop at the lower state budget. The transport ceiling is
higher and matters when the engine would reject the request for another
reason, or when a caller sends a request shape whose state is small.

### NATS

The measured request path uses `publish_with_headers`, because the engine
requires the `Workflow-Reply-To` header. That client method queues the message
without the client-side `max_payload` check used by plain `publish`. The
server then refuses the oversized protocol message before the engine sees it.
The caller gets no engine reply and must time out. The timeout is measured;
the client-side check difference is source-derived.

The broker limit applies to the NATS wire message, not only the JSON payload.
For the measured subject, reply inbox, and header, the wire overhead was 65
bytes:

| Broker `max_payload` | Largest engine-visible encoded request | Wire size at that boundary | Smallest refused encoded request | Wire size at refusal | Caller sees | State changed | Evidence |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| 1,048,576 | 1,048,511 | 1,048,576 | 1,048,515 | 1,048,580 | timeout, no engine reply | no | measured |
| 32,768 | 32,703 | 32,768 | 32,707 | 32,772 | timeout, no engine reply | no | measured |

The 65-byte overhead is specific to the measured subject and reply header. A
different origin, subject, or header set changes it. The engine cannot turn
this into a typed reply because the broker rejects the message before the
engine receives it.

### HTTP

The Connect HTTP body limit is 4 MiB and is independent of the broker
`max_payload`:

| Broker `max_payload` | Largest engine-visible body | Smallest transport-refused body | Caller sees | State changed | Evidence |
| --- | ---: | ---: | --- | --- | --- |
| 1,048,576 | 4,194,301 | 4,194,305 | HTTP 429 `resource_exhausted`, `request body size exceeds limit 4194304` | no | measured |
| 32,768 | 4,194,301 | 4,194,305 | HTTP 429 `resource_exhausted`, `request body size exceeds limit 4194304` | no | measured |

The engine-visible body at this boundary still receives the typed state
refusal. The transport refusal is generated by the HTTP library before the
service handler runs. It is not exposed as an engine CLI setting.

## Overhead formulas

For a raw value of `n` bytes, standard base64 produces:

```text
B(n) = 4 * ceil(n / 3)
```

For a fixed mutation, transport, origin, and identifiers, the encoded request
size is:

```text
E(n) = E(1024) + B(n) - 1368
```

`E(1024)` is the `sample_encoded_bytes` value in the fixture for that mutation
and transport. The constant 1368 is `B(1024)`. For example, with the fixture's
fixed identifiers, `promise.create` has `E(1024) = 1615` on NATS and
`E(1024) = 1497` on HTTP, so:

```text
NATS: E(n) = 247 + B(n)
HTTP: E(n) = 129 + B(n)
```

For the measured NATS subject and reply header, the broker-visible wire size is
`E(n) + 65`. For HTTP, the body limit applies to `E(n)` directly.

The state size is not the request size. It also contains the promise or task
record, timeout and outbox entries, origin metadata, and other values already
in the origin. The state budget check is:

```text
ordinary_serialized_state <= max_payload - 256
```

This check is why every measured mutation reaches the state refusal before the
transport ceiling. The full serialized state can be larger than the ordinary
projection, in which case the existing chunk writer stores it in multiple KV
entries. The ordinary projection still has to fit the state budget.

## Read-back, restart, and chunks

For every largest accepted row, the test reads the value back through both
transports, compares the base64 data byte for byte, restarts the engine, and
reads it again through both transports. It also reads schedule values through
`schedule.get` and promise values through `promise.get`.

The largest accepted mutations did not naturally leave a chunked root after
the outbox was cleared. To exercise chunked reads, the test adds host-owned
timer namespace metadata large enough to force the existing chunk writer, then
repeats the reads. Every value survived. No measured case could be written but
not read back through these single-value reads.

This does not prove that aggregate reads fit. A `promise.search`,
`task.search`, `schedule.search`, or inventory response containing many values
can exceed a transport limit even though each value was writable. Those
responses were not measured here.

## What an operator can change

The broker's `max_payload` controls:

- the state budget, `max_payload - 256`;
- the size of each state chunk;
- the NATS request and reply wire limit;
- worker `execute` and `unblock` messages;
- timer, schedule, and outbox messages; and
- the largest KV value that can be written.

Raising it gives both the state budget and NATS transport more room. Lowering
it reduces all of them. Existing state written under another limit, rolling
broker restarts, and the effect of lowering the limit on already-stored chunks
were not measured.

The HTTP 4 MiB body limit is independent of the broker setting and is not
currently an engine CLI option. Changing `max_payload` does not change it. It
also does not help a value that the lower state budget rejects.

## Settled runs and the state budget

Settled runs count against the state budget until they are evicted. See
[settled run retention](settled-run-retention.md) for the window, the receipts
that replace evicted runs, and the options that control both.

## What to do with a larger value today

Use an external object store, database, or application-owned blob store and
pass a reference, size, and digest in `Value.data`. Keep the inline reference
small. For failures, store the full error or stack externally and settle with
a short message plus the reference.

The smallest largest-accepted raw value across the measured mutations is
784,564 bytes at the default broker and 22,710 bytes at the small broker. Those
are measured boundaries, not recommended targets. Leave room for identifiers,
tags, headers, other values in the origin, and version changes. A caller that
needs more than that should use a reference today.

The measurements do not justify a resumable upload by themselves. They show
that HTTP's 4 MiB transport window is already larger than the roughly 1 MiB
ordinary state budget, so increasing transport body size alone does not make
a larger workflow value persistable. A resumable design needs an owner
decision about storage, references, cleanup, identity, and retry semantics.

## Not measured

- SDK-specific error mapping and retry behavior.
- Binary protobuf, gRPC, gRPC-Web, compression, or non-JSON Connect requests.
- Tags, headers, identifiers, listener addresses, search filters, and cursors
  as payload carriers.
- Aggregate reads such as `promise.search`, `task.search`,
  `schedule.search`, and inventory responses.
- Multiple large values in one origin, multiple origins, or concurrent writers.
- NATS clusters, replicas, TLS, authentication, or subject permission failures.
- Existing state after raising or lowering `max_payload`.
- Retry and reconciliation behavior after a NATS transport timeout.

`task.suspend` does not carry child inputs in this protocol. Its actions are
`promise.register_callback` envelopes. Child inputs are carried by
`task.create` and the `promise.create` action of `task.fence`, which are
measured above. A test pins that a `promise.create` action sent to
`task.suspend` is rejected.
