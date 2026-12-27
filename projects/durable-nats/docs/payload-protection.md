# Protected payload contract

This document defines the cross-SDK contract for protected durable payloads.
It covers TypeScript, Python, Rust, and Elixir. It is a contract for SDK and
tooling work, not a claim that the current SDKs already implement it.

A protected payload is encrypted before it is sent to the engine. The engine,
broker, state chunks, schedules, outbox records, and snapshots carry the
resulting envelope as opaque data. The encryption keys stay with authorized
clients, workers, and replay or inspection tools.

The SDK checks in this contract are guardrails, not a security boundary. They
prevent accidental clear writes by a correctly configured SDK. They do not
stop a malicious writer that can send protocol requests directly. The engine
uses the presence of `durable-nats:key-alias` to prevent ordinary objects
from sharing [protected actor state](durable-objects.md#deployment-limits).
It cannot authenticate ciphertext without key material.

## Threat model

The protected asset is the confidentiality of application values against a
reader of broker or store state. That reader may see request streams, current
and retained KV values, state chunks, manifests, receipts, schedules, outbox
messages, snapshots, logs, and administrative reads.

A protected origin provides these properties when its SDK configuration and
keys are correct:

- application values, structured failures, and application metadata are not
  readable without an authorized key;
- ciphertext cannot be modified, moved to another promise or field, or
  relabeled with another known key alias without detection;
- argument equality uses a keyed fingerprint, not a plain digest;
- old values remain readable with retained read-only keys after rotation;
- ordinary replay and inspection output does not reveal application values.

The contract does not protect against a compromised SDK process, stolen key
material, a malicious protocol writer, a malicious worker, endpoint logging
before encryption, nonce reuse, or traffic analysis. Ciphertext length reveals
an approximate plaintext length. Clear routing metadata reveals function
identity, targets, links, states, and timestamps. Fingerprints reveal equality
for the same origin, key alias, and canonical arguments. Applications must not
put secrets in identifiers, function names, targets, or other allowlisted
metadata.

## Terms

`Value` means the protocol object with optional `headers` and `data` string
fields. `param` is the input stored on a promise. `value` is its settled result
or failure. `field` is the Value's role: `param` or `value` for a promise
Value, and `signal` for a signal payload. A signal payload is an
application-bearing Value carried by the signal inbox, identified by
`(inbox, signal, messageId)` within an origin; it is not stored on a promise.

An `origin` is the routing and storage partition. A `key alias` is an opaque,
non-secret name for a key entry. A key entry contains two independent 32-byte
keys: an AES-256-GCM encryption key and an HMAC-SHA256 fingerprint key. The two
keys must be different.

`Clear` means readable without a key, including after base64 decoding or JSON
parsing. `Protected` means authenticated encryption under this contract.

## Protected-origin rules

Protection is selected per origin by explicit SDK configuration. There is no
global fallback to clear encoding for a configured origin.

For a protected origin, the SDK must:

- encrypt every application-bearing `param`, `value`, and signal payload
  before writing;
- use the current key alias for new writes;
- reject a missing envelope, unsupported envelope, unknown key alias, failed
  authentication, forbidden clear metadata, or unkeyed argument fingerprint;
- never fall back to clear JSON, an empty Value, or a raw decoder exception
  after an encoding failure;
- apply the same rules to client, worker, replay, local backend, and schedule
  entry points.

Actor invocations follow the same envelope rules. TypeScript, Python and
Elixir use these bindings so replacement workers can read each other's writes.

| Actor payload | Promise ID | Field |
| --- | --- | --- |
| Input | Invocation ID | `param` |
| Outgoing message | Message ID, which becomes the recipient invocation ID | `param` |
| Progress, steering, resume value, result | Invocation ID | `value` |
| State | `actor/{name}/{key}` or `actor-v2/{escapedName}/{escapedKey}` as described below | `value` |

If neither the name nor the key contains `/`, the SDK keeps both strings
unchanged, including literal `%` characters. If either contains `/`, the SDK
uses `actor-v2` and escapes each part separately, replacing `%` with `%25`
and then `/` with `%2F`. For example, name `a/b` and key `c` bind to
`actor-v2/a%2Fb/c`. Name `a` and key `b/c` bind to `actor-v2/a/b%2Fc`.

Before upgrading workers for actors with `/` in either part, verify the
owner of any previously protected state and migrate it to the new binding.
Workers reject the old binding for these actors because a single ID such
as `actor/a/b/c` can refer to either actor.

New writes use the current key and fresh nonces. Keep each previous alias
read-only while retained values still use it. After a submission conflict,
the SDK checks the retained method, attempt limit and authenticated logical
input. For a message conflict, it reads the recipient's input, authenticates
it under the message ID and compares the logical payload. On a match it can
retry once with the original envelope. The engine checks the sender,
destination and any turn token again. If a checkpoint reply is lost, inspect
the retained progress before resuming work.

Ordered steering uses a separate receipt. The engine keeps a fingerprint of
the encoded instruction after acknowledgement. Calling `steer` again with
the same instruction ID creates a new envelope and can return
`instruction_conflict`. Only a caller that retained the original encoded
request can resend it unchanged. High-level steering calls that hide the
envelope cannot recover a lost reply this way. A new ID queues a separate
instruction and can repeat the effect.

An empty Value with no application headers is allowed only where the protocol
uses it to mean no value, such as a pending marker, a timer or sleep outcome,
or an engine-written `rejected_timedout` or `rejected_canceled` settlement. A
reader handles those outcomes from the promise state and never decrypts or
decodes the empty Value as application data. A settled application
`null`, empty string, empty object, or empty array is encrypted like any other
value. A protected reader must not treat clear empty data as an application
value.

The lifecycle-marker rule applies on every read path, including child calls,
race branches, external waits, sleep, and replay recording. An omitted
optional value that means application `null` is encrypted as `null`; it is not
an empty Value. A rejected sleep is a failure, not a successful timer. Only a
resolved timer with the empty marker completes a sleep.

An SDK in an origin that is not configured as protected must refuse to return
a protected Value as though it were a clear application value. It returns
`UnsupportedEnvelope` and asks for protected-origin configuration.

### Schedule limitation in the SDK-strictness phase

A protected schedule template is not written in this phase. The engine copies
one stored `promiseParam` to occurrences with different promise IDs, while the
AAD rules below bind a Value to its containing promise ID. A schedule reader
cannot authenticate the copied Value under each occurrence ID.

A protected-origin `schedule.create` must therefore fail before writing, with
`UnsupportedEnvelope` and reason `schedule_binding_unsupported`. It must not
write a clear template. Existing clear schedule-created promises in a newly
protected origin are handled as unsupported values and parked when read.

A later schedule phase must define occurrence-safe encryption without relaxing
the promise-ID binding. It must also cover already stored schedules, outbox
copies, and retained state chunks.

## Clear metadata allowlist

Promise records already expose `state`, `createdAt`, `settledAt`, and
`timeoutAt`. Those lifecycle fields remain clear. Tags and Value headers are
limited to the following allowlists in a protected origin. Any other tag or
header is application data and must be rejected before a write.

### Tags

| Tag | Allowed clear value |
| --- | --- |
| `workflow:target` | Routing target. No user info, query, fragment, or application payload. |
| `workflow:invoke` | Minimum function identity used by existing SDKs. |
| `workflow:fn` | Minimum function identity used for routing, search, and replay. |
| `workflow:fn-version` | Opaque deployment version token. |
| `workflow:origin` | Origin name. |
| `workflow:parent` | Parent promise ID. |
| `workflow:run` | Run ID where the SDK has a distinct run link. |
| `workflow:branch` | Branch or child lineage ID. |
| `workflow:prefix` | Promise ID prefix used for lineage. |
| `workflow:schedule` | Schedule ID on an occurrence. |
| `workflow:timer` | Exactly `true` for a timer. |
| `workflow:delay` | Non-negative integer milliseconds for a timer. |
| `workflow:external` | Exactly `true` for an external wait. |
| `workflow:scope` | Exactly `local` or `global`. |
| `workflow:version` | Change ID for a version marker. |
| `workflow:marker` | Exactly `inflight` for an in-flight marker. |
| `workflow:args` | Only the keyed fingerprint format defined below. |
| `workflow:compensation` | Exactly `true` on a compensation action child. |
| `workflow:compensation-action` | Compensation action ID, 1 to 256 UTF-8 bytes with no control characters (U+0000 to U+001F and U+007F to U+009F). |
| `workflow:compensation-idempotent` | Exactly `true` or `false`. |
| `workflow:compensation-retry` | Action retry policy in the strict form defined below. |

The presence of an allowlisted name is not enough. The SDK must validate its
value shape. In particular, `workflow:args` must not contain the legacy plain
SHA-256 digest, and `workflow:journal` is forbidden because it contains
recorded application-visible time and random values.

Generated worker targets must use the same encoded subject token as worker
subscriptions. The group token percent-encodes, as uppercase UTF-8 octets,
`%`, `#`, `/`, `:`, `<`, `>`, `?`, `@`, `[`, `\`, `]`, `^`, `|`, `*`, control
characters, and whitespace. Every other character stays literal, so a group
that already produced a valid target keeps its subject. Caller-supplied
targets with user info remain forbidden.

The compensation tags describe a compensation action child. They carry no
application data, and an SDK that does not need one omits it.
`workflow:compensation-action` repeats the action ID that the compensation
record already stores and returns in clear, so an action ID is clear operator
metadata in every origin. `workflow:compensation-retry` is a JSON object with
exactly the keys `maxAttempts`, `baseDelayMs`, `maxDelayMs`, `multiplier`, and
`jitter`, at most 256 bytes. `maxAttempts` is the string `infinity` or an
integer from 1 to 2^53 - 1. `baseDelayMs` and `maxDelayMs` are integers from
0 to 2^53 - 1. `multiplier` is a finite number of at least 1.
`jitter` is a boolean. A seal or read that finds any other shape, key, or
value refuses it with `UnsupportedEnvelope` reason `forbidden_clear_metadata`.

Application search tags are not available in a protected origin. Search may
still use the allowlisted routing and lifecycle tags. A feature that needs
another tag must be refused rather than allowed to leak the value.

### Value headers

| Header | Allowed clear value |
| --- | --- |
| `durable-nats:key-alias` | Required on every protected Value. Opaque key alias. |
| `workflow:error` | One value from the error-kind allowlist below. |

These names live in `Value.headers`, not in NATS message headers. The `error`
header, `workflow:decode_field`, `workflow:decode_promise_sha256`, and
`workflow:journal` are forbidden in protected origins. Their contents must
move into the encrypted payload or the operation must be refused.

The compensation headers `workflow:compensation-outcome` and
`workflow:compensation-evidence` are also forbidden in protected origins. The
AAD does not cover them, so a store writer could flip an action between
failed and unknown. A compensation action that ends with an unknown outcome
instead writes a rejected Value with `workflow:error` `application` whose
failure object carries the marker in `detail`:

```json
{
  "name": "CompensationActionUnknownError",
  "message": "The refund status could not be confirmed",
  "detail": {
    "compensationOutcome": "unknown",
    "evidence": "provider request timed out"
  }
}
```

`detail.compensationOutcome` is exactly `unknown`. `detail.evidence` is
optional, at most 2048 UTF-8 bytes, and contains no null byte. A writer
refuses evidence outside that limit. A reader treats the action outcome as
unknown only after it authenticates the Value and finds that marker. A marker
whose evidence is not a string within the limit still means unknown, without
evidence. Every other rejected Value that the reader authenticates is a failed
action. A reader that cannot authenticate or decrypt the Value does not
classify the action. It reports the read failure the way every protected read
does, so a missing key never turns an unknown effect into a failed action that
may run again.

In a protected origin, `originalFailure.value` is sealed for the root promise
id because the root stores it. `childId` is operator metadata and never selects
the authentication id. When the source is the failed child's stored rejected
Value, the worker authenticates and decodes it under the child id first, then
re-seals it for the root id with the same `workflow:error` kind. A child Value
that fails authentication is not re-sealed. A child that timed out or was
canceled has no stored Value to decode, so the worker seals the root's own
failure for the root id with `workflow:error` set to `application`.

Compensation evidence that an SDK reports to the engine, and evidence that an
operator records with a resolution, are clear operator metadata. The engine
stores them in the compensation record and returns them from inspection in
every origin. Applications must not put application data in evidence.

Cancellation metadata follows the same rule. The cancel reason, requester,
acknowledgement evidence, and reconciliation evidence are clear operator
metadata in every origin, as [cancellation](cancellation.md#protected-origins)
defines, so cancellation and reconciliation are allowed in a protected origin.

## Envelope format

### Outer Value encoding

Every protected Value has this shape:

```json
{
  "headers": {
    "durable-nats:key-alias": "a7f3"
  },
  "data": "base64url-without-padding of the envelope bytes"
}
```

The alias header is clear and is authenticated through the AAD. It is not
proof of encryption. The outer `data` string uses base64url without `=`
padding. Standard base64, padded base64url, empty data, and non-canonical
encodings are not accepted for a protected Value.

### Envelope bytes

The envelope is UTF-8 JSON with no whitespace. Producers emit fields in this
exact order:

```json
{"v":1,"alg":"A256GCM","nonce":"...","ciphertext":"...","tag":"..."}
```

| Field | Meaning |
| --- | --- |
| `v` | Envelope version. The only supported value is integer `1`. |
| `alg` | Algorithm identifier. The only supported value is `A256GCM`. |
| `nonce` | Base64url-without-padding encoding of exactly 12 nonce bytes. |
| `ciphertext` | Base64url-without-padding encoding of the AES-GCM ciphertext, excluding the tag. It may be empty. |
| `tag` | Base64url-without-padding encoding of exactly 16 authentication-tag bytes. |

Readers require this exact serialization for version 1. They reject
whitespace, reordered fields, duplicate fields, and unknown fields. The fixed
field order makes test vectors deterministic. Implementations that receive a
combined ciphertext-and-tag buffer from their crypto library split the final
16 bytes into `tag`.

The plaintext is the canonical value encoding defined below. It does not use
the SDK's legacy JSON serialization. The same logical JSON-compatible value
therefore produces the same plaintext bytes in every SDK. The protected codec
uses this encoding only for protected Values; it does not change unencrypted
codec behavior.

The encoding unifies values, not the SDK-specific workflow argument envelope.
Cross-SDK replay still requires the existing codec and journal compatibility;
the envelope alone does not qualify it.

### Algorithm and nonce

The algorithm is AES-256-GCM with a 256-bit key, a 96-bit nonce, and a
128-bit authentication tag. No additional authenticated data is passed to
GCM except the AAD defined below.

Promise Values use a fresh nonce from a cryptographically secure random source
for every Value and every rewrite. The nonce need not be secret, but a promise
nonce must not be reused with the same key. The SDK must not use a counter
unless a future envelope version specifies its persistence and collision
rules.

Signal payloads use the synthetic nonce defined in [Signal nonce](#signal-nonce).
It is deterministic so the engine can dedupe a repeated protected send. The
nonce need not be secret.

The fixed promise nonces and deterministic signal nonces in the conformance
vectors are test material only. They are not safe for production use.

### Associated data

The AAD is a length-prefixed byte string. It avoids JSON canonicalization and
is implementable with byte buffers in every SDK.

Define:

```text
u32be(n)     four-byte unsigned big-endian integer n
field(bytes) u32be(length(bytes)) || bytes
```

For a protected Value, construct:

```text
AAD = ASCII("DNP1")
      || u32be(1)
      || field(UTF8(key_alias))
      || field(UTF8(algorithm))
      || field(UTF8(origin))
      || field(UTF8(promise_id))
      || field(ASCII(field_name))
