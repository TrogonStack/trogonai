# Connector Conformance

This reference defines repeatable contract artifacts and release acceptance
requirements. Validating a fixture establishes its stated property, not a
running provider integration, authorization boundary or deployed service.

## Contract artifacts

| Artifact | Property |
| --- | --- |
| [Account identity vectors](/connector-fixtures/connector-account-identity-v1.json) | Exact framing, full HMAC-SHA256 and canonical claim identity; required rotation scenarios |
| [Relay signature vectors](/connector-fixtures/connector-relay-signatures-v1.json) | Public-key HTTP signatures, content integrity, tampering and proof-expiry cases |
| [Recovery traces](/connector-fixtures/connector-relay-recovery-v1.json) | Claim/audit/send/outbox ordering and forbidden recovery transitions |
| [Linear definition](/connector-fixtures/linear-connector-definition-v1.json) | Reviewed first-provider metadata compatible with the current protobuf image |
| [Linear response policy](/connector-fixtures/linear-response-policy-v1.json) | Exact declarative response/error policy pinned by SHA256 in that definition |

Signature fixtures contain only public keys, signatures and synthetic request
data. Test private keys are generated transiently and never persisted. The
reference verifier exercises artifact cryptography and a reference recovery
model; a production relay must be tested independently against the same inputs.

Run the checked-in verifier from the repository root:

```sh
mise exec -- python3 scripts/verify-connector-conformance.py
```

See its dependency/usage description before running in a different environment.
Compile/lint all protobufs with Buf and validate the candidate definition against
the compiled `trogonai.connections.catalog.v1alpha1.ConnectorDefinition`. A
provider profile also needs semantic checks: static read-only identity query,
declared field types, endpoint/role membership and exact response-policy digest.
Syntax/CEL compilation alone does not prove those implementation behaviors.

## HTTP proof interoperability

Use Ed25519 over the RFC9421 signature base directly, not an extra hash passed
to an Ed25519ph API. The confirmation keyid is the unpadded base64url RFC7638
SHA256 thumbprint of the public OKP JWK, using RFC8037's `crv`, `kty`, `x` members.
The verifier obtains that key from attested service state. A key URL or embedded
caller public key is never a trust source.

