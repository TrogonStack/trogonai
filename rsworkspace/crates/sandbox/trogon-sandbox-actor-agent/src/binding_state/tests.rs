use super::*;

#[tokio::test]
async fn workspace_preparation_holds_binding_until_private_work_finishes() {
    let state = BindingState::new();
    let lease = LeaseId::new("workspace-lease");
    let other = LeaseId::new("other-lease");
    let guard = state.prepare_workspace(&lease).await;
    assert!(guard.is_some());
    assert!(matches!(state.resolve(&lease).await, Err(BindingError::Unbound)));
    assert!(state.workspace_startup.try_lock().is_err());
    drop(guard);
    assert!(state.allow_binding(&lease).await.is_some());
    assert!(state.allow_binding(&other).await.is_none());
    assert!(state.prepare_workspace(&lease).await.is_none());
}
