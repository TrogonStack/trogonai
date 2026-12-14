use trogon_credential_domain::{
    CredentialFingerprint, CredentialIdentity, CredentialKind, CredentialMetadata, CredentialOwnerId, CredentialRef,
    CredentialScope, CredentialStatus, CredentialVersion, SourceIntegrationId, SourceKind,
};
use trogon_decider_runtime::Decider;

use super::{ActivateCredentialWrite, CredentialDecideError, CredentialState, RequestCredentialWrite};
use crate::{evolve_stream, initial_state, releasable_version};

#[test]
fn replay_releases_the_provider_version_only_after_activation() {
    let scope = CredentialScope::integration(
        CredentialOwnerId::new("project-a").unwrap(),
        SourceKind::OpenAi,
        SourceIntegrationId::new("provider-a").unwrap(),
    );
    let identity = CredentialIdentity::derive(scope, CredentialKind::SecretToken);
    let write = RequestCredentialWrite::new(identity.clone());
    let empty = CredentialState::default();
    let (pending, requested) = RequestCredentialWrite::decide(&empty, &write)
        .unwrap()
        .handle(empty, &write)
        .unwrap();
    let mut replay = initial_state();
    for event in requested.iter() {
        replay = evolve_stream(write.stream_id(), replay, event).unwrap();
    }
    assert_eq!(&replay, pending.as_ref());
    assert_eq!(releasable_version(&replay).unwrap(), None);

    let stored = CredentialRef::new(identity, CredentialVersion::new(1).unwrap());
    let activate = ActivateCredentialWrite::new(CredentialMetadata::new(
        stored.clone(),
        CredentialStatus::Active,
        CredentialFingerprint::new("fingerprint").unwrap(),
    ));
    let (active, activated) = ActivateCredentialWrite::decide(&pending, &activate)
        .unwrap()
        .handle(pending, &activate)
        .unwrap();
    for event in activated.iter() {
        replay = evolve_stream(write.stream_id(), replay, event).unwrap();
    }
    assert_eq!(&replay, active.as_ref());
    assert_eq!(releasable_version(&replay).unwrap(), Some(stored));
    assert!(matches!(
        RequestCredentialWrite::decide(&active, &write),
        Err(CredentialDecideError::AlreadyExists { .. })
    ));
}
