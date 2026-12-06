use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use trogonai_harness_mcp::project_config::{
    DISABLED_SERVERS_KEY, ENABLE_ALL_KEY, ENABLED_SERVERS_KEY, ProjectMcpAction,
};

use super::*;
use crate::settings_patch::{DurablePath, ModelPreferencePatch, ProjectMcpMutation, SettingsModel};
use trogonai_harness_types::ProviderId;

/// A durable home holding a settings file with these contents.
fn home_holding(bytes: &[u8]) -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, bytes.to_vec(), Mode::PRIVATE_FILE);
    home
}

/// A machine where nothing waits and nothing is unpredictable.
fn host() -> StoreHost {
    let clock = FixedClock::new();
    StoreHost::new(
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        Arc::new(FixedEntropy::zeroed()),
    )
}

/// A writable store over a durable home.
fn writable(home: Arc<MemoryPrivateDir>) -> Store {
    block_on(Store::open(home, "/home/.trogonai-agent", OpenMode::Writable, host()))
        .expect("a private home trogonai can open")
}

#[test]
fn a_home_that_is_not_there_reads_as_a_settings_file_that_is_not_there() {
    let store = Store::read_only_absent("/home/.trogonai-agent", host());

    assert_eq!(store.availability(), Availability::ReadOnlyAbsent);
    assert_eq!(
        block_on(store.load_primary()).expect("a store with nothing to read"),
        PrimaryLoad::Absent
    );
}

#[test]
fn a_profile_nobody_has_made_yet_is_made_by_the_store_that_will_write_it() {
    let home = MemoryPrivateDir::new();

    let store = block_on(Store::from_home(&*home, "/home/ada", OpenMode::Writable, host()))
        .expect("a home trogonai may write into");

    assert_eq!(store.availability(), Availability::Writable);
    assert_eq!(store.display_root(), Path::new("/home/ada/.trogonai-agent"));
    assert_eq!(home.names(), vec![Profile::DIR_NAME.to_owned()]);
}

#[test]
fn a_profile_nobody_has_made_yet_is_not_made_by_a_store_that_only_reads() {
    let home = MemoryPrivateDir::new();

    let store = block_on(Store::from_home(&*home, "/home/ada", OpenMode::ReadOnly, host()))
        .expect("a home with nothing configured in it");

    assert_eq!(store.availability(), Availability::ReadOnlyAbsent);
    assert_eq!(store.display_root(), Path::new("/home/ada/.trogonai-agent"));
    assert!(home.names().is_empty());
}

#[test]
fn a_profile_that_is_already_there_is_the_one_the_settings_are_read_out_of() {
    let home = MemoryPrivateDir::new();
    let profile = home.put_isolated_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(PRIMARY_NAME, b"{\"model\":\"one\"}".to_vec(), Mode::PRIVATE_FILE);

    let store = block_on(Store::from_home(&*home, "/home/ada", OpenMode::ReadOnly, host()))
        .expect("a profile trogonai can read");

    assert_eq!(
        block_on(store.load_primary()).expect("a readable settings file"),
        PrimaryLoad::Valid(b"{\"model\":\"one\"}".to_vec())
    );
}

#[test]
fn something_that_is_not_a_directory_under_the_profiles_name_is_not_opened_around() {
    let home = MemoryPrivateDir::new();
    home.put_file(Profile::DIR_NAME, Vec::new(), Mode::PRIVATE_FILE);

    let refused = block_on(Store::from_home(&*home, "/home/ada", OpenMode::Writable, host())).err();

    assert!(matches!(refused, Some(StoreError::PathUnsafe)));
}

#[test]
fn a_settings_file_holding_an_object_is_the_object_it_holds() {
    let store = writable(home_holding(b"{\"model\":\"one\"}"));

    assert_eq!(
        block_on(store.load_primary()).expect("a readable settings file"),
        PrimaryLoad::Valid(b"{\"model\":\"one\"}".to_vec())
    );
}

