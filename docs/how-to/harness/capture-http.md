# Capture HTTP and prepare an offline fixture

Run a native CLI command with a new recording destination:

```sh
TROGONAI_AGENT_HTTP_CAPTURE=recording.jsonl mise exec -- cargo run -p trogonai-harness-cli -- ask "Say hello"
```

The command refuses an existing destination. On Unix it creates the raw file with
mode `0600`. Recording covers native HTTP, including provider, authentication,
catalog, MCP HTTP, and web requests. Credentials, prompts, identifiers, and
response content can appear in this private file. Keep it outside version control.

The command reports setup failures before dispatch and capture failures when it
flushes the recorder. A full recording requires response streams to finish or be
dropped. Do not use a recording whose flush reported missing observations.

Export a fixture through the scrubber. `trogonai-harness-host-native` lives in the
[trogonai](https://github.com/TrogonStack/trogonai) monorepo, so run this from a checkout
of it at the revision pinned in `rsworkspace/Cargo.toml`:

```sh
mise exec -- cargo run -p trogonai-harness-host-native --example scrub-http -- \
  recording.jsonl fixture.jsonl redactions.json
```

The optional `redactions.json` is a private JSON array of deployment-specific
credentials, account identifiers, tenant hostnames, and other strings to remove.
Keep that file outside version control too. Structural redaction always removes
sensitive JSON fields, non-protocol headers, URL user information and query
values. It also removes reflected copies of discovered sensitive strings from
JSON content and SSE events, even when they crossed recorded chunk boundaries.

Binary bodies, arbitrary plain text, and incomplete SSE payloads require manual
sanitization; the exporter refuses them before creating the fixture. Review the
remaining prompt and response prose for private information before checking in
an exported fixture. The exporter cannot infer every application's private data.

Load a reviewed fixture in a native test and inject it wherever an `HttpTransport`
is accepted:

```rust,ignore
let transport = trogonai_harness_host_native::ReplayHttpTransport::from_reader(
    std::io::Cursor::new(include_bytes!("fixtures/provider.jsonl")),
)?;
// Pass &transport to the gateway provider's stream method.
assert_eq!(transport.remaining_requests(), 0);
```

Use `ReplayHttpTransport::with_policy` when replay requests need the same custom
literal redactions as the export. A mismatching request fails without consuming
the next recorded exchange. The host never opens a network connection.

Run the host and real gateway reducer coverage, again from a trogonai checkout, with:

```sh
mise exec -- cargo test -p trogonai-harness-host-native http_capture
```

These tests use synthetic protocol transcripts. They prove the replay path and
redaction behavior without claiming that a live provider was contacted.

See the [recording format](/reference/harness/http-recordings) for supported events
and the limits of timing and chunk reproduction.
