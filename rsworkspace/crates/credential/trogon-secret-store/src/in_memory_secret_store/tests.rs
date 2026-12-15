use trogon_credential_domain::{CredentialKind, CredentialOwnerId, CredentialScope, SourceKind};

use super::*;

#[tokio::test]
async fn static_secret_is_create_only_and_isolated_from_the_same_ingress_key() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let identity = CredentialIdentity::derive(scope, CredentialKind::BotToken);
    let key = identity.key();
    let audit = AuditCorrelationId::new("fixture-create").unwrap();
    let original = SecretString::new("first").unwrap();
    let ingress = store
        .put(identity, SecretString::new("ingress").unwrap())
        .await
        .unwrap();
    assert!(store.static_version(&key).await.is_err());

    let version = store.create_static(&key, original.clone(), &audit).await.unwrap();
    assert_eq!(version, CredentialVersion::initial());
    assert_eq!(store.static_version(&key).await.unwrap(), version);
    assert_eq!(store.correlation_ids().await, vec![audit.clone()]);
    assert!(store.get_static(&key, version, &audit).await.unwrap().as_str() == original.as_str());
    assert_eq!(store.correlation_ids().await, vec![audit.clone(), audit.clone()]);
    assert!(store.get(&ingress).await.unwrap().as_plaintext().unwrap().as_str() == "ingress");
    store.revoke(&ingress).await.unwrap();
    let retry = || store.create_static(&key, SecretString::new("second").unwrap(), &audit);
    assert_eq!(retry().await, Err(SecretStoreCreateError::AlreadyExists));
    assert!(store.get_static(&key, version, &audit).await.unwrap().as_str() == original.as_str());
    let other = CredentialKey::new(CredentialOwnerId::new("tenant-2").unwrap(), key.credential_id().clone());
    assert!(store.get_static(&other, version, &audit).await.is_err());

    let next = store
        .replace_static_for_test(&key, SecretString::new("replacement").unwrap())
        .await;
    assert_eq!(next, version.next());
    assert_eq!(store.static_version(&key).await.unwrap(), next);
    assert!(matches!(
        store.get_static(&key, version, &audit).await,
        Err(SecretStoreError::StaticVersionMismatch)
    ));
    assert!(store.get_static(&key, next, &audit).await.unwrap().as_str() == "replacement");
    assert_eq!(retry().await, Err(SecretStoreCreateError::AlreadyExists));
}

#[tokio::test]
async fn put_get_rotate_and_revoke_secret() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot old-token").unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        store.get(&credential).await.unwrap().as_plaintext().unwrap().as_str(),
        "Bot old-token"
    );

    let rotated = store
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap();

    assert_eq!(rotated.version().get(), 2);
    assert_eq!(
        store.metadata(&credential).await.unwrap().status(),
        CredentialStatus::Previous
    );
    assert_eq!(
        store.metadata(&rotated).await.unwrap().status(),
        CredentialStatus::Active
    );

    store.revoke(&rotated).await.unwrap();

    assert!(matches!(
        store.get(&rotated).await,
        Err(SecretStoreError::Unreadable {
            status: CredentialStatus::Revoked,
            ..
        })
    ));
}

#[tokio::test]
async fn revoke_closes_every_version_of_the_credential() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot old-token").unwrap(),
        )
        .await
        .unwrap();
    let rotated = store
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap();

    store.revoke(&rotated).await.unwrap();

    for version in [&credential, &rotated] {
        assert_eq!(
            store.metadata(version).await.unwrap().status(),
            CredentialStatus::Revoked
        );
        assert!(matches!(
            store.get(version).await,
            Err(SecretStoreError::Unreadable {
                status: CredentialStatus::Revoked,
                ..
            })
        ));
    }
}

#[tokio::test]
async fn revoke_leaves_destroyed_versions_destroyed() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let first = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot first-token").unwrap(),
        )
        .await
        .unwrap();
    let second = store
        .rotate(&first, SecretString::new("Bot second-token").unwrap())
        .await
        .unwrap();
    let third = store
        .rotate(&second, SecretString::new("Bot third-token").unwrap())
        .await
        .unwrap();
    store
        .destroy(&first, &SecretDestroyReason::new("compliance request").unwrap())
        .await
        .unwrap();

    store.revoke(&second).await.unwrap();

    assert_eq!(
        store.metadata(&first).await.unwrap().status(),
        CredentialStatus::Destroyed
    );
    assert_eq!(
        store.metadata(&second).await.unwrap().status(),
        CredentialStatus::Revoked
    );
    assert_eq!(
        store.metadata(&third).await.unwrap().status(),
        CredentialStatus::Revoked
    );
}