#[test]
fn a_settings_file_nobody_can_parse_is_told_apart_from_one_that_is_not_there() {
    let store = writable(home_holding(b"{ this is not settings"));

    assert_eq!(
        block_on(store.load_primary()).expect("a file that is there"),
        PrimaryLoad::Invalid
    );
}

#[test]
fn a_settings_file_holding_something_other_than_an_object_is_not_settings() {
    let store = writable(home_holding(b"[1, 2, 3]"));

    assert_eq!(
        block_on(store.load_primary()).expect("a file that is there"),
        PrimaryLoad::Invalid
    );
}

#[test]
fn a_settings_file_too_large_to_be_one_is_not_read_into_memory() {
    let store = writable(home_holding(&vec![b' '; MAX_SETTINGS_BYTES + 1]));

    assert_eq!(
        block_on(store.load_primary()).expect("a file that is there"),
        PrimaryLoad::Oversized
    );
}

#[test]
fn settings_kept_somewhere_else_and_linked_into_the_profile_are_read_through_the_link() {
    let home = MemoryPrivateDir::new();
    home.put_symlink_to(
        PRIMARY_NAME,
        b"{\"model\":\"linked/model\"}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    let store = writable(home);

    assert_eq!(
        block_on(store.load_primary()).expect("a link trogonai follows to its own settings"),
        PrimaryLoad::Valid(b"{\"model\":\"linked/model\"}".to_vec())
    );
}

#[test]
fn a_link_where_the_settings_file_belongs_is_written_through_and_left_standing() {
    let home = MemoryPrivateDir::new();
    home.put_symlink_to(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE);
    let mut store = writable(Arc::clone(&home));

    let outcome = block_on(store.apply_user_patch(UserSettingsPatch {
        fast_mode: Some(true),
        ..UserSettingsPatch::default()
    }))
    .expect("a linked settings file trogonai can write");

    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    let written = home
        .read_through_link(PRIMARY_NAME)
        .expect("the link still reaches the file that was written");
    assert!(String::from_utf8_lossy(&written).contains("fast_mode"));
    assert!(
        home.read(PRIMARY_NAME).is_none(),
        "publishing by rename would have put a file where the link was"
    );
}

#[test]
fn a_link_that_reaches_nothing_is_a_settings_file_that_is_not_there() {
    let home = MemoryPrivateDir::new();
    home.put_symlink(PRIMARY_NAME);
    let store = writable(home);

    assert_eq!(
        block_on(store.load_primary()).expect("a link with nothing behind it"),
        PrimaryLoad::Absent
    );
}

#[test]
fn a_settings_file_something_else_also_has_a_name_for_is_not_private_state() {
    let home = MemoryPrivateDir::new();
    home.put_linked_file(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE, 2);
    let store = writable(home);

    assert_eq!(block_on(store.load_primary()), Err(StoreError::PathUnsafe));
}

#[test]
fn a_home_anyone_can_write_is_refused_even_to_a_reader() {
    let home = MemoryPrivateDir::with_mode(Mode::new(0o777));

    assert_eq!(
        block_on(Store::open(home, "/home/.trogonai-agent", OpenMode::ReadOnly, host())).err(),
        Some(StoreError::PermissionsUnsupported)
    );
}

#[test]
fn a_reader_refuses_a_widened_home_rather_than_narrowing_it() {
    let home = MemoryPrivateDir::with_mode(Mode::new(0o777));

    let handle: Arc<dyn PrivateDirHandle> = home.clone();
    let opened = block_on(Store::open(handle, "/home/.trogonai-agent", OpenMode::ReadOnly, host()));

    assert!(opened.is_err());
    assert_eq!(
        block_on(home.stat()).expect("a directory").mode,
        Mode::new(0o777),
        "reading somebody's settings is not a licence to change their home"
    );
}

#[test]
fn a_settings_file_anyone_can_write_is_refused_to_a_reader() {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::new(0o666));
    let store = block_on(Store::open(home, "/home/.trogonai-agent", OpenMode::ReadOnly, host()))
        .expect("a private home trogonai can open");

    assert_eq!(block_on(store.load_primary()), Err(StoreError::PermissionsUnsupported));
}

