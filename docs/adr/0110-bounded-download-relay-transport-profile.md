---
number: "0110"
slug: bounded-download-relay-transport-profile
status: draft
date: 2026-12-10
---

# ADR#0110: Provider Files Are Downloaded Through a Bounded Streaming Relay Profile, `BOUNDED_DOWNLOAD_HTTPS_V1`, That Ends in a Verdict

## Context

The connector relay has one transport profile,
[`FINITE_BUFFERED_HTTPS_V1`](../reference/connector-http-transport.md). It
buffers the whole provider response, checks it, and only then releases headers
and body. Its response ceiling is 8 MiB (2 MiB by default) and its whole
operation is bounded by 30 seconds. Those bounds are right for API calls and
wrong for files: the Files domain of
[ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md) imports
files of up to 25 MiB by default and 100 MiB at the ceiling, and buffering that
much per request in the relay, which also holds live access credentials, would
make memory the relay's first failure mode.

A file download is also a narrower shape than general HTTP. It has no request
body, no effect at the provider, and a response whose only interesting
properties are its bytes, its size and its digest. That narrowness is what lets
a streamed response be made safe: the relay can stream chunks to its caller and
still decide, at the end, whether the caller may keep them.

## Decision

### 1. A second profile sits next to the finite profile

`BOUNDED_DOWNLOAD_HTTPS_V1` is a new value of `HttpTransportProfile`
(`trogonai.connections.types.v1alpha1`, today holding only
`HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1`). A ConnectorRelease and a
`ProxyBinding` name it explicitly through `ProxyBinding.transport_profile`, and
a binding carries exactly one profile, so a provider host used for both API
calls and downloads has two bindings. Everything the finite
profile says about TLS, destination validation, strict framing, header bounds,
content coding and audit applies unless this ADR says otherwise. The profile is
admitted only for a grant whose purpose is `FILE_IMPORT`
([ADR#0109](./0109-workload-held-connection-grants.md)); a Session grant cannot
select it.

### 2. Requests are bodiless GETs for whole representations

- The method is GET. Any other method, and any request content, is refused
  before custody is called.
- The relay sends `Accept-Encoding: identity` and refuses a response with any
  `Content-Encoding`, as the finite profile does, so the counted size is the
  stored size.
- The relay sends no `Range` and refuses `206`, `Content-Range` and
  `multipart/byteranges`. A download is the whole representation or nothing.

### 3. Bounds come from the binding, under a fixed ceiling

| Bound | Default | Ceiling |
| --- | --- | --- |
| Response content | 25 MiB | 100 MiB |
| Entire relay operation | 120 seconds | 120 seconds, and never past grant expiry |
| Minimum throughput | Watchdog over a sliding window | Set by platform policy |
| Connection establishment | 5 seconds | 5 seconds |
| Header sections and fields | As the finite profile | As the finite profile |

The response cap is the smaller of the binding's value and the caller's
declared limit (the import's `max_bytes`). A `Content-Length` over the cap
fails before the body is read; a body that grows past the cap is aborted at the
byte that crosses it. The deadline is the earliest of 120 seconds from relay
ingress, proof expiry, grant expiry and cancellation. The throughput watchdog
aborts a transfer whose rate over its window falls below the floor, so a
trickling provider cannot hold a slot and a grant for the full deadline.

### 4. The body streams in chunks and ends in a verdict trailer

The relay streams the provider body to its caller in chunks as it arrives. For
every chunk it:

- adds the bytes to a running SHA-256 and a running size;
- runs the credential-echo scan over a sliding window that keeps the last
  `len(credential) - 1` bytes of the previous chunk, so an echo split across a
  chunk boundary is still found.

When the provider body ends, the relay writes one trailer:

```text
Trogon-Download-Verdict: ok; size=<bytes>; sha-256=:<base64>:
```

or a failing verdict naming the reason (`too-large`, `credential-echo`,
`deadline`, `throughput`, `upstream-reset`, `integrity`). The size and digest
use RFC 9530 structured field syntax. The verdict travels on the relay to
caller leg only; the finite profile's refusal of provider trailers still
applies to the upstream leg.

A caller keeps the bytes only on an `ok` verdict whose size and digest match its
own count and its own SHA-256. A missing trailer, a failing verdict, a
truncated stream or a mismatch means the caller discards everything it
received. The bytes before the verdict are provisional by contract, which is
what makes streaming compatible with the finite profile's rule that nothing
unchecked is released as a success: a streamed chunk is never a success until
the verdict says so.

### 5. The relay never follows a redirect, and the caller decides the next hop

The relay returns a provider `3xx` with its `Location` to the caller, as the
finite profile does, after stripping a credential-bearing `Location`. It never
follows one itself, so the credential never moves to another origin.

- **Same host.** The caller may re-invoke the relay on the same binding for the
  new path, which is checked against the grant's path prefix again.
- **Another host.** The caller may follow the hop only to a host on the
  release's approved CDN list, through an anonymous `ApiDestination` that
  carries no credential role. The credential is dropped, and the hop is still a
  bounded download under this profile, with its own verdict.
- Anything else fails as `UNSUPPORTED_SOURCE`.

The caller bounds the hop count, and every hop counts against the same size
limit and the same overall deadline.

### 6. Provider notes

- **Slack.** The fetch URL is the file's `url_private_download` on the Slack
  file host, a separate binding from the Slack API host. Slack answers a
  credential that lacks `files:read`, or a file the installation cannot see,
  with an HTML sign-in page and a `200`. An HTML response for a file whose
  declared type is not HTML is therefore `ACCESS_DENIED`, never stored.
  `files.info`, on the API binding under the finite profile, is how the caller
  checks a file's metadata and size before fetching.
- **GitHub release assets.** The caller requests the asset through the REST API
  with `Accept: application/octet-stream`. GitHub answers `302` to signed
  storage on another host; that hop is anonymous under section 5. The asset's
  published digest, where present, is checked against the verdict
  ([ADR#0108](./0108-files-domain-owns-provider-file-import-and-storage.md),
  section 8).
- **GitHub private user attachments.** These have no stable API. The caller
  fetches the container issue or comment with the HTML body media type on the
  API binding, finds the attachment's fresh signed URL in `body_html` by its
  `asset_uuid`, and downloads it as an anonymous hop. The signed URL is
  short-lived, is never stored or logged, and is fetched immediately.

### 7. Failures map onto the Files reasons

| Relay outcome | Files reason |
| --- | --- |
| `404` or `410` | `NOT_FOUND` |
| `401`, `403`, Slack HTML sign-in page | `ACCESS_DENIED` |
| `Content-Length` or streamed size over the cap | `TOO_LARGE` |
| Disallowed redirect target, unsupported profile or host | `UNSUPPORTED_SOURCE` |
| Verdict digest differs from the caller's or the provider's | `INTEGRITY_MISMATCH` |
| Grant refused, connection not usable | `CONNECTION_UNAVAILABLE` |
| `credential-echo` verdict | `CREDENTIAL_ECHO` |
| `429`, `5xx`, deadline, throughput, reset | `PROVIDER_UNAVAILABLE`, retried in the worker first |

A refused download never had an effect at the provider, so unlike the finite
profile there is no unknown-outcome case: a lost response is retried as a new
download under a new invocation.

## Alternatives Considered

### Raise the finite profile's ceilings

Rejected. A 100 MiB buffer per in-flight request in a credential-holding
process turns file volume into relay memory pressure, and a 30 second deadline
cannot carry a large file. Changing the finite profile would also widen every
API binding.

### Hand the caller a signed provider URL and let it fetch directly

Rejected as the general rule. Slack's private file URLs need the credential, so
they cannot be handed out. Where a provider already issues an anonymous signed
URL (GitHub's storage hop), section 5 does use it, without the credential.

### Let the relay follow redirects

Rejected. Following is where a credential leaks to another origin; the finite
profile already refuses it, and the caller can make the same-host and CDN
decisions with the grant in hand.

## Consequences

- The relay can serve large downloads with memory bounded by its chunk size and
  its concurrency, not by file size.
- Every caller of this profile must implement the verdict rule and discard
  unconfirmed bytes. Files is the only caller at first.
- A slow provider fails as `PROVIDER_UNAVAILABLE` rather than holding a grant
  open, and large files near the ceiling need a provider throughput of about
  0.9 MB/s to finish inside 120 seconds.
- GitHub private user attachment fetching depends on rendered HTML and can
  break without notice.

## References

- [Connector HTTP Transport](../reference/connector-http-transport.md)
- [Connection HTTP Proxy](../reference/connection-http-proxy.md)
- [ADR#0096: Connection Use by Agents](./0096-connection-use-by-agents.md)
- [ADR#0108: Files Domain](./0108-files-domain-owns-provider-file-import-and-storage.md)
- [ADR#0109: Workload-Held Connection Grants](./0109-workload-held-connection-grants.md)
- [RFC 9530: Digest Fields](https://www.rfc-editor.org/rfc/rfc9530.html)