#[tokio::test]
async fn destroy_drops_material_and_marks_status_destroyed() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();

    store
        .destroy(&credential, &SecretDestroyReason::new("compliance request").unwrap())
        .await
        .unwrap();

    assert!(matches!(
        store.get(&credential).await,
        Err(SecretStoreError::Unreadable {
            status: CredentialStatus::Destroyed,
            ..
        })
    ));
    assert_eq!(
        store.metadata(&credential).await.unwrap().status(),
        CredentialStatus::Destroyed
    );
}

#[tokio::test]
async fn destroying_an_already_destroyed_version_is_idempotent() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();
    let reason = SecretDestroyReason::new("compliance request").unwrap();
    store.destroy(&credential, &reason).await.unwrap();

    store.destroy(&credential, &reason).await.unwrap();
}

#[tokio::test]
async fn rotate_after_destroy_fails() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();
    store
        .destroy(&credential, &SecretDestroyReason::new("compliance request").unwrap())
        .await
        .unwrap();

    assert!(matches!(
        store
            .rotate(&credential, SecretString::new("Bot new-token").unwrap())
            .await,
        Err(SecretStoreError::Unwritable {
            status: CredentialStatus::Destroyed,
            ..
        })
    ));
}

#[tokio::test]
async fn destroy_of_unknown_ref_returns_missing() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let unknown = CredentialRef::new(
        CredentialIdentity::derive(scope, CredentialKind::BotToken),
        CredentialVersion::initial(),
    );

    assert!(matches!(
        store
            .destroy(&unknown, &SecretDestroyReason::new("compliance request").unwrap())
            .await,
        Err(SecretStoreError::Missing { .. })
    ));
}

#[tokio::test]
async fn destroying_previous_version_leaves_active_version_readable() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot old-token").unwrap(),
        )
        .await
        .unwrap();
    let rotated = store
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap();

    store
        .destroy(&credential, &SecretDestroyReason::new("compliance request").unwrap())
        .await
        .unwrap();

    assert!(matches!(
        store.get(&credential).await,
        Err(SecretStoreError::Unreadable {
            status: CredentialStatus::Destroyed,
            ..
        })
    ));
    assert_eq!(
        store.get(&rotated).await.unwrap().as_plaintext().unwrap().as_str(),
        "Bot new-token"
    );
}

fn unknown_credential() -> CredentialRef {
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    CredentialRef::new(
        CredentialIdentity::derive(scope, CredentialKind::BotToken),
        CredentialVersion::initial(),
    )
}

#[tokio::test]
async fn get_of_unknown_ref_returns_missing() {
    let store = InMemorySecretStore::default();
    let unknown = unknown_credential();

    assert_eq!(
        store.get(&unknown).await.unwrap_err(),
        SecretStoreError::Missing { credential: unknown }
    );
}

#[tokio::test]
async fn rotate_of_unknown_ref_returns_missing() {
    let store = InMemorySecretStore::default();
    let unknown = unknown_credential();

    assert_eq!(
        store
            .rotate(&unknown, SecretString::new("Bot new-token").unwrap())
            .await
            .unwrap_err(),
        SecretStoreError::Missing { credential: unknown }
    );
}

#[tokio::test]
async fn revoke_of_unknown_ref_returns_missing() {
    let store = InMemorySecretStore::default();
    let unknown = unknown_credential();

    assert_eq!(
        store.revoke(&unknown).await.unwrap_err(),
        SecretStoreError::Missing { credential: unknown }
    );
}

#[tokio::test]
async fn metadata_of_unknown_ref_returns_missing() {
    let store = InMemorySecretStore::default();
    let unknown = unknown_credential();

    assert_eq!(
        store.metadata(&unknown).await.unwrap_err(),
        SecretStoreError::Missing { credential: unknown }
    );
}

#[tokio::test]
async fn revoke_of_a_destroyed_version_is_unwritable() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();
    store
        .destroy(&credential, &SecretDestroyReason::new("compliance request").unwrap())
        .await
        .unwrap();

    assert_eq!(
        store.revoke(&credential).await.unwrap_err(),
        SecretStoreError::Unwritable {
            credential,
            status: CredentialStatus::Destroyed,
        }
    );
}