#[test]
fn a_host_that_cannot_hold_a_file_to_its_owner_is_not_written_through() {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::new(0o666));
    home.faults().refuse_permissions();

    let store = Store {
        home: Some(PrivateStore::new(home)),
        display_root: PathBuf::from("/home/.trogonai-agent"),
        availability: Availability::Writable,
        mode: OpenMode::Writable,
        host: host(),
        tracer: Tracer::disabled(),
        last_failure_cleanup: LegacyCleanup::default(),
    };

    assert_eq!(block_on(store.load_primary()), Err(StoreError::PermissionsUnsupported));
}

#[test]
fn the_newest_saved_copy_that_still_parses_is_the_one_offered() {
    let home = MemoryPrivateDir::new();
    let backups = home.put_dir(Profile::BACKUPS_DIR, Mode::PRIVATE_DIR);
    backups.put_file(
        "settings.json.backup.100-0000000000000001-00000000000000000000000000000000",
        b"{\"model\":\"old\"}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    backups.put_file(
        "settings.json.backup.200-0000000000000002-00000000000000000000000000000000",
        b"{\"model\":\"new\"}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    let store = writable(home);

    assert_eq!(
        block_on(store.newest_valid_backup_path()).expect("a backups directory"),
        Some(PathBuf::from(
            "/home/.trogonai-agent/backups/settings.json.backup.200-0000000000000002-00000000000000000000000000000000"
        ))
    );
}

#[test]
fn a_saved_copy_that_is_itself_unreadable_is_no_use_to_anybody() {
    let home = MemoryPrivateDir::new();
    let backups = home.put_dir(Profile::BACKUPS_DIR, Mode::PRIVATE_DIR);
    backups.put_file(
        "settings.json.backup.100-0000000000000001-00000000000000000000000000000000",
        b"{\"model\":\"old\"}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    backups.put_file(
        "settings.json.backup.200-0000000000000002-00000000000000000000000000000000",
        b"{ this one is damaged too".to_vec(),
        Mode::PRIVATE_FILE,
    );
    let store = writable(home);

    assert_eq!(
        block_on(store.newest_valid_backup_path()).expect("a backups directory"),
        Some(PathBuf::from(
            "/home/.trogonai-agent/backups/settings.json.backup.100-0000000000000001-00000000000000000000000000000000"
        ))
    );
}

#[test]
fn a_profile_that_has_never_saved_a_copy_offers_none() {
    let store = writable(MemoryPrivateDir::new());

    assert_eq!(
        block_on(store.newest_valid_backup_path()).expect("a home with no backups"),
        None
    );
}

/// The patch that names one gateway model and nothing else.
fn model_patch(name: &str) -> UserSettingsPatch {
    UserSettingsPatch {
        model_preference: Some(ModelPreferencePatch {
            provider: ProviderId::Gateway,
            model: SettingsModel::new(name).expect("a model a settings file can hold"),
        }),
        ..UserSettingsPatch::default()
    }
}

/// Every name the profile's saved copies are filed under.
fn saved_copies(home: &Arc<MemoryPrivateDir>) -> Vec<String> {
    let directory = LeafName::new(Profile::BACKUPS_DIR).expect("a static directory name");
    let Ok(Some(backups)) = block_on(home.open_child_dir(&directory)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = block_on(backups.children())
        .expect("a directory trogonai can read")
        .into_iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

/// What the settings file holds now.
fn primary(store: &Store) -> Vec<u8> {
    match block_on(store.load_primary()).expect("a readable settings file") {
        PrimaryLoad::Valid(bytes) => bytes,
        other => panic!("a settings file trogonai just wrote reads back as {other:?}"),
    }
}

#[test]
fn a_profile_with_no_durable_home_has_no_settings_to_change() {
    let mut store = Store::read_only_absent("/home/.trogonai-agent", host());

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::Unavailable)
    );
}

#[test]
fn a_store_opened_to_read_is_not_a_store_that_writes() {
    let mut store = block_on(Store::open(
        home_holding(b"{}"),
        "/home/.trogonai-agent",
        OpenMode::ReadOnly,
        host(),
    ))
    .expect("a private home trogonai can open");

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::Unavailable)
    );
}

