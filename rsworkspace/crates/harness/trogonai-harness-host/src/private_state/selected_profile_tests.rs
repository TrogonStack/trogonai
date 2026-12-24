use super::*;
use crate::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::Profile;

#[test]
fn explicit_profile_context_preserves_clones_and_stops_at_child_capabilities() {
    let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let parent = PrivateStore::new(root);
    assert_eq!(parent.profile_directory().as_str(), ".trogonai-agent");
    let profile = Profile::at("/profiles/work");
    let parent = parent.with_profile(&profile).unwrap();
    let cloned = parent.clone();
    assert_eq!(cloned.profile(), Some(&profile));
    assert_eq!(cloned.profile_directory().as_str(), "work");
    let child = futures_executor::block_on(cloned.child(&cloned.profile_directory())).unwrap();
    assert!(child.profile().is_none());
    assert_eq!(child.profile_directory().as_str(), ".trogonai-agent");
    assert!(
        futures_executor::block_on(child.handle().open_child_dir(&LeafName::new("work").unwrap()))
            .unwrap()
            .is_none()
    );
    let reopened = futures_executor::block_on(parent.existing_child(&parent.profile_directory()))
        .unwrap()
        .unwrap();
    assert!(reopened.profile().is_none());
}

#[test]
fn invalid_explicit_profile_context_is_not_replaced_by_default() {
    let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    assert!(matches!(
        PrivateStore::new(root).with_profile(&Profile::at("relative")),
        Err(DurableError::PathUnsafe)
    ));
}
