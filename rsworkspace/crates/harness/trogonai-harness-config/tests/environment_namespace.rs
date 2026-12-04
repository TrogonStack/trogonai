//! Settings loading uses the application namespace and ignores retired inputs.

use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_config::{ConfigPaths, SettingsLoader};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_types::ProviderId;

#[test]
fn workspace_settings_are_loaded_from_the_application_file() {
    let environment = MapEnvironment::new();
    let paths = ConfigPaths::discover(&environment, "/work/repo").expect("workspace paths");
    let files = Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai-agent.json", r#"{"context":false}"#));

    let settings =
        block_on(SettingsLoader::new(&paths, files).merged(&environment)).expect("readable workspace settings");

    assert_eq!(settings.context, Some(false));
    assert_eq!(paths.workspace_settings(), Path::new("/work/repo/.trogonai-agent.json"));
}

#[test]
fn a_retired_workspace_file_is_ignored_when_the_application_file_is_absent() {
    let environment = MapEnvironment::new();
    let paths = ConfigPaths::discover(&environment, "/work/repo").expect("workspace paths");
    let files = Arc::new(MemoryFileSystem::new().with_file("/work/repo/.trogonai.json", r#"{"context":false}"#));

    let settings = block_on(SettingsLoader::new(&paths, files).merged(&environment))
        .expect("a retired workspace file does not configure the run");

    assert_eq!(settings.context, None);
}

#[test]
fn a_retired_workspace_file_cannot_override_the_application_file() {
    let environment = MapEnvironment::new();
    let paths = ConfigPaths::discover(&environment, "/work/repo").expect("workspace paths");
    let files = Arc::new(
        MemoryFileSystem::new()
            .with_file("/work/repo/.trogonai-agent.json", r#"{"context":false}"#)
            .with_file("/work/repo/.trogonai.json", r#"{"context":true}"#),
    );

    let settings =
        block_on(SettingsLoader::new(&paths, files).merged(&environment)).expect("readable workspace settings");

    assert_eq!(settings.context, Some(false));
}

#[test]
fn the_application_provider_binding_selects_the_runtime_provider() {
    let environment = MapEnvironment::new().with("TROGONAI_AGENT_PROVIDER", "grok");
    let paths = ConfigPaths::discover(&environment, "/work/repo").expect("workspace paths");
    let files = Arc::new(MemoryFileSystem::new());

    let settings =
        block_on(SettingsLoader::new(&paths, files).merged(&environment)).expect("the selected provider is valid");

    assert_eq!(settings.provider, Some(ProviderId::Grok));
}

#[test]
fn a_retired_provider_binding_does_not_select_the_runtime_provider() {
    let environment = MapEnvironment::new().with("TROGONAI_PROVIDER", "grok");
    let paths = ConfigPaths::discover(&environment, "/work/repo").expect("workspace paths");
    let files = Arc::new(MemoryFileSystem::new());

    let settings = block_on(SettingsLoader::new(&paths, files).merged(&environment))
        .expect("retired provider bindings are ignored");

    assert_eq!(settings.provider, None);
}
