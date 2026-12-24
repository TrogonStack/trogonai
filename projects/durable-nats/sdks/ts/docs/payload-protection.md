# Protected payloads

Protected origins encrypt application params, results, failures, and signal
payloads before they leave the SDK. The engine stores the resulting envelope
as opaque data. Keys remain with clients and workers.

## Configure a client or worker

```ts
import {
  Client,
  PayloadProtection,
  Worker,
} from "@durable-nats/sdk";

const payloadProtection = new PayloadProtection({
  origins: {
    orders: {
      current: "b29c",
      keys: {
        b29c: {
          encryptionKey: currentEncryptionKey,
          fingerprintKey: currentFingerprintKey,
          readOnly: false,
        },
        a7f3: {
          encryptionKey: previousEncryptionKey,
          fingerprintKey: previousFingerprintKey,
          readOnly: true,
        },
      },
    },
  },
  failureStacks: false,
});

const client = Client.local({
  group: "orders",
  payloadProtection,
});

const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "orders",
  pid: "worker-a",
  origin: "orders",
  payloadProtection,
});
```

Each key is 32 bytes, either as a `Uint8Array` or as base64url text without
padding. The encryption key and fingerprint key must be different. Exactly one
entry per origin is current and writable. Retained old entries are read-only.
The validated `keys` and `origins` mappings are read-only, and key bytes are
omitted from `JSON.stringify`, `toString`, and Node inspection output.

The client and worker use the configured transport origin. Construction fails
when an existing transport exposes a different origin. There is no clear
fallback for a configured origin.

## Async codec contract

Protected encoding and decoding use async methods because callers must not
bypass protection through a synchronous path.

```ts
const codec = new ProtectedCodec("orders", payloadProtection);

const value = await codec.encodeAsync(
  { orderId: "order-1042" },
  { promiseId: "run-1042", field: "value", outcome: "resolved" },
);

const decoded = await codec.decodeAsync(value, {
  promiseId: "run-1042",
  field: "value",
  outcome: "resolved",
});
```

`encode` and `decode` throw for a protected codec. `ProtectedCodec` also
provides `encodeFailure`, `fingerprint`, `verifyFingerprint`, `validateTags`,
`redact`, `open`, and `sealBytes` for lower-level operations.

Promise Values bind the origin, promise id, field, alias, algorithm, and
envelope version into AES-256-GCM associated data. Signal payloads bind their
origin, inbox, signal name, message id, and field instead. A repeated signal
send derives the same synthetic nonce, so the engine can deduplicate it.

Protected local inline and detached children receive the same canonical
argument values that a remote worker decodes. An inline child result is read
back from its retained settlement, so live execution and replay return the
same logical value.

## Errors and parking

Protection failures are typed:

| Type | Reason examples | Worker behavior |
| --- | --- | --- |
| `KeyNotFound` | `key_not_found` | Park the durable run without application retry |
| `AuthenticationFailed` | `authentication_failed` | Park the durable run without application retry |
| `UnsupportedEnvelope` | `invalid_envelope`, `invalid_plaintext`, `forbidden_clear_metadata`, `schedule_binding_unsupported` | Park the durable run without application retry |

The safe error fields are `reason`, `alias`, `origin`, `field`, and
`promiseId`. Messages are fixed from the type and reason. Errors do not carry
plaintext, ciphertext, key bytes, parser text, or stack data.

When a worker parks a run, it leaves the run non-terminal, does not invoke the
handler, does not increment application retry counters, and does not settle or
release the item as an application failure. Adding the missing read-only key
lets a replacement worker resume the same run. If the parked attempt left an
in-flight marker pending for a non-idempotent function, the replacement worker
does not execute the effect again. It records a protected `interrupted`
rejection and settles the marker. Reconcile the external effect before deciding
whether any further action is safe.

## Metadata and failure values

Only the contract's routing and lifecycle tags are allowed in a protected
origin. `workflow:args` must be a keyed fingerprint. Application search tags,
`workflow:journal`, and arbitrary Value headers are rejected before a write.

Compensation action children may also carry `workflow:compensation` exactly
`true`, `workflow:compensation-action` as a 1 to 256 byte action id without
control characters, `workflow:compensation-idempotent` as `true` or `false`,
and `workflow:compensation-retry` as a JSON object of at most 256 bytes with
exactly `maxAttempts`, `baseDelayMs`, `maxDelayMs`, `multiplier`, and `jitter`.
Any other shape or value is rejected with `forbidden_clear_metadata`.

The Value headers `workflow:compensation-outcome` and
`workflow:compensation-evidence` are forbidden in a protected origin. An
unknown action outcome is instead a rejected Value with `workflow:error`
`application` whose authenticated failure object has
`detail.compensationOutcome` equal to `unknown` and optional
`detail.evidence`. A reader uses that marker only after authenticating and
decoding the Value. Evidence is at most 2048 UTF-8 bytes and contains no null
byte.

Application rejections are encrypted as structured failures with string
`name` and `message` fields. Resolved values may have any JSON-compatible
shape. `workflow:error` is the only clear failure classification. A param or
resolved Value carrying it is rejected. Protected readers authenticate a
rejection before using `workflow:error` to classify it.

Stack capture is off by default. When enabled, stacks are inside the encrypted
failure object only. Error messages created from protected failures use only
`name` and `message`.

## Unsupported clear writes

Protected `schedule.create` fails with `schedule_binding_unsupported` before
writing because the engine copies one param to occurrences with different
promise ids.

Cancellation code, requester, reason, evidence, acknowledgement, and
reconciliation evidence are clear operator metadata in every origin, so
cancellation and reconciliation are allowed in a protected origin.
Applications must not put application data in evidence.
Compensation action ids, evidence reported to the engine, and resolution
evidence are also clear operator metadata. Compensation failure values are
sealed as failure objects, and a caller-supplied raw Value is never written
through. Clear origins keep the `workflow:compensation-outcome` and
`workflow:compensation-evidence` header form.

The original compensation failure is sealed for the root promise id, not the
failed child's id. `childId` is operator metadata only and never selects the
authentication id. The worker authenticates a child's stored failure under the
child id before re-sealing it for the root with the same `workflow:error`
kind. A timed-out or canceled child has no stored Value, so the workflow's own
failure is sealed for the root instead.

## Replay and inspection

`replay` and `replayPending` accept `payloadProtection` and `origin`. Typed
replay results remain available in process. `JSON.stringify`, `String`, and
exported reports replace application values, failure text, and child failure
stacks with a redacted marker. A corrupt outcome keeps only the stable error
type and reason in those forms. Batch replay continues past corrupt runs,
counts them, and is not safe to deploy when any run is corrupt. Inspection
summaries also redact protected Values without decoding them.

Restore receipts list aliases used only by `workflow:args` fingerprints with
the `fingerprint` purpose and no envelope versions or algorithms. Aliases
used by a Value envelope also carry the `decrypt` purpose.

## Conformance

The vector test reads `conformance/payload_protection/vectors.json` directly
and checks exact envelope bytes, associated data, synthetic signal nonces,
typed negative cases, and keyed fingerprints.

```sh
mise exec -- npx vitest run test/payloadProtection.test.ts
mise exec -- npx vitest run test/payloadProtectionPaths.test.ts
```

The live test is skipped unless `DURABLE_NATS_E2E=1` is set. It exercises a
protected workflow and child failure, duplicate protected signal sends,
debug-snapshot redaction, and recovery after adding a read-only key.
