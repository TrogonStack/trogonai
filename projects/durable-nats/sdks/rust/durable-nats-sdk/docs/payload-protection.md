# Payload protection

Rust implements the
[payload protection contract](../../../docs/payload-protection.md) for
workflow inputs, results, failures, child values, external settlements,
signal payloads, and recorded values. The keyring stays in the client,
worker, or replay process. The contract is normative; this page covers the
Rust surface.

## Enable

```toml
[dependencies]
durable-nats-sdk = { version = "0.1", features = ["payload-protection"] }
```

Without the feature the crate keeps its existing clear codec and behavior.
With the feature, configuring no `payload_protection` also keeps the existing
behavior.

## Configure an origin

The client `group` is the protection origin. Every client and worker that
reads or writes the origin needs the same keyring. Key entries, aliases,
rotation, and read-only semantics are defined in
[the contract](../../../docs/payload-protection.md#protected-origin-configuration).

```rust
use std::collections::BTreeMap;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::protection::{
    KeyAlias, KeyEntry, OriginProtection, PayloadProtection,
};

fn protection() -> PayloadProtection {
    let keys = BTreeMap::from([
        (
            KeyAlias::parse("k2").expect("alias"),
            KeyEntry::new([3_u8; 32], [4_u8; 32], false).expect("current key"),
        ),
        (
            KeyAlias::parse("k1").expect("alias"),
            KeyEntry::new([1_u8; 32], [2_u8; 32], true).expect("retained key"),
        ),
    ]);
    PayloadProtection::single(
        "orders",
        OriginProtection::new(KeyAlias::parse("k2").expect("alias"), keys)
            .expect("origin protection"),
    )
}

let config = ClientConfig::new("nats://127.0.0.1:4222", "http://127.0.0.1:8080")
    .group("orders")
    .payload_protection(protection());
let client = Client::connect(config).await?;
```

The client passes the configured codec to its worker, promise, schedule,
signal, and replay paths. `Client::local_with_config` accepts the same
configuration for the in-process backend. A protected origin must use a
keyring whose current entry is writable and whose old entries are read-only.

Keys are 32-byte values. The encryption and fingerprint keys must differ.
`Debug` output redacts key bytes, and configuration errors never contain key
material.

## Rotation and replay

Rotation, retained read-only keys, and replay behavior are defined in
[the contract](../../../docs/payload-protection.md#key-aliases-and-rotation).
The client's configured codec is used by `client.replay(root_id)` and
`client.replay_pending(...)`. Replay decodes protected Values for the
authorized in-process caller. Serialized summaries must use the redaction
helper rather than printing the decoded Value.

Protected schedule creation is refused with `UnsupportedEnvelope` and reason
`schedule_binding_unsupported`; see
[the schedule limitation](../../../docs/payload-protection.md#schedule-limitation-in-the-sdk-strictness-phase).

## Signal payloads and errors

Signal payloads use the `signal` field and the signal binding defined in
[the contract](../../../docs/payload-protection.md#signal-payloads). Send a
logical payload with `SignalSendOptions::payload_json` or
`payload_value`; the SDK takes inbox, signal, and message ID from the send
options and derives the synthetic nonce defined in
[the contract](../../../docs/payload-protection.md#signal-nonce). Repeating the
same send under the same current alias produces a byte-identical payload and
returns `duplicate = true`. A retry that crosses key rotation uses a different
current alias, produces a different payload, and returns a conflict. The SDK
does not reconcile protected sends across aliases.

A protected send refuses a prebuilt `Value` with `UnsupportedEnvelope` and
reason `invalid_value`, so a clear Value cannot bypass protection. A protected
receive decodes the payload into a clear Value for the caller and enforces the
inbox, signal, and message ID binding.

Protection errors are typed as `ClientError::KeyNotFound`,
`ClientError::AuthenticationFailed`, or `ClientError::UnsupportedEnvelope`.
Their messages never include plaintext, keys, ciphertext, or raw crypto parser
errors. The typed-error fields and reader order are defined in
[the contract](../../../docs/payload-protection.md#typed-errors-and-outcomes).

## Envelope and origin binding

Every seal and open is bound to the origin whose keyring is in use. A caller
that names another origin receives `UnsupportedEnvelope` with reason
`invalid_value`. A client built over a transport that exposes a routing origin
uses that origin for protection; if it differs from the configured protection
origin, construction fails before any protected write. A transport with no
exposed origin keeps the configured origin.

Envelope version 1 uses the `A256GCM` algorithm. A version greater than
`2^53 - 1` is rejected as malformed. Sealing requires the current writable
alias. Naming a retained read-only alias, including explicitly, returns
`KeyNotFound` with reason `key_not_found`.

## Failure values

A rejected Value must decrypt to an object with string `name` and `message`
fields. Writers refuse any other rejected shape, and readers check the shape
after authentication. A `param` Value never carries `workflow:error`; sealing
one is refused with `forbidden_clear_metadata`. Resolved Values never carry
that header, and rejected Values always carry exactly one allowed value.

When failure stack capture is off, the SDK removes `stack` from a
caller-supplied failure and its nested causes before sealing. A message built
from a protected failure uses only `name` and `message`, including race
rejection messages. A detached child whose failure cannot be encoded is
settled with a redacted `ProtectionError` failure and the
`protection_failed` classification instead of being left pending.

## Lifecycle markers

Pending markers, timer and sleep outcomes, and engine-written
`rejected_timedout` or `rejected_canceled` settlements carry an empty Value.
The SDK handles those outcomes from the promise state and never decrypts or
decodes the empty Value as application data. This applies to child calls,
race branches, external waits, sleep, handles, and replay recording.

An omitted application `null` is encrypted as `null`; it is not an empty
Value. A rejected sleep is a failure. Only a resolved timer with the empty
marker completes a sleep. A timer that resolves with an application value is
rejected.

## Worker subject tokens

Generated worker targets and worker subscriptions use the same subject token.
The token percent-encodes `%`, `#`, `/`, `:`, `<`, `>`, `?`, `@`, `[`, `\`,
`]`, `^`, `|`, `*`, control characters, and whitespace as uppercase UTF-8
octets. Every other character stays literal, so a group that already produced
a valid subject keeps it. Caller-supplied targets with user info remain
forbidden.

## Replay and local execution

Protected replay compares results with canonical encoding: `true` and `1`
differ, while `1` and `1.0` are equal. Replay authenticates a settled
non-lifecycle root whether the code returns or raises. A replay report keeps
typed values available in process, but its `Debug`, `Display`, and serialized
forms replace decrypted results, failure text, and child failure stacks with a
redacted marker. Clear reports keep their values.

Protected local execution passes inline and detached children the same
canonical logical arguments a remote worker decodes. A live inline child
returns the decoded retained settlement, not the original in-memory object.

Race choice fingerprints are verified with the alias recorded in the outer
`workflow:args` fingerprint, so rotation does not turn an unchanged race into
divergence.

## Restore receipts and parking

Restore receipts include aliases referenced only by retained `workflow:args`
fingerprints with the `fingerprint` purpose and no envelope versions or
algorithms. An alias used by a Value envelope keeps the `decrypt` and
`fingerprint` purposes.

Validated `keys` and `origins` mappings are read-only. Rotation replaces the
whole configuration. A task parked for a missing key is not settled or
charged a retry. If the attempt has not started a new effect, its in-flight
marker is closed so a later worker with the restored key can resume the run.
