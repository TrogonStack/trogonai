#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[allow(
    dead_code,
    reason = "the fixture entry point is exercised by its dedicated acceptance target"
)]
mod signed_worker;
#[path = "support/wasm_conformance_tests.rs"]
mod wasm_conformance_tests;