```

`key_alias` is the exact clear header value. `algorithm` is the exact envelope
`alg` value. `u32be(1)` is the envelope version. `promise_id` is the ID of the
promise that contains this Value. `field_name` is `param` or `value`.

The alias, algorithm, and version are read from the envelope and header for
opening, then authenticated by GCM. The reader independently supplies the
expected origin, promise ID, and field from its local context. A caller must
not accept those values from an untrusted envelope.

The origin in the AAD is always the origin whose keyring is in use. An SDK
refuses a seal or open request that names a different origin with
`UnsupportedEnvelope` reason `invalid_value`, so one origin's key never
authenticates a Value under another origin's AAD.

Swapping a Value between promises, origins, or fields therefore fails
authentication. Substituting a different known alias also fails because the
alias is in the AAD. An unknown alias fails earlier with `KeyNotFound`.

### Signal payloads

A signal payload is an application-bearing Value carried by the signal inbox,
not stored on a promise. Its identity is `(inbox, signal, messageId)` within
an origin. Those strings have no charset restrictions, so they are encoded as
length-prefixed fields rather than concatenated or JSON-encoded.

For a signal payload in a protected origin, `field` is `signal` and the
`promise_id` slot carries a signal binding:

```text
signal_binding = field(UTF8(inbox))
                 || field(UTF8(signal))
                 || field(UTF8(messageId))