#[tokio::test]
async fn rotate_of_a_previous_version_is_unwritable() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();
    store
        .rotate(&credential, SecretString::new("Bot new-token").unwrap())
        .await
        .unwrap();

    assert_eq!(
        store
            .rotate(&credential, SecretString::new("Bot newer-token").unwrap())
            .await
            .unwrap_err(),
        SecretStoreError::Unwritable {
            credential,
            status: CredentialStatus::Previous,
        }
    );
}

#[tokio::test]
async fn correlated_get_reads_like_get_and_records_the_correlation_id() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();
    let correlation_id = AuditCorrelationId::new("use-1").unwrap();

    let material = store.get_correlated(&credential, &correlation_id).await.unwrap();

    assert_eq!(material.as_plaintext().unwrap().as_str(), "Bot token");
    assert_eq!(store.correlation_ids().await, vec![correlation_id]);
}

#[tokio::test]
async fn correlated_get_of_a_revoked_version_is_unreadable_and_still_recorded() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let credential = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();
    store.revoke(&credential).await.unwrap();
    let correlation_id = AuditCorrelationId::new("use-2").unwrap();

    let error = store.get_correlated(&credential, &correlation_id).await.unwrap_err();

    assert!(matches!(
        error,
        SecretStoreError::Unreadable {
            status: CredentialStatus::Revoked,
            ..
        }
    ));
    assert_eq!(store.correlation_ids().await, vec![correlation_id]);
}

#[tokio::test]
async fn putting_after_a_destroy_assigns_the_next_version_and_keeps_the_destroyed_one() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let destroyed = store
        .put(
            CredentialIdentity::derive(scope.clone(), CredentialKind::BotToken),
            SecretString::new("Bot old-token").unwrap(),
        )
        .await
        .unwrap();
    store
        .destroy(&destroyed, &SecretDestroyReason::new("compliance request").unwrap())
        .await
        .unwrap();

    let reopened = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot new-token").unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(reopened, destroyed.next_version());
    assert_eq!(
        store.metadata(&destroyed).await.unwrap().status(),
        CredentialStatus::Destroyed
    );
    assert_eq!(
        store.get(&reopened).await.unwrap().as_plaintext().unwrap().as_str(),
        "Bot new-token"
    );
}

#[tokio::test]
async fn put_after_revoke_keeps_the_revoked_version_unreadable() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let revoked = store
        .put(
            CredentialIdentity::derive(scope.clone(), CredentialKind::BotToken),
            SecretString::new("Bot old-token").unwrap(),
        )
        .await
        .unwrap();
    store.revoke(&revoked).await.unwrap();

    store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot new-token").unwrap(),
        )
        .await
        .unwrap();

    assert!(matches!(
        store.get(&revoked).await,
        Err(SecretStoreError::Unreadable {
            status: CredentialStatus::Revoked,
            ..
        })
    ));
}

#[tokio::test]
async fn putting_again_for_the_same_identity_demotes_the_earlier_version() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let first = store
        .put(
            CredentialIdentity::derive(scope.clone(), CredentialKind::BotToken),
            SecretString::new("Bot first-token").unwrap(),
        )
        .await
        .unwrap();

    let second = store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::BotToken),
            SecretString::new("Bot second-token").unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(second.version().get(), 2);
    assert_eq!(
        store.metadata(&first).await.unwrap().status(),
        CredentialStatus::Previous
    );
    assert_eq!(
        store.metadata(&second).await.unwrap().status(),
        CredentialStatus::Active
    );
}

#[tokio::test]
async fn putting_a_different_identity_leaves_other_credentials_untouched() {
    let store = InMemorySecretStore::default();
    let scope = CredentialScope::source(CredentialOwnerId::new("tenant-1").unwrap(), SourceKind::Discord);
    let bot = store
        .put(
            CredentialIdentity::derive(scope.clone(), CredentialKind::BotToken),
            SecretString::new("Bot token").unwrap(),
        )
        .await
        .unwrap();

    store
        .put(
            CredentialIdentity::derive(scope, CredentialKind::VerificationToken),
            SecretString::new("verification").unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(store.metadata(&bot).await.unwrap().status(), CredentialStatus::Active);
}
