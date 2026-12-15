use wasmtime::component::Component;
use wasmtime::{Config, Engine, InstanceAllocationStrategy};

use super::{POOL_SLOTS, engine_config, pool_admission, pooled_engine, pooling_config};

/// An engine on a few slots of the production pool, so a test that needs a
/// pool fails rather than passing on the on-demand allocator.
fn small_pool() -> Engine {
    let mut pooling = pooling_config();
    pooling
        .total_component_instances(2)
        .total_memories(2)
        .total_tables(2)
        .total_core_instances(2)
        .total_stacks(2);
    let mut config: Config = engine_config();
    config.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
    let engine = Engine::new(&config).expect("a two-slot pool fits");
    assert!(
        engine.pooling_allocator_metrics().is_some(),
        "the engine allocates from a pool"
    );
    engine
}

#[test]
fn one_crate_pool_admits_every_component_through_one_semaphore() {
    let pooled = pooled_engine(engine_config()).expect("engine");
    let Some(first) = pool_admission(&pooled) else {
        // The pool could not be reserved here, so the engine fell back.
        assert!(pooled.pooling_allocator_metrics().is_none());
        return;
    };
    let again = pool_admission(&pooled.clone()).expect("the same engine admits");
    assert!(std::sync::Arc::ptr_eq(&first, &again));
    assert_eq!(first.available_permits(), POOL_SLOTS as usize);

    let other = pooled_engine(engine_config()).expect("engine");
    // A second pool may not fit where the first did; that engine falls back.
    if let Some(separate) = pool_admission(&other) {
        assert!(!std::sync::Arc::ptr_eq(&first, &separate));
    }
}

#[test]
fn an_engine_this_crate_did_not_pool_admits_without_waiting() {
    let on_demand = Engine::new(&engine_config()).expect("engine");
    assert!(pool_admission(&on_demand).is_none());
    // A caller's pool has limits the crate does not know, so it is not gated.
    assert!(pool_admission(&small_pool()).is_none());
}

#[test]
fn the_pool_compiles_a_module_with_more_than_one_memory_and_table() {
    let wasm = wat::parse_str("(component (core module (memory 1) (memory 1) (table 1 funcref) (table 1 funcref)))")
        .expect("valid text");
    Component::new(&small_pool(), wasm).expect("the budget admits two memories and two tables");
}

#[test]
fn the_pool_compiles_a_module_whose_instance_metadata_passes_a_mebibyte() {
    let globals = "(global (mut i64) (i64.const 0))".repeat(70_000);
    let wasm = wat::parse_str(format!("(component (core module {globals}))")).expect("valid text");
    Component::new(&small_pool(), wasm).expect("the on-demand allocator runs it, so the pool does too");
}
