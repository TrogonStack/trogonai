# Payload protection

Python implements the
[payload protection contract](../../../docs/payload-protection.md) for
workflow inputs, results, failures, child values, external settlements,
signal payloads, and recorded values. The keyring stays in the client, worker,
or replay process. The contract is normative; this page covers the Python
surface.

## Install

```sh
uv add 'durable-nats-sdk[protection]'
```

The base SDK imports without `cryptography`. Configuring protection without
the extra raises `ProtectionDependencyError` naming the extra.

## Configure an origin

The client `group` is the protection origin. Every client and worker that
reads or writes the origin needs the same keyring. Key entries, aliases,
rotation, and read-only semantics are defined in
[the contract](../../../docs/payload-protection.md#protected-origin-configuration).

```python
import os

from durable_nats_sdk import Client, PayloadProtection

protection = PayloadProtection.from_mapping(
    {
        "origins": {
            "orders": {
                "current": "k2",
                "keys": {
                    "k2": {
                        "encryptionKey": os.urandom(32),
                        "fingerprintKey": os.urandom(32),
                        "readOnly": False,
                    },
                    "k1": {
                        "encryptionKey": os.urandom(32),
                        "fingerprintKey": os.urandom(32),
                        "readOnly": True,
                    },
                },
            }
        },
        "failureStacks": False,
    }
)

client = await Client.connect(
    "nats://127.0.0.1:4222",
    "http://127.0.0.1:8080",
    group="orders",
    payload_protection=protection,
)
worker = client.worker()
```

`Client.local(..., payload_protection=protection)` and the direct `Worker`
constructor accept the same configuration. `client.worker()` inherits the
client's configured codec.

For separate processes or restarts, provision the keyring once and load the
same key values in each process instead of generating them independently.

## Rotation and replay

Rotation, retained read-only keys, and replay behavior are defined in
[the contract](../../../docs/payload-protection.md#key-aliases-and-rotation).
Pass the same protection configuration to replay:

```python
from durable_nats_sdk.replay import replay

report = await replay(
    network,
    registry,
    root_id,
    payload_protection=protection,
    origin="orders",
)
```

Protected schedule creation is refused with `UnsupportedEnvelope` and reason
`schedule_binding_unsupported`; see
[the schedule limitation](../../../docs/payload-protection.md#schedule-limitation-in-the-sdk-strictness-phase).

## Signal payloads and errors

Signal payloads use the `signal` field and the signal binding defined in
[the contract](../../../docs/payload-protection.md#signal-payloads). The reader
takes inbox, signal, and messageId from its local request or receipt context.
Protected sends derive the synthetic nonce defined in
[the contract](../../../docs/payload-protection.md#signal-nonce). Repeating the
same send under the same current alias produces a byte-identical payload and
returns `duplicate: true`. A retry that crosses key rotation uses a different
current alias, produces a different payload, and returns `409 conflict`. The
SDK does not reconcile protected sends across aliases.

Protection errors are typed as `KeyNotFound`, `AuthenticationFailed`, or
`UnsupportedEnvelope`. Their messages never include plaintext, keys,
ciphertext, or raw crypto parser errors. The typed-error fields and reader
order are defined in
[the contract](../../../docs/payload-protection.md#typed-errors-and-outcomes).

## Compensation and cancellation writes

Compensation failure Values are sealed in the protected envelope, while
reported evidence and resolution evidence are clear operator metadata. An
unknown action outcome uses the authenticated `detail.compensationOutcome`
marker in its sealed failure. The clear compensation outcome and evidence
headers are forbidden in a protected origin. Cancellation requests,
acknowledgements, and reconciliation remain available because their reason,
effect evidence, and reconciliation evidence are operator metadata.

The root compensation failure is sealed for the root promise id, not the failed
child's id. `childId` is operator metadata only and never selects the
authentication id. The worker authenticates a child's stored failure under the
child id before re-sealing it for the root with the same error kind. A
timed-out or canceled child has no stored Value, so the workflow's own failure
is sealed for the root instead.
