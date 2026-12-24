# Harness telemetry semantic conventions

This directory is the source of truth for the names the harness's telemetry
uses: every metric, span event and attribute the OTLP exporter component
writes. [OpenTelemetry Weaver](https://github.com/open-telemetry/weaver)
checks it against a naming policy and generates the Rust constants the
exporter uses.

## Layout

```
otel/semconv/harness/
  registry/
    manifest.yaml          # the registry's name and schema URL
    trogonai.yaml          # the harness's own names, all under `trogonai.`
    upstream_gen_ai.yaml   # the upstream `gen_ai.*` and `error.type` names the harness writes
    upstream_http.yaml     # the upstream `http.*` names for the requests tools send
  policies/
    naming.rego            # own names under `trogonai.`; upstream names only in `upstream.` groups
  templates/registry/rust/ # generates plain `pub const` names, no OpenTelemetry SDK
```

The generated module is
`rsworkspace/crates/harness/trogonai-harness-otlp-exporter/src/semconv/mod.rs`. Do not edit
it; change the registry and regenerate.

## Upstream names

The `gen_ai.*` names belong to the OpenTelemetry generative-AI semantic
conventions, which are still in Development. `upstream_gen_ai.yaml` mirrors
only the definitions the harness writes, so the registry checks and generates
offline. `upstream_http.yaml` does the same for the Stable HTTP client names
the exporter writes for a tool's own requests, such as a page fetch. When the
upstream conventions rename something, change the mirror to match,
regenerate, and the exporter follows.

## Commands

- `mise run semconv:harness-check` validates the registry against `policies/` and
  fails when the generated module is stale.
- `mise run semconv:harness-generate` regenerates the module.

Both run Weaver 0.24.2 through mise. Its x86-64 Linux build needs glibc 2.38
or newer; elsewhere, set `WEAVER` to run its container image instead:

```sh
WEAVER="docker run --rm -v $PWD:/repo -w /repo otel/weaver:v0.24.2" mise run semconv:harness-check
```

A plain `cargo test` also fails when the registry names something the
generated module does not, so a forgotten regeneration is caught without
Weaver.
