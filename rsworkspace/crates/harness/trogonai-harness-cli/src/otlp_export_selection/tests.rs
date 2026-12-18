//! Unit tests for the `otlp_export_selection` module.

/// A release carries its OTLP exporter precompiled for the engine every component shares,
/// so a launch loads it without compiling.
#[cfg(all(trogonai_embedded_otlp_exporter, trogonai_embedded_precompiled_tool_components))]
#[test]
fn a_release_carries_the_otlp_exporter_precompiled() {
    let engine = wasmtime::Engine::new(&trogonai_harness_host_native::component_engine_config()).expect("engine");
    assert!(super::EMBEDDED.expect("embedded").load_precompiled(&engine).is_some());
}
