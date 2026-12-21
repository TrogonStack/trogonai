# HTTP recording format

`trogonai-harness-host-native::http_capture` writes UTF-8 JSONL. Each line has `schema_version`
`1`, a contiguous `sequence` starting at `1`, a positive `request_index`,
`observed_unix_ns`, `elapsed_ns`, `direction`, `transport: "http"`, `payload_bytes`,
`scrubbed`, and a tagged `kind`. Interleaved exchanges share the file sequence and
retain their own request index. Explicit transport lifecycle records distinguish
an observed end from a dropped, failed, or incomplete exchange.

| Kind | Fields | Meaning |
| --- | --- | --- |
| `request` | `method`, `path`, `headers`, `redirects`, `body_present`, `payload` | Outgoing HTTP capability call; `path` is the full URL. |
| `response` | `status`, `headers` | Response headers arrived. |
| `chunk` | `payload` | One body item consumed by the caller. |
| `request_error` | `error` | The send operation failed before headers. |
| `body_error` | `error` | One failed item from the response stream. |
| `end` | | The caller observed end of the response body. |
| `cancelled` | | The caller dropped a pending send or an unfinished body. |

Payload encodings are `json` with `event`, `utf8` with `text`, and `base64` with
`data`. JSON is used only when serialization reproduces the captured bytes;
otherwise valid UTF-8 remains text, preserving whitespace and numeric spellings.
Other bytes use standard padded Base64. Empty request bodies are distinguished
from absent bodies by `body_present`. `redirects: true` means follow redirects.

Errors retain their `HttpError` variant and transport `possibly_delivered` flag.
Replay preserves raw response status, headers, item bytes, item boundaries,
errors, and request order. It returns immediately rather than reproducing wall
clock timing. A recorded cancellation replays as `HttpError::Cancelled` after the
observed prefix, or from `send` if no headers arrived. Replay rejects missing
terminal records, sequence gaps, unsupported schemas, malformed encodings,
incorrect payload lengths, and invalid event ordering. It has no network fallback.

The capture writer uses a bounded queue and never pulls an extra response item.
Capture I/O failure or queue overflow is reported through `HttpRecorder::flush`
and `failure`; it does not change the live HTTP result. The writer thread flushes
every line. Explicit `flush` waits for preceding queued observations. It does not
wait for streams still held by the application or guarantee storage against a
power failure. Startup is explicit through `TROGONAI_AGENT_HTTP_CAPTURE` in the CLI.

Export sets `scrubbed: true`, clears timestamps, removes credential and account
fields, keeps only `content-type`, `accept`, `retry-after`, `anthropic-version` and
`anthropic-beta` headers, and replaces
error detail with a redaction marker. It parses assembled JSON and SSE payloads
before redistributing sanitized bytes over the recorded chunk slots; the final
slot receives any remaining bytes. Consequently sanitized boundaries can differ
from raw boundaries, and a slot can become empty. SSE comments and non-data
fields are omitted. Raw recording and replay preserve the original boundaries.

Exported request matching applies structural normalization and any supplied
`ScrubPolicy` literals to the incoming request. It compares method, normalized URL,
headers, redirect behavior, body presence, and body bytes. `remaining_requests`
counts unsent recorded requests; it does not certify consumption of returned
response bodies.

For a capture and export procedure, see [Capture HTTP](/how-to/harness/capture-http).
