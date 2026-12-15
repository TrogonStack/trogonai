use super::*;
use wasmtime::{Instance, Module};

use crate::{EpochHold, engine};

fn state() -> ToolRoleState {
    ToolRoleState::new(WorkspaceFileLimits::default())
}

async fn run_spinning(state: ToolRoleState) -> String {
    let engine = engine().expect("engine");
    let module = Module::new(&engine, r#"(module (func (export "spin") (loop $again (br $again))))"#).expect("module");
    let interruption = state.interruption();
    let mut store = tool_role_store(&engine, state);
    let _epoch = EpochHold::new(&engine).expect("epoch hold");
    let instance = Instance::new_async(&mut store, &module, &[]).await.expect("instance");
    let spin = instance.get_typed_func::<(), ()>(&mut store, "spin").expect("export");
    interruption.interrupt();
    let error = spin
        .call_async(&mut store, ())
        .await
        .expect_err("a spinning guest must trap");
    format!("{error:#}")
}

#[tokio::test]
async fn an_interrupted_store_traps_a_spinning_guest() {
    let error = run_spinning(state()).await;
    assert!(error.contains(INTERRUPTED), "{error}");
}

#[tokio::test]
async fn an_uninterrupted_store_yields_instead_of_trapping() {
    let engine = engine().expect("engine");
    let module = Module::new(
        &engine,
        r#"(module
                (func (export "count") (param i32) (result i32)
                    (local $n i32)
                    (loop $again
                        (local.set $n (i32.add (local.get $n) (i32.const 1)))
                        (br_if $again (i32.lt_u (local.get $n) (local.get 0))))
                    (local.get $n)))"#,
    )
    .expect("module");
    let mut store = tool_role_store(&engine, state());
    let _epoch = EpochHold::new(&engine).expect("epoch hold");
    let instance = Instance::new_async(&mut store, &module, &[]).await.expect("instance");
    let count = instance
        .get_typed_func::<i32, i32>(&mut store, "count")
        .expect("export");
    assert_eq!(
        count.call_async(&mut store, 200_000_000).await.expect("runs"),
        200_000_000
    );
}

#[tokio::test]
async fn the_budget_stops_a_guest_that_grows_memory_past_it() {
    let engine = engine().expect("engine");
    let module = Module::new(
        &engine,
        r#"(module (memory (export "m") 1)
                (func (export "grow") (param i32) (result i32)
                    (memory.grow (local.get 0))))"#,
    )
    .expect("module");
    let budget = ResourceBudget {
        memory_bytes: 4 * 65_536,
        ..ResourceBudget::default()
    };
    let mut store = tool_role_store(&engine, state().with_budget(budget));
    let instance = Instance::new_async(&mut store, &module, &[]).await.expect("instance");
    let grow = instance.get_typed_func::<i32, i32>(&mut store, "grow").expect("export");
    assert_eq!(grow.call_async(&mut store, 2).await.expect("within"), 1);
    assert_eq!(
        grow.call_async(&mut store, 16).await.expect("refused"),
        -1,
        "growth past the budget must fail inside the guest"
    );
}

#[tokio::test]
async fn a_component_call_does_not_wait_for_an_epoch_tick() {
    let Some(artifact) = crate::test_artifacts::required_component("trogonai-workspace-read-tool.wasm") else {
        return;
    };
    let engine = engine().expect("engine");
    let component = load_tool_component(&engine, &artifact).expect("the read tool loads");
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("one-kib.txt"), "x".repeat(1024)).expect("file");
    let read = || ToolRoleCall {
        session: "s".to_owned(),
        turn: 1,
        call: "c".to_owned(),
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: None,
        name: "read_file".to_owned(),
        input_json: r#"{"path":"one-kib.txt"}"#.to_owned(),
    };
    let admitted = || {
        let mut state = state();
        state.files.admit("main", workspace.path()).expect("workspace admitted");
        state
    };
    // A call that waits for its ticker takes at least one whole tick, because
    // the ticker sleeps a tick before it can be joined. So a single call that
    // finishes inside a tick shows that calls do not wait. Load and coverage
    // builds stall some calls, which a bound on the total time counts against
    // the test, but they rarely stall all of them.
    let mut fastest = std::time::Duration::MAX;
    for _ in 0..50 {
        let state = admitted();
        let started = std::time::Instant::now();
        let run = describe_and_call(&engine, &component, state, read())
            .await
            .expect("the call runs");
        fastest = fastest.min(started.elapsed());
        run.outcome.expect("the guest answers");
        if fastest < crate::EPOCH_TICK {
            break;
        }
    }
    assert!(
        fastest < crate::EPOCH_TICK,
        "every call took a whole epoch tick or longer; the fastest took {fastest:?}"
    );
}
