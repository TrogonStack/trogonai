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
