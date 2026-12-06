use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use crate::settings_patch::OpenMode;
use crate::settings_store::{Store, StoreHost};
use crate::settings_validation::MAX_SETTINGS_BYTES;

use super::*;

fn host() -> StoreHost {
    let clock = FixedClock::new();
    StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

fn store_holding(bytes: &[u8]) -> Store {
    let home = MemoryPrivateDir::new();
    home.put_file("settings.json", bytes.to_vec(), Mode::PRIVATE_FILE);
    block_on(Store::open(home, "/home/.trogonai-agent", OpenMode::ReadOnly, host())).expect("a readable settings store")
}

#[test]
fn a_missing_home_yields_empty_choices_without_error() {
    let environment = MapEnvironment::new();
    let store = store_holding(b"{}");

    let loaded = block_on(load_project_mcp_choices(
        &environment,
        &store,
        Path::new("/tmp/workspace"),
    ))
    .expect("HOME unset is not an error");

    assert_eq!(loaded, ProjectMcpChoiceLoad::default());
}

#[test]
fn a_relative_home_yields_empty_choices_as_an_unset_one_does() {
    let environment = MapEnvironment::new().with("HOME", "relative/home");
    let store = store_holding(br#"{"workspaces":{"/tmp/workspace":{"enableAllProjectMcpServers":true}}}"#);

    let loaded = block_on(load_project_mcp_choices(
        &environment,
        &store,
        Path::new("/tmp/workspace"),
    ))
    .expect("a relative HOME is not an error");

    assert_eq!(loaded, ProjectMcpChoiceLoad::default());
}

#[test]
fn an_absent_settings_file_yields_empty_choices() {
    let environment = MapEnvironment::new().with("HOME", "/home");
    let store = Store::read_only_absent("/home/.trogonai-agent", host());

    let loaded = block_on(load_project_mcp_choices(
        &environment,
        &store,
        Path::new("/tmp/workspace"),
    ))
    .expect("a missing file is not an error");

    assert_eq!(loaded, ProjectMcpChoiceLoad::default());
}

#[test]
fn a_workspace_without_saved_choices_yields_empty() {
    let environment = MapEnvironment::new().with("HOME", "/home");
    let store = store_holding(b"{}");

    let loaded = block_on(load_project_mcp_choices(
        &environment,
        &store,
        Path::new("/tmp/workspace"),
    ))
    .expect("a file with no workspaces entry is not an error");

    assert_eq!(loaded, ProjectMcpChoiceLoad::default());
}

#[test]
fn saved_enable_all_is_read_for_the_normalized_workspace_key() {
    let environment = MapEnvironment::new().with("HOME", "/home");
    let store = store_holding(br#"{"workspaces":{"/tmp/workspace":{"enableAllProjectMcpServers":true}}}"#);

    let loaded = block_on(load_project_mcp_choices(
        &environment,
        &store,
        Path::new("/tmp/workspace/"),
    ))
    .expect("saved choices load");

    assert!(loaded.choices.enable_all);
    assert!(loaded.diagnostics.is_empty());
}

#[test]
fn a_non_object_settings_file_is_rejected() {
    let environment = MapEnvironment::new().with("HOME", "/home");
    let store = store_holding(b"[1, 2, 3]");

    assert_eq!(
        block_on(load_project_mcp_choices(
            &environment,
            &store,
            Path::new("/tmp/workspace"),
        )),
        Err(LoadProjectMcpChoicesError::InvalidFormat)
    );
}

#[test]
fn a_settings_file_larger_than_trogonai_writes_is_rejected() {
    let environment = MapEnvironment::new().with("HOME", "/home");
    let store = store_holding(&vec![b' '; MAX_SETTINGS_BYTES + 1]);

    assert_eq!(
        block_on(load_project_mcp_choices(
            &environment,
            &store,
            Path::new("/tmp/workspace"),
        )),
        Err(LoadProjectMcpChoicesError::TooLarge)
    );
}
