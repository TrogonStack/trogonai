# Payload protection vectors

Shared conformance cases for protected durable payloads. The normative format
is [the payload protection contract](../../docs/payload-protection.md).

## Files

- `vectors.json` contains fixed test keys, positive protected Values, negative
  Values with expected typed errors, signal payload cases, and fingerprint
  cases. Promise entries carry fixed test nonces. Signal entries use the
  synthetic nonce derivation.
- `generate.mjs` regenerates `vectors.json` using only Node built-ins. It also
  opens every positive Value, checks every negative Value, and verifies every
  fingerprint.

The key material and nonces are test-only. Do not use them in a deployed
system. The generator also checks that one signal identity and payload seal to
the same `wireValue` on every run, and that a different messageId derives a
different nonce.

## Run

```sh
mise exec -- node conformance/payload_protection/generate.mjs --check
```

Run the generator without `--check` only after an intentional contract change.
Review the resulting diff.

## Consume the vectors in an SDK

Register `testMaterial.keys` as the test keyring. Each key entry contains an
encryption key and a separate fingerprint key, both encoded as
base64url without padding.

For each `positive` entry:

1. Read `origin`, `field`, and `alias` as the local protection context. A
   promise Value supplies `promiseId`; a signal payload supplies a `signal`
   object with `inbox`, `signal`, and `messageId`, and the reader builds the
   signal binding defined in the contract.
1. Open `wireValue` with the named alias, the context, and the envelope rules.
1. Compare the plaintext bytes with `plaintextBase64`.
1. Decode those plaintext bytes with the contract's canonical value encoding
   and compare the logical value with `value`.
1. Reconstruct the AAD and compare it with `aad`.
1. Seal the same plaintext and compare the complete `wireValue`. For a promise
   entry, use the low-level seal operation with the supplied `nonce` and
   `plaintextBase64`; do not substitute the SDK's own JSON serializer for the
   supplied plaintext bytes. A signal entry has
   `"nonceDerivation": "synthetic-v1"`; use the SDK's normal signal seal path,
   which derives the nonce from the alias fingerprint key, signal AAD, and
   canonical plaintext as defined in the contract. Do not inject the entry's
   `nonce` field into that path. It is the expected derived nonce for
   comparison.

A high-level codec test can also verify a logical round trip. It does not
replace these byte-level checks.

For each `negative` entry, run the strict protected reader with the entry's
context and keyring. The reader opens the envelope and then decodes the
plaintext, following the reader procedure in the contract. The result must be
exactly `expectedError`; when present, `expectedReason` must also match. Do
not accept a raw base64, JSON, or crypto exception in place of the typed
error.

Signal entries use a `signal` context object when the reader field is
`signal`; cross-domain entries carry the field and context stored on the
entry. The negative set covers a swapped message ID, a swapped inbox, a
swapped signal name, a signal payload opened as a promise `value`, and a
promise `value` opened as a signal. The last two prove that `signal` and the
promise fields are separate domains.

Most negative entries use the shared test keyring. `useKeyFromAlias` replaces
the named test key with another test key to exercise a wrong key under the
same alias. An entry with `operation: "schedule.create"` tests the SDK's
protected schedule refusal, not an envelope open.

For each `fingerprints` entry, canonicalize `arguments` with the contract's
binary encoding, compare `canonicalArgumentEncoding`, compute HMAC-SHA256 with
the alias's fingerprint key, and compare `expectedFingerprint`. Entries with
`sameFingerprintAs` must produce the same fingerprint. Entries in
`invalidFingerprints` must be rejected with their stated typed error.

The same cases run in all four SDKs. Cross-SDK replay still requires the
existing codec and journal compatibility described in the public contract.
