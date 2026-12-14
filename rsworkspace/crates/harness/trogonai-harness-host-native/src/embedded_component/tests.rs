#![allow(unsafe_code, reason = "the tests vouch for the precompiled bytes they make")]

use wasmtime::Engine;

use super::{ComponentCode, EmbeddedComponent, component_engine_config};

const PLAIN: &str = "(component (core module (memory 1) (func (export \"f\"))))";

fn component() -> Vec<u8> {
    wat::parse_str(PLAIN).expect("valid component text")
}

fn engine() -> Engine {
    Engine::new(&component_engine_config()).expect("engine")
}

#[test]
fn carried_precompiled_code_loads_without_its_wasm() {
    let engine = engine();
    let precompiled: &'static [u8] = engine
        .precompile_component(&component())
        .expect("it precompiles")
        .leak();
    // The `.wasm` is not a component, so only the precompiled code can load.
    // SAFETY: precompiled by Wasmtime in this test.
    let carried = unsafe { EmbeddedComponent::new("carried", b"not wasm").with_precompiled(precompiled) };

    assert!(carried.load_precompiled(&engine).is_some());
    ComponentCode::from(carried)
        .load(&engine)
        .expect("the precompiled code loads");
}

#[test]
fn precompiled_code_for_other_engine_settings_falls_back_to_the_wasm() {
    let mut other = component_engine_config();
    // Code compiled without epoch checks would ignore the host's interruption.
    other.epoch_interruption(false);
    let foreign: &'static [u8] = Engine::new(&other)
        .expect("engine")
        .precompile_component(&component())
        .expect("it precompiles")
        .leak();
    let wasm: &'static [u8] = component().leak();
    let engine = engine();

    // SAFETY: precompiled by Wasmtime in this test.
    let carried = unsafe { EmbeddedComponent::new("carried", wasm).with_precompiled(foreign) };
    assert!(carried.load_precompiled(&engine).is_none());
    ComponentCode::from(carried)
        .load(&engine)
        .expect("the .wasm compiles instead");
}

#[test]
fn bytes_that_are_not_precompiled_code_are_never_deserialized() {
    let wasm: &'static [u8] = component().leak();
    // SAFETY: the bytes are a `.wasm`, which the loader must notice and skip.
    let carried = unsafe { EmbeddedComponent::new("carried", wasm).with_precompiled(wasm) };

    assert!(carried.load_precompiled(&engine()).is_none());
    ComponentCode::from(carried)
        .load(&engine())
        .expect("the .wasm compiles");
}

#[test]
fn a_wasm_read_at_run_time_is_compiled() {
    ComponentCode::from(component()).load(&engine()).expect("it compiles");
}
