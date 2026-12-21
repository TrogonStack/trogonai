# Connector HTTP Transport

`FINITE_BUFFERED_HTTPS_V1` is the ordinary connection relay's transport profile.
For personal model requests, the Session host can also select the
[model SSE profile](#model-sse-profile). The immutable ConnectorRelease
and the admitted `ProxyBinding` must select the same profile. The [relay reference](./connection-http-proxy.md)
defines request proof and provenance, while [binding integration](./connector-binding-integration.md)
defines destination selection.

## Finite buffered traffic

The profile carries finite HTTPS requests and responses, fully buffered within
the configured bounds. HTTP/1.1 or HTTP/2 may frame that traffic; a streaming
socket implementation does not make application streaming supported. The TLS
client verifies the provider certificate and original hostname. HTTP downgrade,
CONNECT, TRACE, protocol upgrades, WebSocket, SSE and other indefinite responses
are refused. Trusted MCP uses its separately bounded executor profile.

An upload is completely received and its content digest verified before custody
resolution or upstream dispatch. A response is completely received and checked
before any headers or body are released to the workload. Exceeding a limit aborts
the operation; a partial provider response is never returned as a successful
empty response. No request or response body is persisted for recovery.

## Model SSE profile

The `MODEL_SSE_HTTPS_V1` profile requires an OAuth authorization code
connection with bearer injection. A Session attempt can use the routes below.
The [standalone LLM Gateway](../../rsworkspace/crates/provider/trogon-provider-gateway/README.md#run-the-standalone-llm-gateway)
uses an `LLM_GATEWAY` workload grant for `MODEL_INFERENCE`. Its permit and
release must each authorize every Messages path explicitly. Permission for
generation does not include counting. File imports and buffered response
policies cannot select this profile. Each request is a signed JSON POST to
an approved destination.

| Path | Body | Signed Accept |
| --- | --- | --- |
| `/v1/responses` | `stream: true` | `text/event-stream` |
| `/v1/messages` | `stream: true` | `text/event-stream` |
| `/v1/messages` | `stream` absent or false | `application/json` |
| `/v1/messages/count_tokens` | `stream` absent | `application/json` |

Messages paths require a model, a nonempty messages array and signed
`anthropic-version: 2023-06-01`. They permit the exact query `?beta=true`
and a signed `anthropic-beta` list when allowed by policy. Responses accepts
no query. Finite replies use the bounded JSON path. The
[native endpoint](../../rsworkspace/crates/provider/trogon-model-access/README.md#native-passthrough)
preserves the JSON body and successful reply bytes. The Session adapter
additionally enforces its text and usage contract.

For streaming, the relay accepts HTTP 200 with `text/event-stream` and optional UTF-8
charset. It checks complete lines for literal credential echoes before
forwarding them. A bounded queue applies backpressure. Streaming requests
have up to 60 seconds from ingress, including request upload and admission.
The relay selects this deadline only for a verified model binding with a
streaming request. Finite requests, including token counting and model
discovery, retain the 30-second deadline. Both paths share the same byte,
concurrency and content coding limits. The relay emits fixed HTTP/1.1 headers
and chunked data. By default, provider error bodies stay inside the relay.

The local Provider Settings demo enables native replies on `/v1/responses`.
For HTTP 200 with a missing media type, `text/plain` or
`application/octet-stream`, the relay checks the first complete event
within 64 KiB, skipping blank lines and comments. It recognizes a single
`data:` line carrying a JSON object of type `response.*` or `error`. An
optional `event:` name must match that type. The relay sends the original
bytes, including the prefix, through the same checked streaming path as
`text/event-stream`. Other generic replies stay buffered.

If a streaming request returns a finite reply with status 200, 4xx or 5xx,
the relay preserves the status and body bytes. It accepts JSON, including
`application/*+json`, plain text and octet streams. A missing content type
becomes `application/octet-stream`. The relay checks framing, size, coding and
credential echoes before releasing the buffered data. Error bodies have a
16 KiB limit. Redirects, HTML and ambiguous framing are refused.

If the relay identifies a finite reply before the ordinary deadline, delivery
must finish by that deadline or the stream deadline, whichever comes first.
If a verified stream only proves to be finite after the ordinary deadline,
the relay can deliver the reply in the remaining stream time. Neither timer
restarts. When delivery times out early, the relay closes the socket and can
use the remaining stream time to record the outcome without sending again.

The LLM Gateway forwards verified upstream replies to the authenticated
client. The Console interprets the result for display and keeps private
provider diagnostics out of the browser and traces. Messages and the default
streaming profile retain their original media type requirements.

Text is provisional. After the upstream transfer, the relay writes the
zero-length HTTP chunk only if its journal confirms the terminal result
and the byte counts match. A failure after the first chunk interrupts the
response. Native clients must read through clean EOF. The Session adapter
also requires a valid provider terminal event before sealing an answer. See the
[personal OAuth setup](../../rsworkspace/crates/provider/trogon-provider-gateway/README.md#enable-personal-oauth).

## Bounds and accounting

These values are platform policy choices, selected to bound memory and request
occupancy rather than derived from provider quotas. An operator may lower them.
Raising a default requires an audited platform configuration change, remains
within the absolute ceiling and does not widen any origin or permission.

| Bound | Platform default | Absolute ceiling |
| --- | --- | --- |
| Request content | 256 KiB | 1 MiB |
| Response content | 2 MiB | 8 MiB |
| Request header section | 16 KiB | 16 KiB |
| Response header section | 16 KiB | 16 KiB |
| Header fields per message | 128 | 128 |
| Request target, path and query | 8 KiB | 8 KiB |
| DNS, TCP and TLS connection establishment combined | 5 seconds | 5 seconds |
| Finite relay operation | 30 seconds | 30 seconds |
| Streaming model request | 60 seconds | 60 seconds |
| Concurrent operations per grant | 4 | 4 |

A release's `ProxyLimits` may only lower the current platform value. Omitted
fields inherit it; supplying a value below an absolute schema ceiling does not
authorize exceeding the current platform value. An explicit release
`total_deadline` caps both finite and streaming requests. The effective
deadline is the earliest of the selected total deadline, proof expiry, grant
expiry, credential expiry, Session or attempt end, and cancellation. The
total timer starts at relay ingress and includes upload, queues, name
resolution, custody, upstream transfer, checks and writes to the client.
The connection timer is also bounded by the remaining total deadline.

Content bytes are counted after HTTP transfer framing is removed. Header bytes
include each name, separator, value and line delimiter, plus the terminating
delimiter; HTTP/2 uses the same uncompressed logical accounting. Count duplicate
field lines separately before combining any allowed list. Relay context/proof
fields count toward ingress header bounds, with the separate 4 KiB decoded
context limit still applying. Enforce a process-wide concurrency and memory
budget in addition to the grant cap; admission refuses capacity rather than
allocating an unbounded waiting queue.

## Content coding and representation policy

Version 1 accepts no `Content-Encoding` on either leg, including an explicit
`identity` coding. The supervisor supplies and signs `Accept-Encoding: identity`
and refuses a workload override. Both HTTP clients disable automatic content
decoding. A provider response with a content coding fails before release even if
the library could decode it. This makes the encoded and decoded content bounds
identical: there is no decompressor, expansion-ratio allowance or compressed
representation bypass in this profile. Supporting gzip, Brotli or stacked
codings requires another reviewed profile with limits on wire bytes, decoded
bytes, expansion and decoder work.

These coding rules are a deliberately restrictive project policy. HTTP defines
content coding separately from transfer framing and reserves `identity` for
`Accept-Encoding`; ordinary HTTP does not require this project's restriction.
[HTTP content coding](https://www.rfc-editor.org/rfc/rfc9110.html#section-8.4)

This profile does not decode archives, embedded encodings or arbitrary provider
formats. Literal credential detection is a baseline, not a proof against every
transformation a provider could return. A provider requiring stronger protection
must pin a reviewed trusted response filter before admission; absent that filter,
the provider/profile combination is unsupported.

## Framing and completion

The transport adapter uses a strict HTTP parser. It refuses conflicting length
and transfer framing, duplicate Content-Length fields even when equal, obsolete
line folding, invalid field bytes and declared or actual trailers. Only the
HTTP/1.1 `chunked` transfer coding may be decoded, within the same content,
header and deadline bounds; chunk extensions are refused. An HTTP/1.1 response
that requires connection-close delimiting is unsupported. Outbound authority,
Content-Length and hop-by-hop fields are rebuilt from the validated buffered
message. The strict subset reduces parser differences that can enable request
smuggling. [HTTP/1.1 framing](https://www.rfc-editor.org/rfc/rfc9112.html#section-6.3)

GET and HEAD request bodies are refused. The supervisor handles `100 Continue`
locally and does not forward a workload `Expect` field. Upstream informational
responses are consumed locally, never treated as completion, and limited to four
within the same aggregate header/deadline budget. `101 Switching Protocols` is
unsupported. The finite profile refuses SSE by its parsed `text/event-stream` media type before
reading a body. Request `Range` and `If-Range`, upstream `206`, Content-Range and
`multipart/byteranges` are unsupported; version 1 provides no range assembly.

HEAD, 204 and 304 responses carry no content under their HTTP semantics. A valid
Content-Length on HEAD or 304 describes the selected representation and is not
itself evidence of a payload. Retain that metadata when HTTP permits it; do not
replace it with a fabricated zero. A 204 must have no Content-Length or
Transfer-Encoding. A 205 response must have zero content. Illegal framing or
observed illegal content on a bodyless response fails the profile. HTTP/1.1
connections are closed after bodyless responses and any residual bytes are
discarded; completion does not wait for a forbidden body. This prevents stray
bytes from becoming another response without claiming that an HTTP/1.1 parser
can identify every byte arriving after its defined message boundary. HTTP/2
must enforce the corresponding no-content stream semantics. [HTTP message
content](https://www.rfc-editor.org/rfc/rfc9110.html#section-6.4)

## Refusal and effect uncertainty

Unsupported or malformed workload requests produce the relay's safe
`INPUT_REJECTED` failure before custody or provider dispatch. A response that
violates this profile produces `PROVIDER_RESPONSE_REJECTED` with safe HTTP 502
and no provider content. A response exceeding its body cap uses
`RESPONSE_TOO_LARGE`. An interrupted send or incomplete attributable response
uses the recovery protocol's unknown-outcome rules.

A rejected response does not establish that the provider did nothing. The
transport never turns an unsupported response, timeout or lost reply into an
automatic resend. Recovery and audit record that distinction. Schema validation
cannot prove parser strictness, byte accounting, address pinning, bodyless
handling or runtime memory bounds; those need transport conformance tests.
