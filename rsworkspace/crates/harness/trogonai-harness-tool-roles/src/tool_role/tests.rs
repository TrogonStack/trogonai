use super::*;
use wasmtime::{Instance, Module};

fn state() -> ToolRoleState {
    ToolRoleState::new(WorkspaceFileLimits::default())
}

async fn run_spinning(state: ToolRoleState) -> String {
    let engine = engine().expect("engine");
    let module = Module::new(&engine, r#"(module (func (export "spin") (loop $again (br $again))))"#).expect("module");
    let interruption = state.interruption();
    let mut store = tool_role_store(&engine, state);
    let _ticker = EpochTicker::start(&engine, Duration::from_millis(1));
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
    let _ticker = EpochTicker::start(&engine, Duration::from_millis(1));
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
