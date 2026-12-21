#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]
use crate::HostState;
use crate::core::trogonstack::trogonai::relationship_records as wit;
use wasmtime::component::{Accessor, HasSelf};
impl wit::Host for HostState {}
impl wit::HostWithStore<HostState> for HasSelf<HostState> {
    async fn ensure_child(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        child_id: String,
    ) -> Result<wit::EnsureResult, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_ensure_child(scope, parent, target, child_id).await
    }
    async fn remove_child(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        child_id: String,
    ) -> Result<bool, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_remove_child(scope, parent, target, child_id).await
    }
    async fn bump_generation(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
    ) -> Result<u64, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_bump_generation(scope, parent, target).await
    }
    async fn recover_for_query(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
    ) -> Result<(), wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_recover_for_query(scope, parent, target).await
    }
    async fn repair_for_query(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
    ) -> Result<(), wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_repair_for_query(scope, parent, target).await
    }
    async fn page(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        cursor: Option<wit::Cursor>,
        limit: u32,
        scan: u32,
    ) -> Result<wit::CandidatePage, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend
            .relationship_page(scope, parent, target, cursor, limit, scan)
            .await
    }
    async fn state(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
    ) -> Result<wit::IndexState, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_state(scope, parent, target).await
    }
    async fn candidate_at(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        expected_generation: u64,
        slot_index: u64,
    ) -> Result<Option<wit::Candidate>, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend
            .relationship_candidate_at(scope, parent, target, expected_generation, slot_index)
            .await
    }
    async fn lookup_slot(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        child_id: String,
    ) -> Result<Option<wit::LookupResult>, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_lookup_slot(scope, parent, target, child_id).await
    }
    async fn migrate_legacy_page(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
    ) -> Result<wit::MigrationStats, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend.relationship_migrate_legacy_page(scope, parent, target).await
    }
    async fn delivery_page(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        limit: u32,
        scan: u32,
    ) -> Result<wit::CandidatePage, wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend
            .relationship_delivery_page(scope, parent, target, limit, scan)
            .await
    }
    async fn advance_delivery(
        a: &Accessor<HostState, Self>,
        parent: String,
        target: String,
        expected_start: u64,
        next_offset: u64,
    ) -> Result<(), wit::IndexError> {
        let (backend, scope) = a.with(|mut a| {
            let s = a.get();
            s.policy
                .session_access()
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            Ok((s.stores.sessions.clone(), s.store_scope.clone()))
        })?;
        backend
            .relationship_advance_delivery(scope, parent, target, expected_start, next_offset)
            .await
    }
}
