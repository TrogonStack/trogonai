#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]
use crate::HostState;
use crate::core::trogonstack::trogonai::manager_services as wit;
use wasmtime::component::{Accessor, HasSelf};
impl wit::Host for HostState {}
impl wit::HostWithStore<HostState> for HasSelf<HostState> {
    async fn bootstrap(
        a: &Accessor<HostState, Self>,
        parent: String,
        id: String,
    ) -> Result<wit::BootstrapMetadata, wit::BootstrapError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::BootstrapError::OpenNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.manager_bootstrap(scope, parent, id).await
    }
    async fn invalidate(a: &Accessor<HostState, Self>, parent: String) -> Result<(), wit::InvalidateError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::InvalidateError::UnavailableNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.manager_invalidate(scope, parent).await
    }
    async fn history(
        a: &Accessor<HostState, Self>,
        parent: String,
        id: String,
        cursor: Option<String>,
        limit: u32,
    ) -> Result<wit::HistoryPage, wit::HistoryError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::HistoryError::SessionStoreUnavailable)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.manager_history(scope, parent, id, cursor, limit).await
    }
}
