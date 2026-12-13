#![allow(unsafe_code, reason = "the tests vouch for the precompiled bytes they make")]

use wasmtime::{Config, Engine};

use super::{EmbeddedComponent, load_embedded_component, precompile_component};
use crate::{engine, engine_config, engine_with_cache};

/// The triple the release names for this machine, or `None` on one it does
/// not build for. Code compiled for it has only the triple's baseline CPU
/// features, as a release's does.
fn host_triple() -> Option<&'static str> {
    if cfg!(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu")) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux", target_env = "gnu")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        Some("x86_64-apple-darwin")
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        Some("aarch64-apple-darwin")
    } else {
        None
    }
}

fn component(text: &str) -> Vec<u8> {
    wat::parse_str(text).expect("valid component text")
}

const PLAIN: &str = "(component (core module (memory 1) (func (export \"f\"))))";

#[test]
fn precompiled_code_loads_on_the_engines_this_crate_builds_without_compiling() {
    let Some(target) = host_triple() else {
        return;
    };
    let precompiled = precompile_component(&component(PLAIN), Some(target)).expect("it precompiles");
    // The `.wasm` is not a component, so only the precompiled code can load.
    // SAFETY: made by `precompile_component` in this test.
    let carried = unsafe { EmbeddedComponent::new("carried.wasm", b"not wasm").with_precompiled(&precompiled) };
    let cache = tempfile::tempdir().expect("a cache directory");
    for engine in [
        engine().expect("the pooled engine"),
        engine_with_cache(cache.path()).expect("the cached engine"),
        Engine::new(&engine_config()).expect("the on-demand engine"),
    ] {
        load_embedded_component(&engine, &carried).expect("the precompiled code loads");
    }
}

#[test]
fn precompiled_code_for_other_engine_settings_falls_back_to_compiling() {
    let mut other = Config::new();
    other.wasm_component_model_async(true);
    // Code compiled without epoch checks would ignore the host's interruption.
    other.epoch_interruption(false);
    let foreign = Engine::new(&other)
        .expect("engine")
        .precompile_component(&component(PLAIN))
        .expect("it precompiles");
    let wasm = component(PLAIN);
    let engine = engine().expect("engine");

    // SAFETY: precompiled by Wasmtime in this test.
    let carried = unsafe { EmbeddedComponent::new("carried.wasm", &wasm).with_precompiled(&foreign) };
    load_embedded_component(&engine, &carried).expect("the .wasm compiles instead");

    // Without the `.wasm` to fall back to, the mismatch is what refuses it.
    // SAFETY: as above.
    let alone = unsafe { EmbeddedComponent::new("carried.wasm", b"not wasm").with_precompiled(&foreign) };
    let error = load_embedded_component(&engine, &alone).expect_err("nothing loadable");
    assert!(!format!("{error:#}").is_empty());
}

#[test]
fn bytes_that_are_not_precompiled_code_are_never_deserialized() {
    let wasm = component(PLAIN);
    // SAFETY: the bytes are a `.wasm`, which the loader must notice and skip.
    let carried = unsafe { EmbeddedComponent::new("carried.wasm", &wasm).with_precompiled(&wasm) };
    load_embedded_component(&engine().expect("engine"), &carried).expect("the .wasm compiles");
}

#[test]
fn precompiled_code_is_held_to_the_same_import_policy() {
    let Some(target) = host_triple() else {
        return;
    };
    let forbidden = component(
        "(component (import \"wasi:filesystem/types@0.3.0\" (instance)) \
         (core module (func (export \"f\"))))",
    );
    let precompiled = precompile_component(&forbidden, Some(target)).expect("it precompiles");
    // SAFETY: made by `precompile_component` in this test.
    let carried = unsafe { EmbeddedComponent::new("carried.wasm", &forbidden).with_precompiled(&precompiled) };
    let error = load_embedded_component(&engine().expect("engine"), &carried).expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("imports forbidden interfaces: wasi:filesystem/types@0.3.0"),
        "{error}"
    );
}

#[test]
fn an_unknown_target_is_refused() {
    assert!(precompile_component(&component(PLAIN), Some("not-a-target")).is_err());
}
