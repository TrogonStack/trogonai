//! One `read_file` call through the built `workspace-read-tool` component.
//!
//! Needs `target/components/trogonai-workspace-read-tool.wasm`; build it with
//! `mise run harness:component-workspace-read-tool`.
#![allow(missing_docs)]

use std::hint::black_box;
use std::path::Path;
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use trogonai_harness_tool_roles::engine;
use trogonai_harness_tool_roles::tool_role::{ToolRoleCall, ToolRoleState, describe_and_call, load_tool_component};
use trogonai_harness_tool_roles::workspace_files::WorkspaceFileLimits;

fn read_call() -> ToolRoleCall {
    ToolRoleCall {
        session: "bench-session".to_owned(),
        turn: 1,
        call: "bench-call".to_owned(),
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(5)),
        name: "read_file".to_owned(),
        input_json: r#"{"path":"one-kib.txt"}"#.to_owned(),
    }
}

fn component_call(c: &mut Criterion) {
    let artifact =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-workspace-read-tool.wasm");
    assert!(
        artifact.is_file(),
        "{} is not built; run mise run harness:component-workspace-read-tool",
        artifact.display()
    );
    let engine = engine().expect("engine");
    let component = load_tool_component(&engine, &artifact).expect("the read tool loads");
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("one-kib.txt"), "x".repeat(1024)).expect("file");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");

    let mut group = c.benchmark_group("tool_role_call");
    group.sample_size(50);
    group.warm_up_time(Duration::from_millis(500));
    group.measurement_time(Duration::from_secs(2));
    group.bench_function("read_file_1kib", |b| {
        b.to_async(&runtime).iter(|| async {
            let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
            state.files.admit("main", workspace.path()).expect("workspace admitted");
            let run = describe_and_call(&engine, &component, state, read_call())
                .await
                .expect("the call runs");
            black_box(run.outcome.expect("the guest answers"))
        });
    });
    group.finish();
}

criterion_group!(benches, component_call);
criterion_main!(benches);
