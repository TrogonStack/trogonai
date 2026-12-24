# rex-nats

Per-host adapter that exposes one Rex terminal server over NATS. The adapter
translates Protobuf NATS micro requests into Rex control-socket calls and
publishes normalized Rex events to the `REX_EVENTS` JetStream stream.

The Rex control client implements the Unix-socket WebSocket transport,
hello/welcome negotiation at Rex API revision 31, request correlation,
bootstrap event subscription, sequence preservation, and reconnect
detection. The binary connects NATS and Rex, validates the
operator-provisioned stream, serves the Protobuf NATS micro service, and runs
the event pipeline that publishes durable events and updates the in-memory
projection. Every start and Rex reconnect starts a fresh state epoch and
rebuilds the projection before it serves snapshots. The adapter publishes
`adapter.started` after applying buffered updates for the current connection.
A disconnect can race the JetStream acknowledgement. Before using a
replayed `adapter.started` as a readiness signal, check that `GetHostStatus`
reports `LIVE` with the same epoch and Rex instance. Restart snapshot
retrieval if the epoch changes.
If the buffer fills, the adapter reads a fresh baseline before going live.

When the Rex socket is unavailable at startup, the adapter retries with
exponential backoff from 100 ms to 5 seconds. Shutdown interrupts the wait.
Invalid endpoints and incompatible protocol revisions fail startup.
After a Rex restart, the adapter replaces its NATS discovery registration
when the server identity changes. A transient registration failure retries
with the same backoff while the event driver keeps running.

## Subject contract

- Requests: `rex.v1.host.<host>.requests.<kind>.<id>.[target.]RexAdapter.<Method>`
- Events: `rex.v1.host.<host>.events.<target>.<event>`
- Live signals: `rex.v1.host.<host>.signals.<signal>`

The `{kind}.{id}` request tokens are the caller principal under ADR 0082. The
optional target is `session.<key>`, `window.<key>`, or `block.<key>`. Input and
screen reads require an explicit method-and-target grant in addition to NATS
subject permission.

## Snapshot ownership

Continue a paged snapshot with the same principal kind, principal ID and
host or session scope that requested its first page. The same principal
can reconnect and continue. A different principal or scope receives
`SNAPSHOT_EXPIRED`, just as it would for an unknown snapshot ID.

## Create requests and retries

`OpenSession`, `OpenWindow` and `OpenPane` accept an optional idempotency key.
The adapter scopes it to the subject principal, method and effective operation.
An identical request can recover the original response while Rex remembers
the key. Rex API revision 31 specifies a short retention period without a
minimum duration. In an isolated Rex 1.0.1 test, all three methods returned
the original result after five minutes and created new resources after ten
minutes. Each interval used a separate key. Restarting Rex also lost the
keys even though the sessions and blocks survived.

The adapter sends each create once. After a timeout, inspect the live
inventory before deciding whether to send another request. Include the
observed `state_epoch` in the request context so a rebuild invalidates an
old request. A key alone cannot prevent duplicates across restarts.

## Close requests

`CloseSession` and `CloseWindow` forward `undoable` to Rex. Rex controls the
undo period for blocks. A nonzero `CloseBlock.undoable_for_secs` returns
`UNIMPLEMENTED` and leaves the block open. Omitting the duration or sending
zero requests a permanent close.

## Configuration

| Name | Required | Meaning |
| --- | --- | --- |
| `REX_HOST_ALIAS` | yes | Token-safe host alias used in subjects |
| `REX_SOCKET` | yes | Path to the Rex Unix control socket |
| `NATS_URL` | no | NATS server URL, default `localhost:4222` |
| `NATS_CREDS`, `NATS_NKEY`, `NATS_USER`, `NATS_PASSWORD`, `NATS_TOKEN`, `NATS_JWT`, `NATS_SEED` | yes, unless using a client certificate | Shared NATS authentication settings |
| `NATS_CERT`, `NATS_KEY`, `NATS_CA` | no | Shared NATS TLS settings |
| `NATS_TLS_DISABLED` | no | Environment-only plaintext switch |

Configuration can also be supplied in a TOML file with `--config`. Unknown
keys are rejected.

## Security boundary

The Rex Unix socket grants the OS account's full terminal power. NATS
authentication and authorization are mandatory. The adapter requires client
credentials and checks that the broker advertises `auth_required` before
registering endpoints. For mutual TLS, configure the broker to map client
certificates to identities and require authentication. Configure every broker
in the cluster to deny anonymous access and restrict each caller to its own
request and reply subjects. The adapter cannot verify the broker's permission
rules. Input text, keystrokes, and screen contents never enter the event
stream, logs, or traces.

## Operator-provisioned event stream

The adapter validates `REX_EVENTS` at startup and refuses to publish when it
is missing or does not match the contract. It never creates or reconfigures
the stream. Provision it with the NATS CLI before starting the adapter:

```sh
nats stream add --config provisioning/rex-events-stream.json
```

The definition keeps 7 days or 10 GiB of durable events, 1 MiB messages, and a
2 minute `Nats-Msg-Id` duplicate window. Single-node development clusters can
change `num_replicas` to 1. The adapter accepts 1 through 3 replicas.
Keep publish acknowledgements enabled and leave `max_msgs` and
`max_msgs_per_subject` unlimited. The adapter advances the host revision
only on an acknowledgement from `REX_EVENTS`.

## Real Rex recovery test

With Docker running and Rex API revision 31 installed, run this from the
repository root.

```sh
REX_TEST_BIN="$(command -v rex)" mise exec -- cargo test --manifest-path rsworkspace/Cargo.toml \
  -p rex-nats --test wired_adapter isolated_rex_ -- --ignored
```

The test runs a separate Rex server with a temporary home, state directory
and Unix socket. It exercises keyed creates over authenticated NATS, restarts
only that server and checks discovery, the new epoch, restored inventory and
rejection of a stale request. The regular suite uses a simulated Rex server
and verifies startup error delivery with a local OTLP collector.