AAD = ASCII("DNP1")
      || u32be(1)
      || field(UTF8(key_alias))
      || field(UTF8(algorithm))
      || field(UTF8(origin))
      || field(signal_binding)
      || field(ASCII("signal"))
```

`field(signal_binding)` is a length-prefixed slot containing the three
length-prefixed identity fields. The nested length prefixes keep the binding
unambiguous without JSON canonicalization and separate it from the
`field(UTF8(promise_id))` slot used by promise Values.

`signal` is valid only for signal payloads. `param` and `value` remain the only
promise fields. A signal reader supplies inbox, signal, and messageId from its
local request or receipt context, never from the envelope.

A signal payload cannot be opened as a promise `value`, and a promise Value
cannot be opened as a signal. Swapping a signal payload between message IDs,
signal names, inboxes, or origins fails authentication. Errors report the
signal identity in place of the promise ID; that representation is error
context only and is not part of the AAD.

### Signal nonce

A protected signal payload uses a synthetic nonce so that a repeat of the same
logical send under the same alias is byte-identical and the engine dedupes it.
The nonce is:

```text
nonce = first 12 bytes of HMAC-SHA256(
          fingerprint_key_of_the_sealing_alias,
          ASCII("DNS1")
          || u32be(1)
          || field(signal_AAD)
          || field(canonical_plaintext))
