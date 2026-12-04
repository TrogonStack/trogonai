//! Unit tests.

use trogonai_harness_config::{SettingsLayer, SettingsReader};
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemorySecretStore};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

#[test]
fn settings_are_projected_to_only_component_config_ids() {
    let settings = SettingsReader::new(SettingsLayer::Profile)
        .read_json(r#"{"model":"openai/gpt-5","permission_mode":"ask","theme":"dark"}"#)
        .expect("valid native settings");
    let seed = ConfigProjection::from_settings(&settings);

    assert_eq!(seed.get("model"), Some(b"openai/gpt-5".to_vec()));
    assert_eq!(seed.get("mode"), Some(b"ask".to_vec()));
    assert_eq!(seed.get("core"), Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec()));
    assert_eq!(seed.get("theme"), None);
}

#[test]
fn gateway_and_vercel_explicitly_share_the_native_api_key() {
    assert_eq!(provider_key("gateway"), Ok(Profile::API_KEY_FILE));
    assert_eq!(provider_key("vercel"), Ok(Profile::API_KEY_FILE));
    assert_eq!(provider_key(Profile::API_KEY_FILE), Ok(Profile::API_KEY_FILE));
    assert_eq!(provider_key("codex"), Err(oauth_store::OauthStoreError::NotFound));
}

#[test]
fn oauth_uses_content_hash_compare_and_swap() {
    futures_executor::block_on(async {
        let secrets = MemorySecretStore::new();
        let first = commit_secret(&secrets, Profile::API_KEY_FILE, "first", None)
            .await
            .expect("create");
        assert_eq!(
            first,
            ContentHash::of(b"first").as_bytes().to_vec(),
            "the revision is the content hash"
        );
        assert_eq!(
            commit_secret(&secrets, Profile::API_KEY_FILE, "stale", Some(&[0; 32]),).await,
            Err(oauth_store::OauthStoreError::RevisionConflict)
        );
        let second = commit_secret(&secrets, Profile::API_KEY_FILE, "second", Some(&first))
            .await
            .expect("update");
        assert_eq!(second, ContentHash::of(b"second").as_bytes().to_vec());
        assert_eq!(secrets.get(Profile::API_KEY_FILE).as_deref(), Some("second"));
    });
}

#[test]
fn trogonai_config_writer_persists_only_model_and_mode_patches() {
    futures_executor::block_on(async {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let clock = FixedClock::new();
        let host = trogonai_harness_config::StoreHost::new(
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            Arc::new(FixedEntropy::zeroed()),
        );
        let store = trogonai_harness_config::Store::from_home(
            home.as_ref(),
            "/home/test",
            trogonai_harness_config::OpenMode::Writable,
            host,
        )
        .await
        .expect("writable settings");
        let writer = TrogonaiConfigWriter::new(store);

        writer
            .write(ConfigUpdate::Model("openai/gpt-5".to_owned()))
            .await
            .expect("model patch");
        writer
            .write(ConfigUpdate::Mode("ask".to_owned()))
            .await
            .expect("mode patch");

        let bytes = match writer.store.lock().await.load_primary().await.expect("stored settings") {
            trogonai_harness_config::PrimaryLoad::Valid(bytes) => bytes,
            other => panic!("expected valid settings, got {other:?}"),
        };
        let document: serde_json::Value = serde_json::from_slice(&bytes).expect("settings JSON");
        assert_eq!(document["models"]["gateway"], "openai/gpt-5");
        assert_eq!(document["permission_mode"], "ask");
        assert_eq!(document.as_object().expect("object").len(), 2);
    });
}

#[test]
fn locked_revisioned_secret_adapters_share_private_store_cas() {
    futures_executor::block_on(async {
        let profile = PrivateStore::new(MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR));
        let secrets = Arc::new(MemorySecretStore::new());
        let clock = FixedClock::new();
        let first = LockedRevisionedSecretStore::new(
            profile.clone(),
            secrets.clone(),
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock.clone())),
            CancelToken::new(),
        );
        let second = LockedRevisionedSecretStore::new(
            profile,
            secrets,
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            CancelToken::new(),
        );

        let revision = first
            .commit(Profile::API_KEY_FILE, "first".to_owned(), None)
            .await
            .expect("first commit");
        assert_eq!(
            second
                .commit(Profile::API_KEY_FILE, "stale".to_owned(), Some(vec![0; 32]),)
                .await,
            Err(oauth_store::OauthStoreError::RevisionConflict)
        );
        second
            .commit(Profile::API_KEY_FILE, "second".to_owned(), Some(revision))
            .await
            .expect("serialized update");
    });
}
