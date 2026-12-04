//! Unit tests.

use wasmtime::{Instance, Memory, MemoryType, Module, TypedFunc};

use super::*;

/// `(module (func (export "run") (loop br 0)))`, assembled by hand because
/// the engine is built without the text format.
const SPIN_FOREVER: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic, version
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: func () -> ()
    0x03, 0x02, 0x01, 0x00, // function: one of type 0
    0x07, 0x07, 0x01, 0x03, 0x72, 0x75, 0x6e, 0x00, 0x00, // export "run" func 0
    0x0a, 0x09, 0x01, 0x07, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b, // loop br 0
];

const PAGE: usize = 64 * 1024;

async fn spinning(store: &mut Store<HostState>) -> wasmtime::Result<TypedFunc<(), ()>> {
    let module = Module::new(store.engine(), SPIN_FOREVER)?;
    let instance = Instance::new_async(&mut *store, &module, &[]).await?;
    instance.get_typed_func::<(), ()>(&mut *store, "run")
}

#[test]
fn a_memory_that_would_cross_the_budget_does_not_grow() {
    let engine = engine().expect("engine");
    let state = HostState::denied().with_budget(ResourceBudget {
        memory_bytes: 4 * PAGE,
        ..ResourceBudget::default()
    });
    let mut store = store(&engine, state);
    let memory = Memory::new(&mut store, MemoryType::new(1, None).expect("a one-page memory type")).expect("one page");
    memory.grow(&mut store, 3).expect("growth within the budget");
    assert!(memory.grow(&mut store, 1).is_err());
    assert_eq!(memory.size(&store), 4);
}

#[tokio::test]
async fn a_store_may_not_hold_more_instances_than_the_budget_allows() {
    let engine = engine().expect("engine");
    let state = HostState::denied().with_budget(ResourceBudget {
        instances: 1,
        ..ResourceBudget::default()
    });
    let mut store = store(&engine, state);
    let module = Module::new(&engine, SPIN_FOREVER).expect("the module compiles");
    Instance::new_async(&mut store, &module, &[])
        .await
        .expect("the first instance");
    assert!(Instance::new_async(&mut store, &module, &[]).await.is_err());
}

#[tokio::test]
async fn an_interrupted_guest_traps_inside_a_loop_that_never_calls_the_host() {
    let engine = engine().expect("engine");
    let state = HostState::denied();
    let interruption = state.interruption();
    let mut store = store(&engine, state);
    let run = spinning(&mut store).await.expect("the module instantiates");
    let _ticker = EpochTicker::start(&engine, Duration::from_millis(1));

    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        interruption.interrupt();
    });
    let error = run
        .call_async(&mut store, ())
        .await
        .expect_err("the loop is stopped from outside");
    stopper.join().expect("the stopper finishes");
    assert!(format!("{error:#}").contains(INTERRUPTED), "unexpected trap: {error:#}");
    assert!(
        !store.data().interruption().requested(),
        "the trap spent the request, so a later call is not trapped by it"
    );
}

#[tokio::test]
async fn a_request_wakes_whoever_waits_on_it_and_is_spent_once_delivered() {
    let interruption = Interruption::default();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), interruption.until_requested())
            .await
            .is_err(),
        "nothing to wake up for yet"
    );

    let waiter = {
        let interruption = interruption.clone();
        tokio::spawn(async move { interruption.until_requested().await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    interruption.interrupt();
    tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("the waiter wakes")
        .expect("the waiter finishes");

    assert!(interruption.requested());
    interruption.until_requested().await;
    assert!(interruption.deliver(), "the request was pending");
    assert!(!interruption.deliver(), "and is spent after one delivery");
    assert!(!interruption.requested());
}

#[tokio::test]
async fn an_interrupted_call_the_guest_never_returns_from_is_abandoned() {
    let interruption = Interruption::default();
    let call = async {
        std::future::pending::<()>().await;
        Ok::<_, wasmtime::Error>(Ok::<_, wasmtime::Error>(Ok::<(), GuestNever>(())))
    };
    interruption.interrupt();
    let error = interruptible(&interruption, call, "core run")
        .await
        .expect_err("the call is abandoned");
    assert!(format!("{error:#}").contains(INTERRUPTED), "{error:#}");
    assert!(!interruption.requested(), "the request is spent so shutdown may run");
}

#[derive(Debug)]
enum GuestNever {}

#[tokio::test]
async fn an_uninterrupted_guest_yields_at_each_tick_and_keeps_running() {
    let engine = engine().expect("engine");
    let mut store = store(&engine, HostState::denied());
    let run = spinning(&mut store).await.expect("the module instantiates");
    let _ticker = EpochTicker::start(&engine, Duration::from_millis(1));

    let outcome = tokio::time::timeout(Duration::from_millis(50), run.call_async(&mut store, ())).await;
    assert!(
        outcome.is_err(),
        "the guest kept running through many ticks rather than trapping"
    );
}