```

`signal_AAD` is the complete AAD defined for signal payloads above.
`canonical_plaintext` is the exact canonical value encoding that is encrypted.
Both are length-prefixed with `field`, including the AAD even though its
inner fields are already length-prefixed. The HMAC uses the fingerprint key of the sealing alias, never the
encryption key. `DNS1` separates this use from the `DNP1` AAD and `DNF1`
argument fingerprints.

Distinct payloads collide on a synthetic nonce no more often than random
96-bit nonces. The equality revealed by nonce reuse is visible only within one
signal identity, which the engine's dedupe already reveals. Readers do not
verify how a nonce was produced.

A retry that crosses a key rotation uses the new current alias. Because the
alias is part of the signal AAD and selects the fingerprint key, the nonce and
ciphertext differ even for the same logical payload. The engine returns
`409 conflict`, not `duplicate: true`, for that retry. There is no automatic
cross-alias reconciliation.

## Key aliases and rotation

An alias matches `[A-Za-z0-9][A-Za-z0-9._~-]{0,63}`. It is opaque and must not
encode a customer, environment, key version meaning, or secret. Aliases are
unique within an origin's keyring. An alias is permanently bound to its key
pair; reusing it with different key bytes is a configuration error. Validated
configuration exposes read-only `keys` and `origins` mappings. A caller must
not replace a key entry under an existing alias. Rotation replaces the whole
configuration.

A keyring entry has this logical shape:

```json
{
  "encryptionKey": "base64url-without-padding, 32 bytes",
  "fingerprintKey": "base64url-without-padding, 32 different bytes",
  "readOnly": false
}
```

Exactly one entry per protected origin is named by `current` and has
`readOnly: false`. Retained old entries have `readOnly: true`. They remain
available for decryption and fingerprint verification but are never selected
for a new write. A request to seal with a read-only or otherwise non-current
alias is refused with `KeyNotFound`, even when the caller names that alias
explicitly.

Rotation has these steps:

1. Add the new entry to readers as read-only and deploy it everywhere that
   must read new values.
1. Mark the new entry as the sole current write entry and deploy writers.
1. Keep the old entry read-only for as long as any retained Value or
   fingerprint uses it.
1. Remove an old entry only after an authorized audit proves that no
   retained Value, schedule, outbox copy, snapshot, or restore set needs it.

Reading an old Value does not rewrite it. A deployment must never silently
re-encrypt history during rotation.

## Canonical value encoding

Protected payload plaintext and argument fingerprints use a deterministic
binary encoding of a JSON-compatible value:

| Value | Encoding |
| --- | --- |
| null | `0x00` |
| false | `0x01` |
| true | `0x02` |
| number | `0x03` followed by an IEEE-754 binary64 value in big-endian byte order |
| string | `0x04`, then `u32be(length)`, then UTF-8 bytes |
| array | `0x05`, then `u32be(element_count)`, then each encoded element in order |
| object | `0x06`, then `u32be(member_count)`, then each key and encoded value |

Object keys are sorted by their unsigned UTF-8 bytes. Each key is encoded as
`u32be(length)` followed by its UTF-8 bytes. Duplicate keys are rejected. No
Unicode normalization is applied. Strings and object keys must be valid
Unicode scalar sequences. Unpaired UTF-16 surrogates are rejected.

Numbers must be finite. If the binary64 value is an integer, its absolute
value must not exceed 2^53 - 1. Larger integer-valued numbers must be rejected
rather than silently rounded. Negative zero is encoded as positive zero.
Applications that need larger exact integers encode them as strings at the
application schema level. Binary64 conversion is intentional: it gives all
SDKs the same numeric equality and avoids language-specific JSON number
formatting.

Decoders reject unknown tags, truncated values, trailing bytes, duplicate
keys, and non-canonical object-key order. This makes the encoding suitable for
both exact ciphertext comparison and keyed equality checks. Canonical
encoding is also the equality rule for protected replay results: `true` and
`1` differ, while `1` and `1.0` are equal. Encoders and decoders translate
recursion failures to `UnsupportedEnvelope` with reason `invalid_plaintext`.
Acyclic values keep their normal behavior.

Protected local execution must pass inline and detached children the same
logical argument values that a remote worker decodes, including canonical
number normalization. It must not pass raw host values to a local child while
a remote child receives decoded values.

Envelope version 1 and fingerprint version 1 both bind this encoding. A change
to tag values, field order, number normalization, or key sorting requires a
new envelope or fingerprint version.

## Argument fingerprints

Protected child arguments use a keyed fingerprint in `workflow:args`. The
format is:

```text
v1.<key_alias>.<base64url-without-padding HMAC-SHA256>
```

Because an alias may contain a dot, parse the `v1.` prefix first and treat the
final dot as the separator before the HMAC. The text between them is the
alias. The HMAC is exactly 32 bytes after base64url decoding.

The HMAC uses the fingerprint key from the named alias, never the encryption
key. Its message is:

```text
ASCII("DNF1")
|| u32be(1)
|| field(UTF8(key_alias))
|| field(UTF8(origin))
|| field(canonical_arguments)
```

`canonical_arguments` is the canonical value encoding of the logical argument
value. The promise ID is deliberately absent so equal arguments at different
child positions have equal fingerprints. Function identity remains a separate
check. The origin is present so the same arguments in different origins do
not expose cross-origin equality.

Fingerprint verification recomputes the HMAC and compares it in constant
time. A malformed or unkeyed fingerprint returns `UnsupportedEnvelope`. An
unknown fingerprint key alias returns `KeyNotFound`. A valid fingerprint that
does not match the current arguments is replay divergence, not
`AuthenticationFailed` and not an application retry.

Some fingerprinted values contain other fingerprints, such as a race choice
that records each branch's argument fingerprint. A verifier recomputes those
nested fingerprints with the alias recorded in the outer fingerprint, not the
current alias, so a key rotation does not turn an unchanged race into replay
divergence.

## Structured failures

An application failure uses the same protected codec path and canonical value
encoding as a result. Its logical value has this shape:

```json
{
  "name": "PaymentDeclined",
  "message": "The payment was declined",
  "cause": {
    "name": "ProviderError",
    "message": "The issuer declined"
  },
  "detail": {
    "code": "do_not_honor",
    "retryable": false
  }
}
```

`name` and `message` are required strings. `cause` is optional and may be a
nested failure object or another JSON value. `detail` is optional arbitrary
JSON. A rejected Value must decrypt to an object with string `name` and
`message` fields. A writer refuses any other rejected value, and a reader
checks the shape after authentication. Resolved values remain arbitrary. If
extracting a failure's `name`, `message`, `cause`, or `stack` raises, the SDK
reports `UnsupportedEnvelope` with reason `invalid_plaintext` instead of the
raw exception. The only clear failure classification is `workflow:error` from
this allowlist:

```text
application
interrupted
invalid_input
payload_too_large
retry_policy_mismatch
decode_failed
protection_failed
```

Every protected rejection carries exactly one `workflow:error` header from
this allowlist. A resolved Value must not carry it. A `param` Value must not
carry it either; an SDK refuses to seal one with `UnsupportedEnvelope` reason
`forbidden_clear_metadata`. A reader rejects an unknown value or a header on
the wrong outcome as `UnsupportedEnvelope`.

A reader opens and authenticates a protected rejection before it acts on the
`workflow:error` value. An `interrupted` header on a Value that fails to open
is reported as that protection failure, not as an interruption.

`application` means the encrypted failure object is authoritative. The other
values preserve low-cardinality operational handling. `decode_failed` is a
legacy terminal marker. New protection failures use `protection_failed` and
follow the parking rules below.

Stack traces are not persisted by default. If an SDK explicitly enables stack
capture, it stores the stack in an encrypted-only `stack` field on the failure
object. The field never appears in clear headers, logs, traces, inspection
summaries, or error messages. When stack capture is off, an SDK removes any
`stack` field from a caller-supplied failure object and its nested causes
before sealing. An error message built from a protected failure uses only its
`name` and `message`. Race rejection messages follow the same rule, while
the structured reason remains available separately. Raw decoder, decryptor,
and JSON parser exceptions are never encoded as failure values. A detached
child whose application failure cannot be encoded must be settled with a
redacted `protection_failed` failure instead of being left pending.

## Protected-origin configuration

Each SDK exposes the same logical configuration at its public client and
worker entry points:

```json
{
  "origins": {
    "orders": {
      "current": "b29c",
      "keys": {
        "b29c": {
          "encryptionKey": "<32 bytes>",
          "fingerprintKey": "<32 different bytes>",
          "readOnly": false
        },
        "a7f3": {
          "encryptionKey": "<32 bytes>",
          "fingerprintKey": "<32 different bytes>",
          "readOnly": true
        }
      }
    }
  },
  "failureStacks": false
}
```

The serialized form is illustrative. Each SDK may use its idiomatic secret or
byte type, but it must preserve these semantics:

| SDK | Required public configuration surface |
| --- | --- |
| TypeScript | `payloadProtection` on client, worker, schedule, replay, and inspection options. Protected encoding and decoding use asynchronous codec methods. A synchronous path must fail rather than bypass protection. |
| Python | `payload_protection=` on `Client` and `Worker` constructors and equivalent schedule, replay, and inspection entry points. The configured codec must be injected instead of constructing a fresh clear codec. |
| Rust | `payload_protection` in client and worker configuration, with the configured codec passed through context, schedule, replay, and inspection paths. Module-level clear codec helpers must not bypass it. |
| Elixir | `payload_protection:` in client, worker, schedule, replay, and inspection options. The fixed codec must delegate to the configured protection implementation. |

Configuration validation must reject an origin without a current entry, an
alias with a missing or wrong-length key, equal encryption and fingerprint
keys, an unknown current alias, a current entry marked read-only, or any
other writable entry. Key bytes must never appear in debug formatting,
errors, logs, traces, or serialized configuration.

When a client is constructed with an existing transport that exposes a
routing origin, protection uses that same origin. If the known transport
origin differs from the configured protection origin, construction fails
before any protected write. A transport with no exposed origin keeps the
configured origin.

The configuration is required on every reader. A worker with only the new key
must return `KeyNotFound` for an old Value and park the run. Adding the old
read-only entry lets the same run continue without re-executing completed
effects.

## Typed errors and outcomes

All protection errors are typed and redacted:

| Type | Detection | Safe fields | Outcome |
| --- | --- | --- | --- |
| `KeyNotFound` | The envelope or fingerprint names an alias absent from the configured keyring, or a write has no current key. | Alias, origin, field, promise ID or signal identity. | Existing durable run is parked. New write is refused. No application retry. |
| `AuthenticationFailed` | AES-GCM tag verification fails, including wrong key bytes under a known alias, tampering, or AAD mismatch. | Alias, origin, field, promise ID or signal identity. | Existing durable run is parked. New write is refused. No application retry. |
| `UnsupportedEnvelope` | Envelope is missing or malformed, outer encoding is not canonical base64url, version or algorithm is unsupported, clear metadata is forbidden, a clear Value appears in a protected origin, a protected Value appears without protected configuration, or schedule binding is unsupported. | Stable reason code, alias when present, origin, field, promise ID or signal identity. | Existing durable run is parked. New write is refused. No application retry. |

For a signal payload, the promise ID position in error context holds the
signal identity. That representation is error context only and is not part of
the AAD.

### Reader procedure and reason codes

A strict protected reader checks a Value in this order and returns the first
failure. Each conformance vector contains exactly one failure, so an SDK that
follows this order produces the vector's `expectedError` and
`expectedReason`.

| Step | Check | Type | Reason |
| --- | --- | --- | --- |
| 1 | The Value is an object. | `UnsupportedEnvelope` | `invalid_value` |
| 2 | `headers`, when present, is an object of string values. | `UnsupportedEnvelope` | `invalid_headers` |
| 3 | The alias header matches the alias pattern. | `UnsupportedEnvelope` | `invalid_key_alias` |
| 4 | `workflow:error` is in the error-kind allowlist, and no other header is present. | `UnsupportedEnvelope` | `forbidden_clear_metadata` |
| 5 | The alias header is present. | `UnsupportedEnvelope` | `missing_key_alias` |
| 6 | `data` is a non-empty string. | `UnsupportedEnvelope` | `missing_envelope` |
| 7 | The field is `param` or `value` for a promise Value, or `signal` for a signal payload with its local signal binding. | `UnsupportedEnvelope` | `invalid_field` |
| 8 | `data` is canonical base64url without padding. | `UnsupportedEnvelope` | `invalid_envelope_encoding` |
| 9 | The decoded bytes are UTF-8 in the exact version 1 serialization. | `UnsupportedEnvelope` | `malformed_envelope` |
| 10 | `v` is `1`. | `UnsupportedEnvelope` | `unsupported_version` |
| 11 | `alg` is `A256GCM`. | `UnsupportedEnvelope` | `unsupported_algorithm` |
| 12 | The keyring contains the alias. | `KeyNotFound` | `key_not_found` |
| 13 | `nonce`, `ciphertext`, and `tag` are canonical base64url without padding. | `UnsupportedEnvelope` | `invalid_nonce`, `invalid_ciphertext`, or `invalid_tag` |
| 14 | The nonce is 12 bytes and the tag is 16 bytes. | `UnsupportedEnvelope` | `invalid_envelope` |
| 15 | AES-GCM opens the ciphertext with the reconstructed AAD. | `AuthenticationFailed` | `authentication_failed` |
| 16 | The plaintext is a canonical value encoding. | `UnsupportedEnvelope` | `invalid_plaintext` |

Step 9 accepts a non-negative decimal `v` without leading zeros and no greater
than 2^53 - 1, and an `alg`
of ASCII letters, digits, and hyphens, so that steps 10 and 11 can report an
unsupported version or algorithm separately from a malformed envelope. Step 16
runs only after authentication, so it reports a writer that sealed invalid
plaintext with a valid key.

A fingerprint parser returns `UnsupportedEnvelope` with reason
`invalid_fingerprint` for any malformed fingerprint, and `KeyNotFound` with
reason `key_not_found` for an unknown fingerprint alias. A protected
`schedule.create` returns `UnsupportedEnvelope` with reason
`schedule_binding_unsupported`.

The public error message is a fixed message derived from the type and reason.
It must not contain plaintext, key bytes, ciphertext, a raw crypto exception,
a JSON parser message, or a stack.

`park` has the meaning defined by the
[error decisions guide](error-decisions.md): stop processing this item and
keep the worker alive. In this phase it is an operational state, not a new
engine record. The worker must:

- leave the durable run non-terminal and preserve its identity;
- avoid invoking application code for the failed Value;
- avoid incrementing application retry or failure counters;
- avoid fulfilling, rejecting, resolving, or releasing the item as an
  application failure;
- suppress immediate reacquisition by the same unchanged configuration and
  emit only the redacted typed error.

A corrected key or configuration may resume the same durable run. A client
reading a terminal result receives the typed error directly; there is no
worker item to park. A write that fails before sending a mutation has no
durable run to park and may be retried with the same identity only after the
configuration is corrected.

### Proposed error-decision rows

These rows are proposed for the shared error decision table. The table itself
is owned elsewhere.

| Condition id | Detection | Typed error | Mutation may have applied | Safe next action | Application retry | Effect authorized |
| --- | --- | --- | --- | --- | --- | --- |
| `protected_value_key_not_found` | Alias absent while opening a retained Value or fingerprint. | `KeyNotFound` | no | `park` | no | no |
| `protected_value_authentication_failed` | Tag or AAD verification fails. | `AuthenticationFailed` | no | `park` | no | no |
| `protected_value_unsupported_envelope` | Envelope missing, malformed, unsupported, non-canonical, or clear in a protected origin. | `UnsupportedEnvelope` | no | `park` | no | no |
| `protected_value_forbidden_metadata` | A tag or header is outside the protected allowlist. | `UnsupportedEnvelope` | no | `park` on read; correct the writer on a new write | no | no |
| `protected_fingerprint_invalid` | Fingerprint is unkeyed, malformed, or uses an unsupported fingerprint version. | `UnsupportedEnvelope` | no | `park` | no | no |
| `protected_write_key_unavailable` | Current write key is missing or invalid before a mutation is sent. | `KeyNotFound` | no | Correct configuration, then retry the same identity if still desired | no automatic retry | no |
| `protected_schedule_binding_unsupported` | A protected schedule template would be copied across occurrence promise IDs. | `UnsupportedEnvelope` | no | Do not create the schedule in this phase | no | no |

## Replay, inspection, logs, and reveal

Replay and inspection redact protected Values by default. Redaction happens
before base64 decoding or JSON rendering. A protected summary has this shape:

```json
{
  "redacted": true,
  "keyAlias": "a7f3",
  "envelopeVersion": 1,
  "algorithm": "A256GCM",
  "field": "value",
  "encodedBytes": 318
}
```

If the envelope cannot be parsed safely, the summary contains only
`{"redacted":true,"reason":"protected"}`. It never contains a plaintext
prefix, decoded ciphertext, failure message, stack, cause, or detail.

The rules apply to:

- SDK replay reports and batch replay results;
- CLI journal, run listing, run inspection, and local inspection output;
- engine inspection renderers, which must at minimum detect the alias header
  and redact it without decoding the data;
- SDK logs, worker logs, trace callbacks, and error reporters;
- exported reports and support bundles.

When an origin is configured as protected, every Value is redacted, including
a malformed or clear Value with no alias. Without origin policy, the alias
header is the minimum signal that a Value must be redacted rather than
decoded.

Raw administrative state reads may return the stored envelope, but they must
not decrypt it. They must not base64-decode it into a human-readable summary.

In-process typed replay remains available to an authorized caller. It uses the
configured keyring, compares typed values in memory, and returns typed results
to that caller. Its serialized report is redacted unless the caller uses the
reveal operation. A protected replay report keeps typed values available in
process, but its default string and exported forms replace decrypted results,
failure text, and child failure stacks with a redacted marker. Clear reports
stay unchanged. Live execution and replay return the same logical value: a
live inline child returns the decoded retained settlement, not the original
in-memory object.

Reveal is a separate, explicitly authorized and audited operation. It is not a
formatting flag that silently enables decryption everywhere. An audit record
contains the actor or caller identity, operation, origin, promise ID, field,
key alias, timestamp, and request or correlation ID. It never contains the
revealed value, key bytes, or a reusable credential.

Trace and log export follows the same boundary. An exporter that needs
application values must use the reveal authorization path rather than
receiving them by default.

## Restore

Restore keeps the stored bytes and the old read-only keys. It does not
re-encrypt history.

An SDK-aware restore tool produces a receipt like this:

```json
{
  "format": "durable-nats-protection-restore/v1",
  "origin": "orders",
  "requiredKeys": [
    {
      "alias": "a7f3",
      "purposes": ["decrypt", "fingerprint"],
      "envelopeVersions": [1],
      "algorithms": ["A256GCM"]
    },
    {
      "alias": "b29c",
      "purposes": ["decrypt", "fingerprint"],
      "envelopeVersions": [1],
      "algorithms": ["A256GCM"]
    }
  ],
  "fields": ["param", "value"],
  "oldKeysReadOnly": true
}
```

The receipt lists every alias and envelope version needed by the restored
set. It covers root inputs, child inputs and results, failures, external
settlements, version markers, retained schedules, outbox copies, and current
and retained state chunks. A restore is not ready until every required alias
is present and an authorized sample for each alias, version, and field opens
successfully. Aliases referenced only by retained `workflow:args`
fingerprints are listed with the `fingerprint` purpose and no envelope
versions or algorithms unless a Value envelope also uses the alias.

The replacement workers, clients, replay tools, and inspection tools receive
the union keyring before they read old runs. A missing alias produces
`KeyNotFound` and keeps the restore incomplete. Re-encryption is a separate
maintenance operation with its own authorization, dry run, progress record,
failure handling, and audit receipt. It is never an implicit restore step.

## Library choices

The format uses primitives available in standard or common libraries. Signal
nonces use the HMAC-SHA256 primitive in the final column.

| SDK | AES-256-GCM | Random promise nonce | HMAC-SHA256 and base64url |
| --- | --- | --- | --- |
| TypeScript | `node:crypto` `createCipheriv` and `createDecipheriv` with `aes-256-gcm` | `randomBytes(12)` from `node:crypto` | `createHmac("sha256")` and `Buffer` `base64url` encoding |
| Python | `cryptography` AESGCM | `os.urandom` or the library nonce generator | `hmac`, `hashlib`, and `base64.urlsafe_b64encode` |
| Rust | `aes-gcm` with the `aead` API | `OsRng` through the `aead` rand feature | `hmac`, `sha2`, and the `base64` URL-safe engine |
| Elixir | `:crypto.crypto_one_time_aead/6` with `:aes_256_gcm` | `:crypto.strong_rand_bytes/1` | `:crypto.mac/4` and `Base.url_encode64(padding: false)` |

All four libraries support a 12-byte nonce and a 16-byte tag. The conformance
generator uses only Node built-ins so it has no dependency or install step.
The AAD and canonical value encoding need only byte buffers and big-endian
integer writes, so they need no third-party serialization package.

## Conformance

The vectors in `conformance/payload_protection/vectors.json` are shared by all
four SDKs. They contain fixed test-only keys, fixed promise nonces, synthetic
signal nonces, positive Values, negative Values with expected typed errors,
signal payload cases, and fingerprint cases.

The generator also validates itself:

```sh
mise exec -- node conformance/payload_protection/generate.mjs --check
```

Signal cases use a `signal` object with `inbox`, `signal`, and `messageId`
when the reader field is `signal`, and the reader reconstructs the AAD with
the signal binding. Cross-domain cases carry the field and context stored on
the entry. Negative signal cases cover a swapped message ID, inbox, and signal
name, plus a signal payload opened as a promise `value` and a promise `value`
opened as a signal.

Each SDK must consume the same positive and negative cases. A high-level codec
test may additionally verify logical value round trips, but it must not replace
the exact byte-level open and seal checks.

## Phases

### SDK strictness

Implement the envelope, keyring, metadata allowlists, keyed fingerprints,
structured failures, redaction, restore receipts, and conformance cases in all
four SDKs. Protected schedule creation remains refused as described above.
The engine remains value-opaque. This phase prevents accidental clear writes
by participating SDKs and is a guardrail.

### Engine envelope check

Add an origin-level engine policy that recognizes the protected envelope and
rejects a missing or unsupported envelope on writes. The engine must not treat
the alias header or any other marker as proof of encryption. A structural
check without authentication remains a guardrail. Any authenticated engine
check needs a separate key-custody and authorization design.

### Later schedule and maintenance work

Design occurrence-safe schedule encryption, a queryable protection-park
surface, and explicit audited re-encryption. These items must preserve the
promise-ID binding, old-key reads, and the no-application-retry rule.