Sign and verify the exact context header bytes, including any semantically
equivalent protobuf encoding. Unknown fields, duplicate singular fields and
invalid wire messages are rejected by preflight; there is no general canonical
protobuf byte representation. A changed context needs a new valid signature.
Header component coverage and canonicalization follow the published relay
profile and RFC9421, including the target/query and identity Accept-Encoding.
[HTTP Message Signatures](https://httpwg.org/specs/rfc9421.html),
[RFC7638](https://www.rfc-editor.org/rfc/rfc7638.html) and
[RFC8037](https://www.rfc-editor.org/rfc/rfc8037.html) define these building blocks.

Release tests must include wrong keys/algorithm, missing/extra unsigned headers,
method/path/query/context/body mutation, invalid digests, duplicate field lines,
future/expired proofs, stale grants, revoked keys and concurrent replay at
different replicas. A valid signature never substitutes for policy or custody
authorization.

## Workload identity acceptance

Authenticate a worker successfully, then verify custody still refuses missing
caller-role registration, a different tenant, mismatched binding or audience,
and an absent, expired or revoked grant. These are independent authorization
checks under [ADR#0095](../adr/0095-connection-credential-custody-and-refresh.md).

The proposed production [workload identity profile](./workload-identity.md)
requires the following gate before enablement. Exercise the actual attestor and
issuer at bootstrap, issuance and renewal:

- A copied signing key in an unattested runtime cannot obtain credentials.
- Evidence for another workload, runtime or public key cannot authorize issuance.
- Expired or replayed attestation evidence is refused.
- An unavailable attestor or failed renewal cannot bypass attestation or silently
  select static credentials.

A URI, certificate fixture or proof-of-possession test does not establish these
properties. A compatibility bootstrap does not satisfy this gate. The
[workload identity checklists](./workload-identity.md) additionally cover
issuer isolation, key/bundle rotation, deferred issuance, token cache identity,
sender constraints and established-session revocation. Specifying these gates
does not implement or close the attestation work deferred by
[ADR#0053](../adr/0053-external-oidc-federation-surface.md).

## Recovery and isolation acceptance

Run the [recovery matrix](./connector-relay-recovery.md) against the real journal,
audit stream, gateway and network adapter, including process crashes and lost
acknowledgements at every phase. Required evidence includes:

- One authoritative nonce winner across replicas; no permission granted by a
  stale absence read or expired lock.
- No provider send before durable acceptance and send intent; no resend after
  uncertain send, response rejection or lost reply.
- Durable completion recovery while audit publication is unavailable, with
  capacity reservations and count/age/byte gates enforced.
- Renewal that cannot shorten replay retention, pruning that cannot resurrect
  an invocation and restore fencing that invalidates old grant/key authority.
- Parent/caller isolation in routes, storage, list cursors, status receipts,
  resource names and all authoritative foreign-reference checks.
- Exact-IP destination dialing with hostname/SNI/certificate verification,
  rejection of forbidden networks and validation on every connection fallback.
- Bodyless/framing/content-coding/range/SSE/upgrade rejection and no partial
  release of a response containing a detected injected credential.

## Identity and onboarding acceptance

Exercise concurrent allocation/hold, same-account reconnect, mismatched account,
wrong attempt/stage/xkey, expired observations, raw identity in prohibited outputs,
and missing/unsupported MCP probes. Rotation tests must race the actual claim
append with cutover, interrupt backfill, lose aliases/keys, restore old snapshots
and erase profile revisions. Incomplete coverage refuses allocation; it never
creates a second active claim or silently extends key authority.

Product API tests cover CSRF/origin checks, same-session callback, fixed return
destination, unknown/unauthorized equivalence, revision/generation conflicts,
idempotency collisions/expiry, lost redirect, cancellation during exchange,
disconnect cleanup and response/log redaction. These use the
[control contract](./connector-control-api.md), not public aggregate commands.

## Managed MCP executor acceptance

These cases evaluate the [proposed V1 resource ceilings](./connector-mcp-execution.md#proposed-v1-resource-ceilings).
Run them separately for each declared profile using the actual adapter, a
disposable upstream, a controlled clock and an isolated grant. Keep every
other input within bounds. Start with one successful list and one successful
call so a disabled adapter cannot pass by refusing everything.

Use the exact serialized bytes received at the boundary. Pad a valid JSON
string for byte cases and split the same response at different HTTP chunk
boundaries. Record acquisition count, upstream requests by method, bytes
released to the caller, catalog publication and journal outcome separately.
Exclude credentials, session identifiers, arguments and response bodies from
the evidence.

### Boundary cases

For each inclusive maximum, run the exact limit and one unit above. The
exact-limit case must succeed under the otherwise valid fixture. Measure the
failure at the boundary named in the table.

| Case | Fixture | Expected result beyond the limit |
| --- | --- | --- |
| Request | 262,144 bytes, then 262,145 with a valid proof for each body | No credential acquisition or provider send |
| Context | 4,096 decoded bytes, then 4,097 | Reject oversized context before dispatch. Test the decoder limit in isolation if no valid descriptor reaches the maximum. |
| Headers | 16,384 bytes or 128 fields, varying one dimension at a time | Refuse the oversized section without dropping a required field. A response failure releases no provider content. |
| Response | 2,097,152 bytes, then one extra byte in the last chunk | Withhold the entire result. The upstream call count stays at one. |
| Event stream | 1,023 comment frames followed by a valid terminal frame, then repeat with one extra comment | Stop at the frame limit even if the byte budget has room. No partial result reaches the caller. |
| Aggregate stream bytes | Split the response budget across small valid progress events and one terminal frame | Refuse excess bytes even when each event fits and the frame count is low. |
| Definitions | 64 KiB per definition, then 32 such definitions across multiple pages and one extra small definition | Reject an oversized definition or aggregate. No partial catalog is published. |
| Catalog size | 128 distinct tools, then one more hidden by policy | Count before filtering. Reject the entire oversized listing. |
| Page count | Page 16 ends the listing, then repeat with a continuation on page 16 | No request for page 17 and no published listing |
| Schema | Vary nesting depth and node count independently around 32 levels and 2,048 nodes | Refuse the definition before exposure. No remote reference fetch occurs. |

Also repeat a cursor before reaching the page limit, duplicate a name across
pages and change a pinned definition during traversal. Verify that another
principal cannot observe the failed candidate through a shared cache.

### Deadlines and recovery

- Hold connection establishment past five seconds, then separately leave an
  established response idle for over ten seconds. Verify transport shutdown
  and release of the grant's in-flight slot in both cases.
- Return a page every four seconds. The eighth page would arrive at 32
  seconds. Stop the listing at 30 seconds even though no page was idle for
  ten seconds. Repeat with a grant expiring after nine seconds and require
  the earlier stop.
- Hold four requests under one grant across two replicas. Include discovery
  and control traffic. Observe that a fifth request cannot start upstream
  until a slot is free. Expire the grant while it waits and verify that the
  request never starts.
- Let the provider record an effect before a timeout or response overflow.
  Retry the same invocation on the other replica. Require one provider
  effect in total, no replayed response content and an outcome consistent
  with the durable evidence. Cancellation alone cannot prove non-delivery.

Keep a profile disabled until the evidence identifies the tested revision,
adapter build, applied limits and observed outcomes. The
[execution binding fixture](https://github.com/TrogonStack/trogonai/blob/7804049e9e058f09652ee045dbfb527dc9ec8d9d/tests/proto/connector_mcp/fixtures/execution-binding.json)
exercises contract data. It cannot establish runtime enforcement.

## Managed MCP transport acceptance

Exercise the [proposed upstream transport behavior](./connector-mcp-execution.md#proposed-upstream-transport-behavior)
against a disposable HTTP server that records method order and counts
`tools/call` separately from control traffic. Compare requests in memory.
Retain only the profile, case, counts, pass or fail and journal outcome.
Run the success case first for each profile with the same approved lookup.

### Lifecycle and cancellation

| Profile | Server behavior | Expected adapter behavior |
| --- | --- | --- |
| 2025-11-25 | Accept initialization with tools and assign a session | Observe `initialize`, `notifications/initialized`, `tools/list`, then `tools/call`. Only subsequent requests carry the assigned ID and agreed version. |
| 2025-11-25 | Accept initialization without assigning a session | The listing and call succeed without a fabricated session header. |
| 2025-11-25 | Offer a different version | Stop before the initialized notification. No tool traffic follows. |
| 2025-11-25 | Return 404 on a call carrying the assigned ID | Retire the ID. Any new initialization omits it. The consumed call reaches the server exactly once. |
| 2026-07-28 | Advertise the bound version and tools capability | Observe `server/discover`, `tools/list`, then `tools/call`. Every POST carries matching version and method metadata. Only the call carries `Mcp-Name`. |
| 2026-07-28 | Omit the bound version or tools capability | Stop after discovery. No legacy negotiation or tool traffic follows. |
| 2026-07-28 | Return a legacy session header | Refuse the exchange. No session ID appears on a later request. |

For each profile, pause a call after the server records its effect and opens
an SSE response. Cancel from the caller while the response is still open.
For 2025, observe a cancellation notification naming the pending JSON-RPC
request. For 2026, observe the response stream close and zero cancellation
POSTs. Retry the consumed invocation against another replica. The server's
effect count must stay at one. A cancellation receipt cannot justify a
journal outcome of no send.

### Modern parameter headers

Use a reviewed schema with `x-mcp-header` set to `Region` on the optional
property at `arguments.target.region`. Keep a different unannotated
`arguments.region` in the same call to catch extraction by leaf name.
Use the matching primitive schema for each case. Compare the actual HTTP
field value with the expected value before any decoding, then decode once
and compare with the original argument.

| JSON value at the annotated path | Expected `Mcp-Param-Region` |
| --- | --- |
| Property omitted | Header absent |
| `""` | Header present with an empty value |
| `false` | `false` |
| `0` | `0` |
| `-9007199254740991` | `-9007199254740991` |
| `" west "` | `=?base64?IHdlc3Qg?=` |
| `"café"` | `=?base64?Y2Fmw6k=?=` |
| `"=?base64?QQ==?="` | `=?base64?PT9iYXNlNjQ/UVE9PT89?=` |

For a tool named `東京`, expect `Mcp-Name` to carry
`=?base64?5p2x5Lqs?=`. Confirm that the JSON name remains unchanged.

- Reject a schema with both `Region` and `region` suffixes, an annotation
  under `items` or a projected `number`. Check that a valid sibling tool
  remains discoverable and the rejected tool cannot be called directly.
- With an admitted integer property, pass `9007199254740992`. With an
  admitted string property, pass a value whose encoded header exceeds the
  header budget. Neither request may acquire credentials or reach the provider.
- Change the projection after admission or supply a conflicting routing
  header. Require refusal before dispatch. If the provider reports a header
  mismatch after dispatch, require zero automatic retries.

## Provider enablement receipt

The first provider needs the real app registration, exact callback, release and
response-policy digests, deployed build, minimal scopes, token lifecycle and
failure/cleanup proof. Recheck current provider documentation and limits, record
typed evidence and keep material opaque. A fixture cannot stand in for OAuth
consent, provider approval, refresh/revoke success or workload isolation.
