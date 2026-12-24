//! One `config-store` contract, held to by every backend a guest may meet.
//!
//! The store holds three records (`model`, `core`, `mode`) and nothing else;
//! `model` and `core` are one setting seen two ways. A guest learns the same
//! thing from the same `get` and is refused the same `set` whether its host
//! wired the in-memory slot or the native settings document. Every scenario
//! runs once per backend. What only the native store can do, keeping the
//! rest of the settings document out of the guest's reach and untouched, is
//! tested against the document itself.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use trogonai_harness_config::{
    OpenMode, PrimaryLoad, SettingsLayer, SettingsReader, Store as SettingsStore, StoreHost,
};
use trogonai_harness_host::Mode;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::Profile;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::config_store::ConfigError;
use trogonai_harness_wasmtime_host::{
    ConfigBackend, ConfigProjection, InMemoryConfigBackend, NativeConfigBackend, StoreScope, TrogonaiConfigWriter,
};

const VALUE_LIMIT: usize = 8 * 1024 * 1024;
const SETTINGS_FILE: &str = "settings.json";

fn settings_host() -> StoreHost {
    let clock = FixedClock::new();
    StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

async fn settings_store(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> SettingsStore {
    SettingsStore::from_home(home.as_ref(), "/home/ada", mode, settings_host())
        .await
        .expect("a home trogonai may open")
}

/// A native backend over a home whose settings document holds `document`.
async fn native_backend(home: &Arc<MemoryPrivateDir>, document: &str) -> NativeConfigBackend {
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR).put_file(
        SETTINGS_FILE,
        document.as_bytes().to_vec(),
        Mode::PRIVATE_FILE,
    );
    let settings = SettingsReader::new(SettingsLayer::Profile)
        .read_json(document)
        .expect("a valid settings document");
    let store = settings_store(home, OpenMode::Writable).await;
    NativeConfigBackend::new(
        ConfigProjection::from_settings(&settings),
        Arc::new(TrogonaiConfigWriter::new(store)),
    )
}

/// The settings document as the host would read it back.
async fn document_in(home: &Arc<MemoryPrivateDir>) -> trogonai_harness_config::Settings {
    let store = settings_store(home, OpenMode::ReadOnly).await;
    let PrimaryLoad::Valid(bytes) = store.load_primary().await.expect("readable") else {
        panic!("the settings document is there and valid");
    };
    SettingsReader::new(SettingsLayer::Profile)
        .read_json(std::str::from_utf8(&bytes).expect("utf-8"))
        .expect("a valid settings document")
}

async fn backends() -> Vec<(&'static str, Arc<dyn ConfigBackend>)> {
    let home = MemoryPrivateDir::new();
    vec![
        ("in-memory", Arc::new(InMemoryConfigBackend::new())),
        ("native", Arc::new(native_backend(&home, "{}").await)),
    ]
}

fn scope() -> StoreScope {
    StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("valid workspace"))
}

#[tokio::test]
async fn only_the_three_records_exist() {
    for (name, backend) in backends().await {
        let scope = scope();
        for id in ["terminal", "settings", "theme", "", "Model"] {
            assert_eq!(
                backend.config_get(&scope, id.to_owned()).await,
                Ok(None),
                "{name}: {id:?} reads as absent"
            );
            assert_eq!(
                backend.config_set(&scope, id.to_owned(), b"{}".to_vec()).await,
                Err(ConfigError::NotFound),
                "{name}: {id:?} is refused on write"
            );
        }
    }
}

#[tokio::test]
async fn model_and_core_are_one_setting_seen_two_ways() {
    for (name, backend) in backends().await {
        let scope = scope();
        backend
            .config_set(&scope, "model".to_owned(), b"openai/gpt-5".to_vec())
            .await
            .unwrap_or_else(|error| panic!("{name}: set model {error:?}"));
        assert_eq!(
            backend.config_get(&scope, "core".to_owned()).await,
            Ok(Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec())),
            "{name}: core follows model"
        );

        backend
            .config_set(
                &scope,
                "core".to_owned(),
                br#"{"defaultModel":"anthropic/claude"}"#.to_vec(),
            )
            .await
            .unwrap_or_else(|error| panic!("{name}: set core {error:?}"));
        assert_eq!(
            backend.config_get(&scope, "model".to_owned()).await,
            Ok(Some(b"anthropic/claude".to_vec())),
            "{name}: model follows core"
        );
    }
}

