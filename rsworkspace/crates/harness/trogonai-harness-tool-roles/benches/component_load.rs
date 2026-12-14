//! Loading the built-in file-tool components the way a binary that carries
//! them does, compiling them or loading their precompiled code, and the same
//! two ways of loading the other components a binary carries or loads:
//! `trogonai-core` and the host-native ones.
//!
//! Needs `target/components`; build it with `mise run harness:components`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![allow(missing_docs)]
#![allow(unsafe_code, reason = "the bench vouches for the precompiled code it makes")]

use std::hint::black_box;
use std::path::Path;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_tool_roles::tool_adapter::compile_embedded_tool_components;
use trogonai_harness_tool_roles::{EmbeddedComponent, engine, precompile_component};
use wasmtime::component::Component;

const TOOLS: [&str; 10] = [
    "workspace-read",
    "list-files",
    "grep",
    "glob",
    "write",
    "edit",
    "create-folder",
    "delete",
    "rename",
    "copy",
];

fn component_load(c: &mut Criterion) {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components");
    let read = |name: &str| -> &'static [u8] {
        let path = directory.join(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|_| panic!("{} is not built", path.display()));
        Box::leak(bytes.into_boxed_slice())
    };
    let wasm: Vec<(&'static str, &'static [u8])> = TOOLS
        .iter()
        .map(|tool| {
            let name: &'static str = Box::leak(format!("trogonai-{tool}-tool.wasm").into_boxed_str());
            (name, read(name))
        })
        .collect();
    let compiled: Vec<EmbeddedComponent<'static>> = wasm
        .iter()
        .map(|(name, bytes)| EmbeddedComponent::new(name, bytes))
        .collect();
    let precompiled: Vec<EmbeddedComponent<'static>> = wasm
        .iter()
        .map(|(name, bytes)| {
            let code: &'static [u8] = Box::leak(
                precompile_component(bytes, None)
                    .expect("precompiled")
                    .into_boxed_slice(),
            );
            // SAFETY: compiled just above from these bytes.
            unsafe { EmbeddedComponent::new(name, bytes).with_precompiled(code) }
        })
        .collect();
    for component in &precompiled[..4] {
        println!(
            "{}: {} KiB precompiled code",
            component.name(),
            component.precompiled().map_or(0, <[u8]>::len) / 1024
        );
    }
    println!(
        "file tools: {} KiB of components, {} KiB of precompiled code",
        wasm.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() / 1024,
        precompiled
            .iter()
            .filter_map(EmbeddedComponent::precompiled)
            .map(<[u8]>::len)
            .sum::<usize>()
            / 1024
    );

    let mut group = c.benchmark_group("tool_component_load");
    group.sample_size(10);
    group.warm_up_time(Duration::from_millis(500));
    group.bench_function("ten_file_tools_compiled", |b| {
        b.iter(|| black_box(compile_embedded_tool_components(&compiled, None).expect("loads")));
    });
    group.bench_function("ten_file_tools_precompiled", |b| {
        b.iter(|| black_box(compile_embedded_tool_components(&precompiled, None).expect("loads")));
    });
    // The four read-only tools `trogonai-harness-sdk-native` carries.
    group.bench_function("four_sdk_file_tools_compiled", |b| {
        b.iter(|| black_box(compile_embedded_tool_components(&compiled[..4], None).expect("loads")));
    });
    group.bench_function("four_sdk_file_tools_precompiled", |b| {
        b.iter(|| black_box(compile_embedded_tool_components(&precompiled[..4], None).expect("loads")));
    });
    group.finish();

    let engine = engine().expect("engine");
    for name in [
        "trogonai-core",
        "trogonai-contract-checker",
        "trogonai-contract-approver",
        "trogonai-herdr-hook",
        "trogonai-otlp-exporter",
    ] {
        let wasm = read(&format!("{name}.wasm"));
        let code = precompile_component(wasm, None).expect("precompiled");
        println!(
            "{name}: {} KiB component, {} KiB precompiled code",
            wasm.len() / 1024,
            code.len() / 1024
        );
        let mut group = c.benchmark_group(format!("{name}_load"));
        group.sample_size(10);
        group.warm_up_time(Duration::from_millis(500));
        group.bench_function("compiled", |b| {
            b.iter(|| black_box(Component::new(&engine, wasm).expect("compiles")));
        });
        group.bench_function("precompiled", |b| {
            // SAFETY: compiled just above from these bytes, for this machine.
            b.iter(|| black_box(unsafe { Component::deserialize(&engine, &code) }.expect("loads")));
        });
        group.finish();
    }
}

criterion_group!(benches, component_load);
criterion_main!(benches);
