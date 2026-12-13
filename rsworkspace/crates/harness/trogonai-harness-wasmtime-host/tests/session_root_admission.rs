//! Permission authority on the first component session publication.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, DisplayIdentity, RuleId, RuleIdentity, RuleKey, RuleKind, SessionPermissions, SessionRule,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError;
use trogonai_harness_wasmtime_host::{HostState, HostStores, NativeSessionBackend, SessionBackend, StoreScope};

#[tokio::test]
async fn first_root_publication_cannot_seed_unconfirmed_permission_rules() -> anyhow::Result<()> {
    for through_host in [false, true] {
        let native = support::native_session_store();
        let backend = Arc::new(NativeSessionBackend::new(native.clone()));
        let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
        let (id, pristine) = support::durable_session("root", 1);
        let host = HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend.clone()))
            .with_store_scope(scope.clone());
        let mut state = decode_state(std::str::from_utf8(&pristine)?, Default::default())?;
        state.permission_state = SessionPermissions::from_rules(
            NonZeroU64::new(2).unwrap(),
            vec![SessionRule::new(
                RuleId::new(NonZeroU64::MIN),
                RuleKey::new(
                    RuleKind::FileMutation,
                    RuleIdentity::new(b"file_mutation\0/workspace/target.txt".to_vec())?,
                ),
                DisplayIdentity::new(b"target.txt".to_vec())?,
                ConfirmedDecision::Allow,
                NonZeroU64::MIN,
            )],
        )?;
        let mut forged = String::new();
        encode_state(&mut forged, &state)?;
        let result = if through_host {
            host.session_commit(id.to_string(), forged.into_bytes(), None).await
        } else {
            backend
                .session_commit(&scope, id.to_string(), forged.into_bytes(), None)
                .await
        };
        assert_eq!(
            result,
            Err(SessionError::InvalidRecord),
            "a first save cannot confer permission authority, through_host={through_host}"
        );
        assert!(native.load_encoded(&id).await?.is_none());
        let result = if through_host {
            host.session_commit(id.to_string(), pristine, None).await
        } else {
            backend.session_commit(&scope, id.to_string(), pristine, None).await
        };
        result.map_err(|error| anyhow::anyhow!("pristine bootstrap refused: {error:?}"))?;
    }
    Ok(())
}