#[tokio::test]
async fn mode_matches_the_shipped_permission_modes() {
    for (name, backend) in backends().await {
        let scope = scope();
        for mode in ["auto", "ask", "full-access", "ask"] {
            backend
                .config_set(&scope, "mode".to_owned(), mode.as_bytes().to_vec())
                .await
                .unwrap_or_else(|error| panic!("{name}: set mode {mode} {error:?}"));
            assert_eq!(
                backend.config_get(&scope, "mode".to_owned()).await,
                Ok(Some(mode.as_bytes().to_vec())),
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn a_value_that_is_not_its_records_shape_is_refused_and_changes_nothing() {
    for (name, backend) in backends().await {
        let scope = scope();
        backend
            .config_set(&scope, "model".to_owned(), b"openai/gpt-5".to_vec())
            .await
            .expect(name);
        backend
            .config_set(&scope, "mode".to_owned(), b"ask".to_vec())
            .await
            .expect(name);

        for (case, id, value) in [
            ("an empty model", "model", Vec::new()),
            ("a model that is not text", "model", vec![0xff, 0xfe]),
            ("core that is not json", "core", b"not json".to_vec()),
            ("core that is not an object", "core", b"[]".to_vec()),
            (
                "core with an extra key",
                "core",
                br#"{"defaultModel":"x","other":1}"#.to_vec(),
            ),
            ("core without a model", "core", br#"{"otherModel":"x"}"#.to_vec()),
            ("core with an empty model", "core", br#"{"defaultModel":""}"#.to_vec()),
            ("a mode nobody offers", "mode", b"yolo".to_vec()),
            ("a removed mode", "mode", b"code".to_vec()),
            ("a mode in the wrong case", "mode", b"Ask".to_vec()),
        ] {
            assert_eq!(
                backend.config_set(&scope, id.to_owned(), value).await,
                Err(ConfigError::Failed),
                "{name}: {case}"
            );
        }

        assert_eq!(
            backend.config_get(&scope, "model".to_owned()).await,
            Ok(Some(b"openai/gpt-5".to_vec())),
            "{name}: refused writes left the model alone"
        );
        assert_eq!(
            backend.config_get(&scope, "core".to_owned()).await,
            Ok(Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec())),
            "{name}: and its core twin"
        );
        assert_eq!(
            backend.config_get(&scope, "mode".to_owned()).await,
            Ok(Some(b"ask".to_vec())),
            "{name}: and the mode"
        );
    }
}

#[tokio::test]
async fn a_value_past_the_limit_is_too_large_before_it_is_read() {
    for (name, backend) in backends().await {
        let scope = scope();
        let value = vec![b'a'; VALUE_LIMIT + 1];
        assert_eq!(
            backend.config_set(&scope, "model".to_owned(), value).await,
            Err(ConfigError::TooLarge),
            "{name}"
        );
    }
}

#[tokio::test]
async fn native_permission_projection_preserves_every_startup_policy() {
    for (permission, mode) in [("auto", "auto"), ("ask", "ask"), ("yolo", "full-access")] {
        let home = MemoryPrivateDir::new();
        let document = format!(r#"{{"permission_mode":"{permission}"}}"#);
        let backend = native_backend(&home, &document).await;
        assert_eq!(
            backend.config_get(&scope(), "mode".to_owned()).await,
            Ok(Some(mode.as_bytes().to_vec()))
        );
        assert_eq!(document_in(&home).await.permission_mode.unwrap().label(), permission);
    }
}

/// Native only by construction: the in-memory slot has no document behind it
/// for a write to disturb.
#[tokio::test]
async fn a_native_write_changes_only_its_own_setting_in_the_document() {
    let home = MemoryPrivateDir::new();
    let backend = native_backend(
        &home,
        r#"{"model":"openai/gpt-5","permission_mode":"auto","theme":"dark"}"#,
    )
    .await;
    let scope = scope();
    assert_eq!(
        backend.config_get(&scope, "model".to_owned()).await,
        Ok(Some(b"openai/gpt-5".to_vec())),
        "the projection starts from the document"
    );
    assert_eq!(
        backend.config_get(&scope, "mode".to_owned()).await,
        Ok(Some(b"auto".to_vec())),
        "auto retains its own mode identity"
    );
    assert_eq!(
        backend.config_get(&scope, "theme".to_owned()).await,
        Ok(None),
        "the theme never crosses the boundary"
    );

    backend
        .config_set(&scope, "mode".to_owned(), b"ask".to_vec())
        .await
        .expect("mode is written through");
    let document = document_in(&home).await;
    assert_eq!(document.permission_mode.map(|mode| mode.label()), Some("ask"));
    assert_eq!(document.theme.as_deref(), Some("dark"), "theme survived");
    assert_eq!(
        document.active_model().map(|model| model.as_str().to_owned()),
        Some("openai/gpt-5".to_owned()),
        "the model survived a mode change"
    );

    backend
        .config_set(&scope, "model".to_owned(), b"anthropic/claude".to_vec())
        .await
        .expect("model is written through");
    let document = document_in(&home).await;
    assert_eq!(
        document.active_model().map(|model| model.as_str().to_owned()),
        Some("anthropic/claude".to_owned())
    );
    assert_eq!(document.permission_mode.map(|mode| mode.label()), Some("ask"));
    assert_eq!(document.theme.as_deref(), Some("dark"), "theme still survived");
}

/// Native only by construction: a refused write must not have reached the
/// document either.
#[tokio::test]
async fn a_refused_native_write_never_reaches_the_document() {
    let home = MemoryPrivateDir::new();
    let backend = native_backend(&home, r#"{"permission_mode":"ask","theme":"dark"}"#).await;
    let scope = scope();
    assert_eq!(
        backend.config_set(&scope, "mode".to_owned(), b"yolo".to_vec()).await,
        Err(ConfigError::Failed)
    );
    let document = document_in(&home).await;
    assert_eq!(document.permission_mode.map(|mode| mode.label()), Some("ask"));
    assert_eq!(document.theme.as_deref(), Some("dark"));
}