#[test]
fn a_change_that_asks_for_nothing_is_not_a_change_the_file_is_opened_for() {
    let home = home_holding(b"{}");
    let mut store = writable(Arc::clone(&home));

    assert_eq!(
        block_on(store.apply_user_patch(UserSettingsPatch::default())),
        Ok(CommitOutcome::Unchanged)
    );
    assert_eq!(primary(&store), b"{}");
}

#[test]
fn a_change_the_file_already_holds_is_not_written_a_second_time() {
    let home = home_holding(b"{\"models\":{\"gateway\":\"openai/gpt-5.4\"}}");
    let mut store = writable(Arc::clone(&home));

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Ok(CommitOutcome::Unchanged)
    );
    assert!(
        saved_copies(&home).is_empty(),
        "a change nobody made is not a change worth keeping the old file for"
    );
}

#[test]
fn a_change_reported_as_committed_is_a_change_the_file_reads_back() {
    let home = home_holding(b"{}");
    let mut store = writable(Arc::clone(&home));

    let outcome = block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))).expect("a change trogonai can write");

    assert_eq!(
        outcome,
        CommitOutcome::Committed(CommittedSettings {
            scope: SettingsScope::User,
            cleanup: LegacyCleanup::default(),
            permission_rules_removed: 0,
            authority_reduced: false,
        })
    );
    assert_eq!(primary(&store), b"{\"models\":{\"gateway\":\"openai/gpt-5.4\"}}\n");
}

#[test]
fn a_settings_file_that_was_never_there_is_written_rather_than_refused() {
    let home = MemoryPrivateDir::new();
    let mut store = writable(Arc::clone(&home));

    block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))).expect("a profile that has never held settings");

    assert_eq!(primary(&store), b"{\"models\":{\"gateway\":\"openai/gpt-5.4\"}}\n");
}

#[test]
fn what_the_file_held_before_a_change_is_kept_where_it_can_be_read_back() {
    let home = home_holding(b"{\"models\":{\"gateway\":\"openai/gpt-5.3\"}}");
    let mut store = writable(Arc::clone(&home));

    block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))).expect("a change trogonai writes");

    let copies = saved_copies(&home);
    assert_eq!(copies.len(), 1, "one change keeps one copy, got {copies:?}");
    assert!(
        copies[0].starts_with(CopyKind::Backup.prefix()),
        "what a change replaced is filed as what it replaced: {copies:?}"
    );
}

#[test]
fn a_settings_file_nobody_can_parse_is_kept_before_the_change_is_refused() {
    let home = home_holding(b"{ this is not settings");
    let mut store = writable(Arc::clone(&home));

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::InvalidFormat)
    );

    let copies = saved_copies(&home);
    assert_eq!(copies.len(), 1, "damage is kept once, got {copies:?}");
    assert!(
        copies[0].starts_with(CopyKind::Corrupt.prefix()),
        "a file trogonai could not read is filed as damage: {copies:?}"
    );
}

#[test]
fn a_preference_a_change_moves_is_copied_aside_under_its_own_name() {
    let home = home_holding(b"{\"workspaces\":{\"/w\":{\"model\":\"openai/gpt-5.3\"}}}");
    let mut store = writable(Arc::clone(&home));

    let outcome = block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))).expect("a change trogonai can write");

    let CommitOutcome::Committed(committed) = outcome else {
        panic!("a change that retires a key is a change");
    };
    assert_eq!(committed.cleanup.fields_removed, 1);
    assert_eq!(committed.cleanup.workspaces_changed, 1);
    assert_eq!(
        committed.cleanup.recovery_paths,
        vec![PathBuf::from(
            "/home/.trogonai-agent/backups/settings.json.preference-migration.model.json"
        )]
    );
    assert!(
        saved_copies(&home).contains(&"settings.json.preference-migration.model.json".to_owned()),
        "what a moved preference used to say is somewhere a person can go read it"
    );
}

