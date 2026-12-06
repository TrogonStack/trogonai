use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::artifacts::{
    self as wit, HostArtifact, HostArtifactWithStore, HostScope, HostScopeWithStore, HostWithStore,
};
use trogonai_harness_wasmtime_host::{HostState, engine};
use wasmtime::component::{HasSelf, Resource};

type H = HasSelf<HostState>;

fn payload(length: usize) -> wit::Payload {
    wit::Payload::Binary(wit::BinaryContent {
        media_type: "application/octet-stream".into(),
        data: vec![42; length],
    })
}

#[tokio::test]
async fn invocation_scope_cleanup_preserves_session_artifacts_until_explicit_release() -> anyhow::Result<()> {
    let mut store = wasmtime::Store::new(&engine()?, HostState::in_memory());
    store
        .run_concurrent(async |accessor| {
            let initial = H::current_scope(accessor).await.unwrap();
            let session = H::put(
                accessor,
                Resource::new_borrow(initial.rep()),
                payload(4096),
                wit::Lifetime::Session,
            )
            .await
            .unwrap();
            accessor
                .with(|mut access| HostScope::drop(access.get(), initial))
                .unwrap();
            for _ in 0..24 {
                let scope = H::current_scope(accessor).await.unwrap();
                let other = H::current_scope(accessor).await.unwrap();
                let mut invocation = Vec::new();
                for _ in 0..12 {
                    let reference = H::put(
                        accessor,
                        Resource::new_borrow(scope.rep()),
                        payload(8192),
                        wit::Lifetime::Invocation,
                    )
                    .await
                    .unwrap();
                    let open = H::open(accessor, Resource::new_borrow(scope.rep()), reference.clone())
                        .await
                        .unwrap();
                    invocation.push((reference, open));
                }
                accessor
                    .with(|mut access| HostScope::drop(access.get(), scope))
                    .unwrap();
                for (_, open) in &invocation {
                    assert_eq!(
                        H::read(accessor, Resource::new_borrow(open.rep()), 0, 1)
                            .await
                            .unwrap()
                            .bytes,
                        [42]
                    );
                }
                accessor
                    .with(|mut access| HostScope::drop(access.get(), other))
                    .unwrap();
                let next = H::current_scope(accessor).await.unwrap();
                for (reference, open) in invocation {
                    assert!(matches!(
                        H::read(accessor, Resource::new_borrow(open.rep()), 0, 1).await,
                        Err(wit::ArtifactError::NotFound)
                    ));
                    assert!(matches!(
                        H::open(accessor, Resource::new_borrow(next.rep()), reference).await,
                        Err(wit::ArtifactError::NotFound)
                    ));
                    accessor
                        .with(|mut access| HostArtifact::drop(access.get(), open))
                        .unwrap();
                }
                let retained = H::open(accessor, Resource::new_borrow(next.rep()), session.clone())
                    .await
                    .unwrap();
                assert_eq!(
                    H::read(accessor, Resource::new_borrow(retained.rep()), 0, 8192)
                        .await
                        .unwrap()
                        .total_bytes,
                    4096
                );
                accessor
                    .with(|mut access| HostArtifact::drop(access.get(), retained))
                    .unwrap();
                accessor.with(|mut access| HostScope::drop(access.get(), next)).unwrap();
                let live = accessor
                    .with(|mut access| access.get().service_resource_snapshot())
                    .unwrap();
                assert_eq!(
                    (
                        live.artifact_scopes,
                        live.artifact_handles,
                        live.artifact_records,
                        live.artifact_bytes
                    ),
                    (0, 0, 1, 4096)
                );
            }
            let scope = H::current_scope(accessor).await.unwrap();
            let open = H::open(accessor, Resource::new_borrow(scope.rep()), session.clone())
                .await
                .unwrap();
            H::release(accessor, Resource::new_borrow(scope.rep()), session.clone())
                .await
                .unwrap();
            assert!(matches!(
                H::read(accessor, Resource::new_borrow(open.rep()), 0, 1).await,
                Err(wit::ArtifactError::NotFound)
            ));
            assert!(matches!(
                H::open(accessor, Resource::new_borrow(scope.rep()), session).await,
                Err(wit::ArtifactError::NotFound)
            ));
            accessor
                .with(|mut access| HostArtifact::drop(access.get(), open))
                .unwrap();
            accessor
                .with(|mut access| HostScope::drop(access.get(), scope))
                .unwrap();
        })
        .await?;
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    Ok(())
}

#[tokio::test]
async fn artifact_payload_refusal_preserves_existing_data_and_repeated_explicit_release() -> anyhow::Result<()> {
    let mut store = wasmtime::Store::new(&engine()?, HostState::in_memory());
    store
        .run_concurrent(async |accessor| {
            let scope = H::current_scope(accessor).await.unwrap();
            let mut retained = Vec::new();
            for _ in 0..24 {
                let reference = H::put(
                    accessor,
                    Resource::new_borrow(scope.rep()),
                    payload(64 * 1024),
                    wit::Lifetime::Session,
                )
                .await
                .unwrap();
                retained.push(reference);
            }
            assert!(matches!(
                H::put(
                    accessor,
                    Resource::new_borrow(scope.rep()),
                    payload(8 * 1024 * 1024 + 1),
                    wit::Lifetime::Session
                )
                .await,
                Err(wit::ArtifactError::TooLarge)
            ));
            for reference in retained {
                let open = H::open(accessor, Resource::new_borrow(scope.rep()), reference.clone())
                    .await
                    .unwrap();
                let bytes = H::read(accessor, Resource::new_borrow(open.rep()), 0, 64 * 1024)
                    .await
                    .unwrap();
                assert_eq!(bytes.bytes, vec![42; 64 * 1024]);
                assert!(bytes.end);
                H::release(accessor, Resource::new_borrow(scope.rep()), reference)
                    .await
                    .unwrap();
                assert!(matches!(
                    H::read(accessor, Resource::new_borrow(open.rep()), 0, 1).await,
                    Err(wit::ArtifactError::NotFound)
                ));
                accessor
                    .with(|mut access| HostArtifact::drop(access.get(), open))
                    .unwrap();
            }
            accessor
                .with(|mut access| HostScope::drop(access.get(), scope))
                .unwrap();
        })
        .await?;
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    Ok(())
}
