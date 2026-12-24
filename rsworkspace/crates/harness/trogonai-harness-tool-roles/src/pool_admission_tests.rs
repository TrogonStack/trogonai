use wasmtime::component::Component;
use wasmtime::{Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig};

use super::{InstancePools, POOL_SLOTS, engine_config, pool_admission, pooling_config};

/// The production pool with a few slots, so a test that needs a pool fails
/// rather than passing on the on-demand allocator.
fn small_pooling() -> PoolingAllocationConfig {
    let mut pooling = pooling_config();
    pooling
        .total_component_instances(2)
        .total_memories(2)
        .total_tables(2)
        .total_core_instances(2)
        .total_stacks(2);
    pooling
}

/// An engine on a small pool this crate does not know about.
fn small_pool() -> Engine {
    let mut config: Config = engine_config();
    config.allocation_strategy(InstanceAllocationStrategy::Pooling(small_pooling()));
    let engine = Engine::new(&config).expect("a two-slot pool fits");
    assert!(
        engine.pooling_allocator_metrics().is_some(),
        "the engine allocates from a pool"
    );
    engine
}

fn engine_in(pools: &InstancePools) -> Engine {
    pools.engine(engine_config(), small_pooling()).expect("engine")
}

#[test]
fn one_crate_pool_admits_every_component_through_one_semaphore() {
    let pools = InstancePools::new(2);
    let pooled = engine_in(&pools);
    let first = pools.admission(&pooled).expect("a pooled engine admits");
    let again = pools.admission(&pooled.clone()).expect("the same engine admits");
    assert!(std::sync::Arc::ptr_eq(&first, &again));
    assert_eq!(first.available_permits(), POOL_SLOTS as usize);

    let separate = pools.admission(&engine_in(&pools)).expect("the second pool admits");
    assert!(!std::sync::Arc::ptr_eq(&first, &separate));
}

#[test]
fn an_engine_past_the_pool_limit_allocates_on_demand_until_a_pool_is_dropped() {
    let pools = InstancePools::new(2);
    let first = engine_in(&pools);
    let second = engine_in(&pools);
    assert!(first.pooling_allocator_metrics().is_some());
    assert!(second.pooling_allocator_metrics().is_some());

    let past_the_limit = engine_in(&pools);
    assert!(past_the_limit.pooling_allocator_metrics().is_none());
    assert!(pools.admission(&past_the_limit).is_none(), "it has no pool to wait for");

    drop(first);
    assert!(engine_in(&pools).pooling_allocator_metrics().is_some());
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