#[test]
fn a_host_that_cannot_lock_the_file_is_a_host_that_does_not_change_it() {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE);
    home.faults().refuse_locks();
    let mut store = writable(Arc::clone(&home));

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::LockUnsupported)
    );
    assert_eq!(primary(&store), b"{}");
}

#[test]
fn a_change_that_never_reached_the_file_says_the_old_contents_are_still_there() {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE);
    home.faults().fail_rename();
    let mut store = writable(Arc::clone(&home));

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::CommitFailed)
    );
    assert_eq!(primary(&store), b"{}");
}

#[test]
fn a_change_nothing_confirmed_is_reported_as_neither_done_nor_undone() {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE);
    home.put_file(LOCK_NAME, Vec::new(), Mode::PRIVATE_FILE);
    let mut store = writable(Arc::clone(&home));
    home.faults().fail_dir_sync();

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::CommitIndeterminate)
    );
}

#[test]
fn what_a_change_that_stopped_mid_way_left_behind_is_offered_once() {
    let home = MemoryPrivateDir::new();
    home.put_file(
        PRIMARY_NAME,
        b"{\"workspaces\":{\"/w\":{\"model\":\"openai/gpt-5.3\"}}}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    home.put_file(LOCK_NAME, Vec::new(), Mode::PRIVATE_FILE);
    home.put_isolated_dir(Profile::BACKUPS_DIR, Mode::PRIVATE_DIR);
    let mut store = writable(Arc::clone(&home));
    home.faults().fail_dir_sync();

    assert_eq!(
        block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))),
        Err(StoreError::CommitIndeterminate)
    );

    let cleanup = store.take_failure_cleanup();
    assert_eq!(cleanup.fields_removed, 1);
    assert_eq!(cleanup.recovery_paths.len(), 1);
    assert!(
        store.take_failure_cleanup().is_empty(),
        "what was already handed over is not handed over twice"
    );
}

#[test]
fn a_change_that_went_through_leaves_nothing_for_anyone_to_come_back_for() {
    let home = home_holding(b"{\"workspaces\":{\"/w\":{\"model\":\"openai/gpt-5.3\"}}}");
    let mut store = writable(Arc::clone(&home));

    block_on(store.apply_user_patch(model_patch("openai/gpt-5.4"))).expect("a change trogonai writes");

    assert!(
        store.take_failure_cleanup().is_empty(),
        "a change that went through is not a change to recover from"
    );
}

#[test]
fn an_attempt_that_went_through_is_the_outcome_the_change_came_to() {
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE);
    let mut store = writable(Arc::clone(&home));

    let attempt = block_on(store.attempt_user_patch(model_patch("openai/gpt-5.4")));

    assert!(matches!(attempt, CommitAttempt::Answered(CommitOutcome::Committed(_))));
}

#[test]
fn an_attempt_that_stopped_mid_way_arrives_holding_what_it_left_behind() {
    let home = MemoryPrivateDir::new();
    home.put_file(
        PRIMARY_NAME,
        b"{\"workspaces\":{\"/w\":{\"model\":\"openai/gpt-5.3\"}}}".to_vec(),
        Mode::PRIVATE_FILE,
    );
    home.put_file(LOCK_NAME, Vec::new(), Mode::PRIVATE_FILE);
    home.put_isolated_dir(Profile::BACKUPS_DIR, Mode::PRIVATE_DIR);
    let mut store = writable(Arc::clone(&home));
    home.faults().fail_dir_sync();

    let attempt = block_on(store.attempt_user_patch(model_patch("openai/gpt-5.4")));

    let CommitAttempt::Failed(failure) = attempt else {
        panic!("a change nothing confirmed");
    };
    assert_eq!(failure.error, StoreError::CommitIndeterminate);
    assert_eq!(failure.cleanup.fields_removed, 1);
    assert!(store.take_failure_cleanup().is_empty());
}

