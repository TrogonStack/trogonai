# Payload protection

Elixir implements the
[payload protection contract](../../../docs/payload-protection.md) for
workflow inputs, results, failures, child values, external settlements,
recorded values, and signal payloads. Keys stay in the client, worker, local,
replay, or inspection process. The contract is normative; this page covers the
Elixir surface.

## Install

Protection uses OTP `:crypto` and needs no additional Hex dependency. The
algorithms are AES-256-GCM for values and HMAC-SHA256 for argument
fingerprints and synthetic signal nonces.

## Configure an origin

The client `group` is the protection origin. Every client, worker, local
runner, replay call, and inspection caller that reads or writes the origin
needs the same keyring. Key entries, aliases, rotation, and read-only semantics
are defined in
[the contract](../../../docs/payload-protection.md#protected-origin-configuration).

```elixir
protection =
  DurableNats.PayloadProtection.new(%{
    "orders" => %{
      "current" => "k2",
      "keys" => %{
        "k2" => %{
          "encryptionKey" => {:binary, encryption_key_k2},
          "fingerprintKey" => {:binary, fingerprint_key_k2},
          "readOnly" => false
        },
        "k1" => %{
          "encryptionKey" => {:binary, encryption_key_k1},
          "fingerprintKey" => {:binary, fingerprint_key_k1},
          "readOnly" => true
        }
      }
    },
    "failureStacks" => false
  })

{:ok, client} =
  DurableNats.Client.connect(
    "nats://127.0.0.1:4222",
    "http://127.0.0.1:8080",
    group: "orders",
    payload_protection: protection
  )

{:ok, worker} =
  DurableNats.Worker.start_link(client, functions)
```

Each key is either a 32-byte binary wrapped as `{:binary, bytes}` or a string
of base64url-without-padding text that decodes to exactly 32 bytes. A bare
string is always parsed as base64url text, never as raw key bytes. The
encryption and fingerprint keys in one entry must differ. Inspection output
omits key bytes.
`DurableNats.Local.client(local, group: "orders", payload_protection: protection)`
and `DurableNats.Local.run_until_idle(local, functions, payload_protection: protection)`
use the same configuration. A worker inherits the client's configuration;
pass `payload_protection:` to the worker only to configure it directly.

In a protected origin, pass logical values to the high-level APIs:

```elixir
{:ok, _promise} =
  DurableNats.Client.create_promise(client, "order-1",
    param: %{"order_id" => "order-1"}
  )

{:ok, _promise} =
  DurableNats.Client.resolve_promise(client, "order-1", %{"status" => "paid"})

{:ok, _promise} =
  DurableNats.Client.start_workflow(client, "order-1", "process_order",
    param: [%{"order_id" => "order-1"}]
  )
```

Do not pre-encode values with `DurableNats.Codec.encode/1` in a protected
origin. The protected codec selects the current alias, encrypts the canonical
value encoding, and binds the Value to its origin, promise ID, and field.
Unprotected origins keep the existing caller-supplied wire-value behavior.

## Failure values

A rejected Value uses the same encrypted path. Its logical failure object may
contain `name`, `message`, `cause`, and `detail`; only the key alias and the
`workflow:error` classification are clear. The message, cause, stack, and
detail stay inside the sealed Value and do not appear in SDK logs, inspection
summaries, or replay exports.

`failureStacks` defaults to `false`. When it is false, the SDK removes a
`stack` field from a caller-supplied failure object and from each nested cause
before sealing. When it is true, supplied stacks stay inside the encrypted
Value. A protected child rejection's error message and Inspect output use
only the failure name and message; the full decoded reason remains available
on the error struct for the authorized in-process caller.

## Rotation and replay

Rotation, retained read-only keys, and the restore receipt are defined in
[the contract](../../../docs/payload-protection.md#key-aliases-and-rotation).
Reading an old Value does not rewrite it. Keep the old entry read-only until an
authorized audit proves no retained Value or fingerprint needs it.

Pass the same protection configuration to replay:

```elixir
{:ok, report} =
  DurableNats.Replay.replay(client, functions, "order-1",
    payload_protection: protection,
    origin: "orders"
  )
```

Replay returns typed decoded values to the authorized in-process caller.
`inspect/2`, `to_string/1`, and JSON encoding of protected reports and
summaries redact those values. Use `DurableNats.Codec.redact(value, context)`
when rendering an individual protected Value: the summary contains only the
alias, envelope version, algorithm, field, and encoded byte count.

Protected schedule creation is refused before writing with
`DurableNats.UnsupportedEnvelope` and reason
`:schedule_binding_unsupported`; see
[the schedule limitation](../../../docs/payload-protection.md#schedule-limitation-in-the-sdk-strictness-phase).

## Compensation metadata

Compensation action children may carry only the four allowlisted
compensation tags. `workflow:compensation` is exactly `true`,
`workflow:compensation-action` is 1 to 256 UTF-8 bytes with no Unicode
control characters in U+0000 to U+001F or U+007F to U+009F, and
`workflow:compensation-idempotent` is exactly `true` or `false`. Action IDs
passed to the low-level compensation API follow the same character rule.
`workflow:compensation-retry` is a JSON object of at most 256 bytes with
exactly `maxAttempts`, `baseDelayMs`, `maxDelayMs`, `multiplier`, and
`jitter`: a positive integer or `"infinity"` for `maxAttempts`, non-negative
integers no greater than 2^53 - 1 for both delays, a finite number of at
least 1 for `multiplier`, and a boolean for `jitter`. `maxAttempts` is an
integer from 1 to 2^53 - 1 or the string `"infinity"`. Any other shape, key,
or value is refused on seal and on read with
`DurableNats.UnsupportedEnvelope` reason `:forbidden_clear_metadata`.

The Value headers `workflow:compensation-outcome` and
`workflow:compensation-evidence` are forbidden in a protected origin. An
unknown action outcome is a rejected Value with `workflow:error`
`application` whose encrypted failure object carries
`detail.compensationOutcome` set to `unknown` and optional
`detail.evidence`. Evidence is at most 2048 UTF-8 bytes with no null byte.
The reader authenticates and decodes the Value before it reads the marker.

Only a rejected action Value is read for the marker. Resolved actions are
completed from their promise state. Timed-out, canceled, and empty Values are
not decoded for classification. An interrupted settlement remains unknown
without reading the Value.

A missing key alias, unknown key, failed authentication, or corrupt envelope
does not classify the action. The read follows the same protection-failure
path as any other protected child read, leaving the run for reconciliation
instead of reporting the action as failed or unknown. An evidence callback
that needs the decoded Value has the same behavior. An action that does not
need a decoded Value, such as a resolved child without an evidence callback,
can be reported completed without reading it.

The low-level `DurableNats.Compensation.begin/3` accepts either `nil` for
`original_failure` or a Value with the protected envelope data form, a valid
`durable-nats:key-alias` header, and only allowlisted Value headers. A
plaintext map, a missing envelope, or a forbidden header raises
`DurableNats.UnsupportedEnvelope` with the same reason the envelope reader
uses. Clear origins keep their existing behavior.

The root compensation failure is sealed for the root promise id, not the
failed child's id. `child_id` is operator metadata only and never selects the
authentication id. The worker authenticates a child's stored failure under
the child id before re-sealing it for the root with the same error kind. A
timed-out or canceled child has no stored Value, so the workflow's own
failure is sealed for the root instead.

## Signal payloads and errors

Signal payloads use the `signal` field and the signal binding defined in
[the contract](../../../docs/payload-protection.md#signal-payloads). Send and
receive take the inbox, signal name, and message ID from the local call or
receipt. Protected sends derive the synthetic nonce defined in
[the contract](../../../docs/payload-protection.md#signal-nonce). Repeating the
same send under the same current alias produces a byte-identical payload and
returns `duplicate: true`.

A retry that crosses key rotation uses a different current alias, produces a
different payload, and returns a `409 conflict`. The SDK does not reconcile
protected sends across aliases.

Protection errors are `DurableNats.KeyNotFound`,
`DurableNats.AuthenticationFailed`, and
`DurableNats.UnsupportedEnvelope`. Their messages never include plaintext,
key bytes, ciphertext, or raw crypto parser errors. Existing worker runs are
left non-terminal without consuming an application retry. The typed-error
fields and reader order are defined in
[the contract](../../../docs/payload-protection.md#typed-errors-and-outcomes).
