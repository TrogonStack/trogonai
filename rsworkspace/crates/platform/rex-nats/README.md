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
rebuilds the projection before it serves snapshots.

## Subject contract

- Requests: `rex.v1.host.<host>.requests.<kind>.<id>.[target.]RexAdapter.<Method>`
- Events: `rex.v1.host.<host>.events.<target>.<event>`
- Live signals: `rex.v1.host.<host>.signals.<signal>`

The `{kind}.{id}` request tokens are the caller principal under ADR 0082. The
optional target is `session.<key>`, `window.<key>`, or `block.<key>`. Input and
screen reads require an explicit method-and-target grant in addition to NATS
subject permission.

## Configuration

| Name | Required | Meaning |
| --- | --- | --- |
| `REX_HOST_ALIAS` | yes | Token-safe host alias used in subjects |
| `REX_SOCKET` | yes | Path to the Rex Unix control socket |
| `NATS_URL` | no | NATS server URL, default `localhost:4222` |
| `NATS_CREDS`, `NATS_NKEY`, `NATS_USER`, `NATS_PASSWORD`, `NATS_TOKEN`, `NATS_JWT`, `NATS_SEED` | no | Shared NATS authentication settings |
| `NATS_CERT`, `NATS_KEY`, `NATS_CA` | no | Shared NATS TLS settings |
| `NATS_TLS_DISABLED` | no | Environment-only plaintext switch |

Configuration can also be supplied in a TOML file with `--config`. Unknown
keys are rejected.

## Security boundary

The Rex Unix socket grants the OS account's full terminal power. NATS
authentication and authorization are mandatory. Input text, keystrokes, and
screen contents never enter the event stream, logs, or traces.

## Operator-provisioned event stream

The adapter validates `REX_EVENTS` at startup and refuses to publish when it
is missing or does not match the contract. It never creates or reconfigures
the stream. Provision it with the NATS CLI before starting the adapter:

```sh
nats stream add --config provisioning/rex-events-stream.json
```

The definition keeps 7 days or 10 GiB of durable events, 1 MiB messages, and a
2 minute `Nats-Msg-Id` duplicate window. Single-node development clusters can
change `num_replicas` to 1; the adapter accepts 1 through 3 replicas.
