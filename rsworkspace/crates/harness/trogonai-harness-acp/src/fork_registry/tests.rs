use trogonai_harness_host::memory::FixedEntropy;
use trogonai_harness_types::ProviderUsage;

use super::*;

#[test]
fn a_capability_clones_the_same_structurally_shared_snapshot() {
    let snapshot = Arc::new(KernelSnapshot::committed(
        Arc::<str>::from("lineage"),
        3,
        Arc::new(Vec::new()),
        0,
        ProviderUsage::default(),
    ));
    let token = retain(Arc::clone(&snapshot), &FixedEntropy::repeating([0x5a]));
    let restored = resolve(&token).expect("retained");

    assert!(Arc::ptr_eq(&snapshot, &restored));
    assert_eq!(restored.revision, 3);
}
