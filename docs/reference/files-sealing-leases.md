# Files sealing lease wire contract

Files writers and download services request short-lived data-key leases from
the platform secrets service. The contract covers the tenant's
`<tenant>.OBJ_files` series. A stored whole-object envelope supplies the exact
generation and ordered wraps needed to open it. The service selects the
current generation for a seal.

[Sealed content and custody](../adr/0083-sealed-content-envelope.md) ·
[Bus principal](../adr/0082-bus-principal-from-subject-and-edge-proof-of-possession.md) ·
[Files download authorization](../adr/0108-files-domain-owns-provider-file-import-and-storage.md#10-board-authorizes-the-reader-files-issues-a-tenant-bound-single-use-ticket-and-bytes-come-from-a-separate-origin)

## Core NATS boundary

The request is a binary `trogonai.platform.sealing.v1.SealingLeaseRequest` sent
in `PLATFORM` on this subject.

```text
<tenant>.sealing.v1.lease.service.<principal_id>.OBJ_files.<operation>
```

The subject's first token is the tenant account NKey and `service` is the
workload's principal kind. The ID uses the ADR 0082 subject-principal mapping.
The terminal is `seal` or `open`. The receiver derives all four authorization
inputs from the delivered subject. NATS admission must bind a workload to its
own principal position and authorized tenant, store and operation. The service
checks the corresponding live grant before dispatching to custody. It requires
the selected request arm and its series to match the subject. Headers and
the requester's public curve key carry no authorization.

The Files worker holds seal grants only. The download workload holds open
grants for the Files stores that tenant provisioning admitted. The downloader
requests a lease only for a tenant from a verified download ticket. Request
subjects without an authenticated service principal, malformed bodies and
invalid curve public keys are rejected before reservation or unwrap.

| Request arm | Fields and boundary checks |
| --- | --- |
| `seal` | `series_id` and `requested_units` in 1–4096. One unit covers each started MiB, with a minimum of one. The issuer reserves those exact units against the current generation before granting. This field limit is for one seal. The separate generation cap is 2³⁰ units. |
| `open` | `key_ref` and `wrapped_deks` from the stored envelope. Generation starts at one. The list has one or two wraps with distinct opaque KEK references. Custody authorizes the KEKs, wrapping algorithms and order against tenant state, then unwraps the exact supplied bytes under the requested series and generation binding. The platform wrap comes first and the customer wrap is mandatory for the customer-managed tier. |
| `requester_xkey` | A new 56-character public curve NKey for each request. The recipient's private key stays with the requester. The service verifies the NKey type and checksum. |

A wrap's KEK reference is 1–4096 UTF-8 bytes, and its opaque adapter payload
is 1–65,536 bytes. The existing `DataKeyRef` and `DekWrap` carry their
published fields. The lease profile applies these bounds without changing
stored envelopes.

## Reply and authenticated plaintext

The binary `SealingLeaseReply` goes to the request's original inbox. A reply
contains exactly one outcome. `xkey_sealed_grant` contains the NATS authenticated
`xkv1` box for one binary `SealingLeaseGrant`. The sender uses the secrets
service's private curve key and the request's public curve key. The holder
opens it with its ephemeral private key and the service public key authenticated
in boot material. The native NATS curve box encoding is the `xkv1` prefix,
a 24-byte nonce and the NaCl box output. Prefix and length checks describe
framing. Only successful authenticated opening and validation of the inner
message can grant access.

The refusal arm contains a reason code and confers no authority. A missing,
unrecognized or malformed reply also grants no access.

| Refusal | Meaning |
| --- | --- |
| `NOT_GRANTED` | The delivered scope or operation lacks a matching grant. |
| `SERIES_NOT_READY` | The series has no ready sealed-store state or required reconciliation has not completed. |
| `UNKNOWN_KEY_REF` | Custody cannot resolve the requested stored generation for the series. |
| `KEY_USE_DENIED` | A mandatory key authority denied use. |
| `PROVIDER_UNAVAILABLE` | An authorized custody operation could not complete. The caller may retry within its own operation deadline. A new seal request can consume a new reservation. |
| `INTEGRITY_FAILURE` | Stored key or wrap metadata, binding or cryptographic integrity failed. |

The issuer returns custody-specific reasons only after admitting the request.
The issuer records diagnostics in its authorized audit path. This wire
profiles the caller refusal as a code only. ADR 0083 calls for naming a key
locator on reconciliation refusal, while the
[key routing decision](../adr/0030-customer-controlled-key-backend-routing.md)
keeps provider locators adapter-private. The custody owners must resolve which
caller-visible opaque reference, if any, satisfies that diagnostic requirement
before adding one to the wire.

| Grant field | Validation after opening the box |
| --- | --- |
| `key` | The exact Files series, nonzero generation and bounded ordered wraps. An open requires equality with the entire request key and wrap list. A seal names the issuer-selected generation and retains the returned wraps with the ciphertext. |
| `data_key` | The 32-byte derived data key for this generation. |
| `seal` or `open` | Must match the request arm. The seal arm carries the 32-byte derived naming key and the exact reserved unit count. The holder can spend those units once before its deadline. The open arm is empty. |
| `lifetime` | A duration between 54 and 60 seconds inclusive. It is jittered and capped by the issuer's cached entry, which expires within 60 seconds of provider unwrap. The issuer unwraps again if fewer than 54 seconds remain. The holder computes its deadline from request send time using a monotonic clock. Receipt, retry and cache access never extend it. |
| `issuer_invalidation_revision` | The latest applied invalidation revision for the granted series, or zero if the issuer has applied none. The holder checks it against its own per-series watermark before use. |
| `bucket_cutover_at` | Required nonzero positive timestamp recording the Files store's sealing-required start. Files never falls back to plaintext. |

An xkv1 box is 45–147,456 bytes, including 44 bytes of framing and
authentication overhead. Limit the encoded request to 147,456 bytes, the
encoded reply to 147,460 bytes and the decrypted grant to 147,412 bytes before
decoding each. Those ceilings leave room for two maximum-size wraps and their
metadata. Each receiver must reject unknown fields and duplicate singular
fields, including multiple instances of a oneof arm or multiple arms, at the
binary boundary before a permissive decoder can discard or merge them.
Schema rules express validated message shape. They cannot authenticate the
subject, distinguish wire duplicates after decoding, or open an xkey box.

The inner grant holds derived keys only. Shares, provider locators and
private curve keys stay out of it. Implementations keep decrypted buffers and
usable key copies zeroizing and exclude them from logs, traces and durable
records. The Rust generated bindings represent wire fields. The runtime
boundary owns those validation and custody guarantees.

## Invalidation and expiry

`SEALING_KEY_INVALIDATIONS` is a history-one KV bucket in `PLATFORM` with a
one-hour maximum age. Each entry's key is the exact series ID, its value is
`SealingKeyInvalidation` and its ordering comes from the KV entry revision.
The body carries a reason for disablement, destruction, mandatory backend use
denial or compromise. It does not duplicate the series or revision.

The issuer enforces provider disablement, evicts locally and writes an
invalidation for each affected series. Holders evict every cached generation
and wrap variant on any entry for the series, including an undecodable value.
They record the entry revision, start with `watch_with_history` and resume
with `watch_from_revision`. They refuse a grant whose issuer revision predates
their last observed revision for that series. The issuer tracks invalidations
under the same rules. A holder without a current watch takes no new lease and
serves existing leases only up to their original deadlines, keyed by
`DataKeyRef` and the ordered-wrap digest.

The [revocation target](../adr/0049-revocation-latency-target.md) is at most five
seconds at p99 per holder from entry storage to eviction. The deadline is the
backstop.

Revisions only compare within the same bucket history. Following a bucket
recreation or a lost watch history, a holder must drop cached keys and
re-establish authoritative watch state before taking a new lease.

## Deployment inputs

The runtime owners provide the admitted service principal IDs and
per-tenant grants, the authenticated issuer xkey in boot material, the
authoritative registry and stored-wrap validation, and the shared
invalidation bucket. The schema supplies no registration, caller or cache
implementation.