fn project_mcp_mutation(workspace: &str, action: ProjectMcpAction) -> ProjectMcpMutation {
    ProjectMcpMutation::new(DurablePath::new(workspace).expect("a workspace root"), action)
        .expect("a project MCP mutation")
}

#[test]
fn project_mcp_approve_reject_and_reset_rewrite_the_saved_choices() {
    let workspace = "/tmp/workspace";
    let home = home_holding(b"{}");
    let mut store = writable(Arc::clone(&home));

    let approved = block_on(store.apply_project_mcp_mutation(project_mcp_mutation(
        workspace,
        ProjectMcpAction::Approve("docs".to_owned()),
    )))
    .expect("approve");
    let CommitOutcome::Committed(approved) = approved else {
        panic!("approve committed");
    };
    assert!(!approved.authority_reduced);

    let rejected = block_on(store.apply_project_mcp_mutation(project_mcp_mutation(
        workspace,
        ProjectMcpAction::Reject("docs".to_owned()),
    )))
    .expect("reject");
    let CommitOutcome::Committed(rejected) = rejected else {
        panic!("reject committed");
    };
    assert!(rejected.authority_reduced);
    let bytes = primary(&store);
    assert!(
        bytes
            .windows(DISABLED_SERVERS_KEY.len())
            .any(|window| window == DISABLED_SERVERS_KEY.as_bytes())
    );
    assert!(
        !bytes
            .windows(ENABLED_SERVERS_KEY.len())
            .any(|window| window == ENABLED_SERVERS_KEY.as_bytes())
    );
    assert!(!bytes.windows(b"projectMcp".len()).any(|window| window == b"projectMcp"));

    let reset = block_on(store.apply_project_mcp_mutation(project_mcp_mutation(workspace, ProjectMcpAction::Reset)))
        .expect("reset");
    let CommitOutcome::Committed(reset) = reset else {
        panic!("reset committed");
    };
    assert!(!reset.authority_reduced);
    let reset_bytes = primary(&store);
    assert!(
        !reset_bytes
            .windows(ENABLED_SERVERS_KEY.len())
            .any(|window| window == ENABLED_SERVERS_KEY.as_bytes())
    );
    assert!(
        !reset_bytes
            .windows(DISABLED_SERVERS_KEY.len())
            .any(|window| window == DISABLED_SERVERS_KEY.as_bytes())
    );
    assert!(
        !reset_bytes
            .windows(ENABLE_ALL_KEY.len())
            .any(|window| window == ENABLE_ALL_KEY.as_bytes())
    );
}

#[test]
fn an_indeterminate_project_mcp_rejection_may_still_leave_reduced_settings_on_disk() {
    let workspace = "/tmp/workspace";
    let home = MemoryPrivateDir::new();
    home.put_file(PRIMARY_NAME, b"{}".to_vec(), Mode::PRIVATE_FILE);
    home.put_file(LOCK_NAME, Vec::new(), Mode::PRIVATE_FILE);
    let mut store = writable(Arc::clone(&home));

    block_on(store.apply_project_mcp_mutation(project_mcp_mutation(
        workspace,
        ProjectMcpAction::Approve("docs".to_owned()),
    )))
    .expect("approve");
    home.faults().fail_dir_sync();

    assert_eq!(
        block_on(store.apply_project_mcp_mutation(project_mcp_mutation(
            workspace,
            ProjectMcpAction::Reject("docs".to_owned()),
        ))),
        Err(StoreError::CommitIndeterminate)
    );
    let bytes = primary(&store);
    assert!(
        bytes
            .windows(DISABLED_SERVERS_KEY.len())
            .any(|window| window == DISABLED_SERVERS_KEY.as_bytes())
    );
    assert!(
        !bytes
            .windows(ENABLED_SERVERS_KEY.len())
            .any(|window| window == ENABLED_SERVERS_KEY.as_bytes())
    );
}
