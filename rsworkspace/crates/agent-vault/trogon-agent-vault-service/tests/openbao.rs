//! `CredentialSecretStore` over a real OpenBao: put, rotate and destroy.
//! Needs Docker.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogon_agent_vault_domain::domain::ItemId;
use trogon_agent_vault_service::plaintext::Plaintext;
use trogon_agent_vault_service::ports::{PortError, VaultSecretStore};
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_secret_store::LiveOpenBao;

fn item() -> ItemId {
    ItemId::parse("itm_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e").unwrap()
}

#[tokio::test]
async fn an_item_secret_is_written_rotated_and_destroyed_in_openbao() {
    let openbao = LiveOpenBao::start().await;
    let store = CredentialSecretStore::new(openbao.store());

    let (secret_ref, first) = store
        .write_new(&item(), &Plaintext::new("one".to_owned()))
        .await
        .unwrap();
    assert_eq!(first.get(), 1);

    let second = store
        .write_version(&secret_ref, first, &Plaintext::new("two".to_owned()))
        .await
        .unwrap();
    assert_eq!(second.get(), 2);

    let stale = store
        .write_version(&secret_ref, first, &Plaintext::new("three".to_owned()))
        .await;
    assert!(matches!(stale, Err(PortError::Rejected(_))), "{stale:?}");

    store.destroy(&secret_ref).await.unwrap();
    store.destroy(&secret_ref).await.unwrap();

    let reborn = store.write_new(&item(), &Plaintext::new("again".to_owned())).await;
    assert!(reborn.is_ok(), "{reborn:?}");
}
