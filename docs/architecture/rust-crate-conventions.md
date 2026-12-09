# Rust crate conventions

Design rules for the crates under `rsworkspace/crates`. The repository's
policy lints (Dylint, in `rsworkspace/Cargo.toml`) and crate lint settings
enforce the mechanical ones: typed `thiserror` errors, no comparisons on
error text, constants in a `constants` module, no inline modules, telemetry
names from `trogon_semconv`, no `unsafe`, documented public items. This page
keeps the judgment calls those checks cannot make.

## Value objects

Prefer a domain value object over a primitive (`AcpPrefix`, not `String`). Its
constructor guarantees validity, so an invalid instance cannot exist. Validate
each type on its own, not several unrelated fields in one aggregate
constructor. A value object gets its own file named after the type
(`src/acp_prefix.rs`), exported from `lib.rs` with its error
(`pub use acp_prefix::{AcpPrefix, AcpPrefixError}`).

## Boundaries

Untrusted input gets its own `*Input` / `*Wire` / `*Request` type, converted
into domain types exactly once. If a struct still needs a `validate_*` helper
to be safe, it is not a domain type yet. Persist only domain types to storage,
events and runtime state, never wire or input types.

Error variants carry the typed source, never a `String` or `format!()` of it.

## Infrastructure traits

Prefer one trait per operation. A production implementation of an
infrastructure trait is a zero-cost passthrough to the SDK: the SDK's own error
and return types through associated types (`type Error`, `type Info`), no
`map_err`, no `map(|_| ())`, no conversion. Conversion belongs in the caller.

Share test helpers between crates through a `test-support` feature. Use
`trogon-nats` for NATS clients and their mocks.

## Layout

Put metrics, spans and log helpers under a crate's `telemetry` module.
Event-sourced services follow
[ADR#0045](../adr/0045-event-sourced-service-module-layout.md);
`trogon-scheduler` is the reference. An `agent-client-protocol` bump follows
the ritual in the [ACP conformance matrix](./acp-conformance.md).
