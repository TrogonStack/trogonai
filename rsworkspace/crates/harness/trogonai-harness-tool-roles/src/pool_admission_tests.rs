use wasmtime::Engine;

use super::{POOL_SLOTS, engine, engine_config, pool_admission};

#[test]
fn one_pooled_engine_admits_every_component_through_one_semaphore() {
    let pooled = engine().expect("engine");
    if pooled.pooling_allocator_metrics().is_none() {
        // The pool could not be reserved here, so the engine fell back.
        return;
    }
    let first = pool_admission(&pooled).expect("a pooled engine admits");
    let again = pool_admission(&pooled.clone()).expect("a pooled engine admits");
    assert!(std::sync::Arc::ptr_eq(&first, &again));
    assert_eq!(first.available_permits(), POOL_SLOTS as usize);

    let other = engine().expect("engine");
    let separate = pool_admission(&other).expect("a pooled engine admits");
    assert!(!std::sync::Arc::ptr_eq(&first, &separate));
}

#[test]
fn an_engine_without_a_pool_admits_without_waiting() {
    let on_demand = Engine::new(&engine_config()).expect("engine");
    assert!(pool_admission(&on_demand).is_none());
}
