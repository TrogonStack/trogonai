//! Settings files a previous runtime wrote, read through `SettingsLoader::merged`.
//!
//! `tests/fixtures/` holds real files: one with keys no current reader knows,
//! and one in the retired per-workspace `workspaces` nesting
//! `docs/reference/formats.md` documents the runtime still reads. Every fixture here is
//! loaded by a test; none is regenerated to make a test pass.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_config::{ConfigPaths, SettingsLoader};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

const SETTINGS_LEGACY_WORKSPACES: &str = include_str!("fixtures/settings_legacy_workspaces.json");
const SETTINGS_UNKNOWN_KEYS: &str = include_str!("fixtures/settings_unknown_keys.json");

/// A machine where nothing waits and nothing is unpredictable.
fn store_host() -> trogonai_harness_config::StoreHost {
    let clock = FixedClock::new();
    trogonai_harness_config::StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

/// A store over a profile holding this settings file.
fn profile_holding(text: &str) -> trogonai_harness_config::Store {
    let home = MemoryPrivateDir::new();
    home.put_file("settings.json", text.as_bytes().to_vec(), Mode::PRIVATE_FILE);
    block_on(trogonai_harness_config::Store::open(
        home,
        "/home/ada/.trogonai-agent",
        trogonai_harness_config::OpenMode::ReadOnly,
        store_host(),
    ))
    .expect("a profile trogonai can read")
}

fn paths(workspace: &str) -> ConfigPaths {
    ConfigPaths::in_home("/home/ada", workspace).expect("a workspace root")
}

fn no_workspace_files() -> Arc<dyn trogonai_harness_host::FileSystem> {
    Arc::new(MemoryFileSystem::new())
}

#[test]
fn unknown_top_level_keys_are_ignored_and_the_known_keys_still_apply() {
    let files = no_workspace_files();
    let paths = paths("/work/repo");
    let profile = profile_holding(SETTINGS_UNKNOWN_KEYS);

    let settings = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .merged(&MapEnvironment::new()),
    )
    .expect("quantum_entanglement, telemetry and future_list stop nothing");

    assert_eq!(settings.active_model().map(|model| model.as_str()), Some("gateway/one"));
    assert_eq!(settings.fast_mode, Some(false));
}

#[test]
fn a_legacy_workspaces_block_still_configures_the_workspace_it_names() {
    let files = no_workspace_files();
    let paths = paths("/work/repo");
    let profile = profile_holding(SETTINGS_LEGACY_WORKSPACES);

    let settings = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .merged(&MapEnvironment::new()),
    )
    .expect("the older workspaces nesting still loads");

    assert_eq!(settings.active_model().map(|model| model.as_str()), Some("gateway/two"));
    assert_eq!(settings.fast_mode, Some(true));
    assert_eq!(settings.collapse_tool_calls, Some(true));
    assert_eq!(settings.prompt_history_enabled, Some(false));
    assert_eq!(settings.statusline_context, Some(true));
}

/// `merge_workspace_overrides` clears `update_channel` before merging the
/// workspace block: which build the runtime upgrades to is not a per-workspace
/// decision, so the workspace's `"update_channel":"dev"` is dropped even
/// though every other key in the same block applies.
#[test]
fn update_channel_is_not_taken_from_a_legacy_workspace_block() {
    let files = no_workspace_files();
    let paths = paths("/work/repo");
    let profile = profile_holding(SETTINGS_LEGACY_WORKSPACES);

    let settings = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .merged(&MapEnvironment::new()),
    )
    .expect("the older workspaces nesting still loads");

    assert_eq!(settings.update_channel, None);
}

#[test]
fn a_legacy_workspaces_block_for_another_workspace_does_not_reach_this_one() {
    let files = no_workspace_files();
    let paths = paths("/work/other");
    let profile = profile_holding(SETTINGS_LEGACY_WORKSPACES);

    let settings = block_on(
        SettingsLoader::new(&paths, files)
            .reading_profile(&profile)
            .merged(&MapEnvironment::new()),
    )
    .expect("the older workspaces nesting still loads");

    assert_eq!(
        settings.active_model().map(|model| model.as_str()),
        Some("gateway/three")
    );
    assert_eq!(settings.fast_mode, None);
    assert_eq!(settings.collapse_tool_calls, None);
}
