use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

fn named(name: &str) -> ManagedName {
    ManagedName::new(name).expect("a managed name")
}

fn opened(dir: &MemoryPrivateDir, name: &str) -> ManagedFile {
    let handle = block_on(dir.open_existing_child_file(&named(name).leaf()))
        .expect("a host that answers")
        .expect("a file that is there");
    block_on(ManagedFile::open(
        handle,
        named(name),
        Some(format!("/s/tool-results/{name}")),
    ))
    .expect("a file trogonai may hold")
}

#[test]
fn every_branch_lists_the_directories_it_lives_under() {
    assert_eq!(ManagedChildKind::BackgroundRecords.segments(), ["background"]);
    assert_eq!(ManagedChildKind::BackgroundLogs.segments(), ["background", "logs"]);
    assert_eq!(ManagedChildKind::CommandArtifacts.segments(), ["logs", "commands"]);
    assert_eq!(ManagedChildKind::BrowserArtifacts.segments(), ["artifacts", "browser"]);
    assert_eq!(ManagedChildKind::ToolResults.segments(), ["tool-results"]);
    assert_eq!(ManagedChildKind::SubagentControl.segments(), ["subagent"]);
    assert_eq!(ManagedChildKind::TerminalState.segments(), ["terminal", "state"]);
    assert_eq!(ManagedChildKind::TerminalProofs.segments(), ["terminal", "proofs"]);
}

#[test]
fn a_branch_that_lives_under_another_shares_the_directory_they_both_need() {
    let logs = ManagedChildKind::BackgroundLogs.segments();
    let records = ManagedChildKind::BackgroundRecords.segments();

    assert_eq!(&logs[..records.len()], records);
}

#[test]
fn every_branch_is_spelled_the_way_the_contract_spells_it() {
    let spelled: Vec<&str> = ManagedChildKind::ALL.iter().map(|k| k.label()).collect();

    assert_eq!(
        spelled,
        [
            "background_records",
            "background_logs",
            "command_artifacts",
            "browser_artifacts",
            "tool_results",
            "subagent_control",
            "terminal_state",
            "terminal_proofs",
            "client_context",
            "turn_queue",
        ]
    );
    assert_eq!(ManagedChildKind::ToolResults.to_string(), "tool_results");
}

#[test]
fn a_hold_that_may_only_read_says_so() {
    assert!(Mode::Writable.is_writable());
    assert!(!Mode::ReadOnly.is_writable());
}

#[test]
fn the_names_trogonai_writes_are_names_trogonai_takes_back() {
    for name in ["a", "record.json", "log_1", "a-b.c", "0"] {
        assert_eq!(named(name).as_str(), name);
    }
}

#[test]
fn a_name_holding_a_byte_trogonai_never_writes_is_not_a_managed_name() {
    for name in ["a b", "a/b", "a\\b", "a:b", "café", "a\0b", "a\nb"] {
        assert_eq!(
            ManagedName::new(name),
            Err(ChildStoreError::InvalidName(name.to_owned())),
            "{name}"
        );
    }
}

#[test]
fn a_name_that_names_a_place_in_the_tree_rather_than_an_entry_is_refused() {
    for name in ["", ".", ".."] {
        assert_eq!(
            ManagedName::new(name),
            Err(ChildStoreError::InvalidName(name.to_owned())),
            "{name}"
        );
    }
}

#[test]
fn a_name_longer_than_a_filesystem_takes_is_refused() {
    assert!(ManagedName::new("a".repeat(MAX_NAME_BYTES)).is_ok());
    assert!(ManagedName::new("a".repeat(MAX_NAME_BYTES + 1)).is_err());
}

#[test]
fn a_managed_name_is_a_name_the_host_will_take() {
    assert_eq!(named("record.json").leaf().as_str(), "record.json");
}

#[test]
fn what_was_written_beside_a_session_reads_back_byte_for_byte() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("out.txt", b"hello".to_vec(), FileMode::PRIVATE_FILE);
    let mut file = opened(&dir, "out.txt");

    block_on(file.write_all(b" there")).expect("a write that lands");
    block_on(file.sync()).expect("a sync that lands");

    assert_eq!(dir.read("out.txt"), Some(b"hello there".to_vec()));
    assert_eq!(block_on(file.read_to_end(64)), Ok(b"hello there".to_vec()));
}

#[test]
fn a_reader_asking_for_no_bytes_is_not_a_read_at_all() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("out.txt", b"hello".to_vec(), FileMode::PRIVATE_FILE);
    let file = opened(&dir, "out.txt");

    assert_eq!(block_on(file.read_range(4096, 0)), Ok(Vec::new()));
}

#[test]
fn a_range_that_runs_past_the_end_is_what_was_there() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("out.txt", b"hello".to_vec(), FileMode::PRIVATE_FILE);
    let file = opened(&dir, "out.txt");

    assert_eq!(block_on(file.read_range(3, 64)), Ok(b"lo".to_vec()));
    assert_eq!(block_on(file.read_range(64, 8)), Ok(Vec::new()));
}

#[test]
fn a_managed_file_is_known_by_the_two_names_a_caller_needs() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("out.txt", Vec::new(), FileMode::PRIVATE_FILE);
    let file = opened(&dir, "out.txt");

    assert_eq!(file.relative_name().as_str(), "out.txt");
    assert_eq!(file.display_path(), Some("/s/tool-results/out.txt"));
}

#[test]
fn a_managed_file_says_how_much_it_holds_and_when_it_last_changed() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("out.txt", b"hello".to_vec(), FileMode::PRIVATE_FILE);
    let file = opened(&dir, "out.txt");

    let stat = block_on(file.stat()).expect("a file that is still trogonai's");

    assert_eq!(stat.size, 5);
    assert_eq!(
        stat.modified_at_ns,
        block_on(file.file.stat()).expect("a host that answers").modified_ns
    );
}

#[test]
fn a_file_a_second_name_also_reaches_is_not_this_sessions_alone() {
    let dir = MemoryPrivateDir::new();
    dir.put_linked_file("out.txt", b"hello".to_vec(), FileMode::PRIVATE_FILE, 2);
    let file = opened(&dir, "out.txt");

    assert_eq!(block_on(file.stat()), Err(ChildStoreError::PathUnsafe));
}

#[test]
fn a_file_anybody_could_read_is_not_private_state() {
    let dir = MemoryPrivateDir::new();
    dir.put_file("out.txt", b"hello".to_vec(), FileMode::new(0o644));
    let file = opened(&dir, "out.txt");

    assert_eq!(block_on(file.stat()), Err(ChildStoreError::PermissionsUnsupported));
}

#[test]
fn what_the_host_refuses_for_is_what_the_store_refuses_for() {
    assert_eq!(
        ChildStoreError::from(HostFailureError::Symlink),
        ChildStoreError::PathUnsafe
    );
    assert_eq!(
        ChildStoreError::from(HostFailureError::WrongKind),
        ChildStoreError::PathUnsafe
    );
    assert_eq!(
        ChildStoreError::from(HostFailureError::PermissionsUnsupported),
        ChildStoreError::PermissionsUnsupported
    );
    assert_eq!(
        ChildStoreError::from(HostFailureError::NotFound),
        ChildStoreError::NotFound
    );
    assert_eq!(
        ChildStoreError::from(HostFailureError::AlreadyExists),
        ChildStoreError::AlreadyExists
    );
    assert_eq!(
        ChildStoreError::from(HostFailureError::TooLarge),
        ChildStoreError::Host(HostFailureError::TooLarge)
    );
}

#[test]
fn every_refusal_is_spelled_the_way_the_contract_spells_it() {
    assert_eq!(
        ChildStoreError::InvalidName(String::new()).name(),
        "InvalidManagedChildName"
    );
    assert_eq!(ChildStoreError::PathUnsafe.name(), "SessionPathUnsafe");
    assert_eq!(
        ChildStoreError::PermissionsUnsupported.name(),
        "PrivateStatePermissionsUnsupported"
    );
    assert_eq!(ChildStoreError::ReadOnly.name(), "SessionChildReadOnly");
    assert_eq!(
        ChildStoreError::Host(HostFailureError::TooLarge).name(),
        "SessionChildStoreFailed"
    );
}

fn holding(root: &Arc<MemoryPrivateDir>, mode: Mode) -> SessionChildCapability {
    block_on(SessionChildCapability::init(
        Arc::clone(root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        mode,
    ))
    .expect("a session directory trogonai may hold")
}

fn writing() -> (Arc<MemoryPrivateDir>, SessionChildCapability) {
    let root = MemoryPrivateDir::new();
    let capability = holding(&root, Mode::Writable);
    (root, capability)
}

#[test]
fn a_branch_nothing_ever_wrote_holds_nothing() {
    let (root, mut capability) = writing();

    let entries = block_on(capability.iterate(ManagedChildKind::ToolResults));

    assert_eq!(entries, Ok(Vec::new()));
    assert_eq!(root.names(), Vec::<String>::new());
}

#[test]
fn a_branch_is_made_the_first_time_something_is_filed_in_it() {
    let (root, mut capability) = writing();

    block_on(capability.create_exclusive_file(ManagedChildKind::ToolResults, &named("a.txt")))
        .expect("a file trogonai may file");

    assert_eq!(root.names(), vec!["tool-results".to_owned()]);
    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::ToolResults)),
        Ok(vec![named("a.txt")])
    );
}

#[test]
fn a_branch_that_lives_under_another_is_opened_through_it() {
    let root = MemoryPrivateDir::new();
    let background = root.put_dir("background", FileMode::PRIVATE_DIR);
    let logs = background.put_dir("logs", FileMode::PRIVATE_DIR);
    let mut capability = holding(&root, Mode::Writable);

    block_on(capability.create_exclusive_file(ManagedChildKind::BackgroundLogs, &named("p.log")))
        .expect("a file trogonai may file");

    assert_eq!(root.names(), vec!["background".to_owned()]);
    assert_eq!(logs.names(), vec!["p.log".to_owned()]);
}

#[test]
fn a_hold_that_may_only_read_makes_no_branch_and_files_nothing() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root, Mode::ReadOnly);

    assert_eq!(
        block_on(capability.create_exclusive_file(ManagedChildKind::ToolResults, &named("a"))).err(),
        Some(ChildStoreError::ReadOnly)
    );
    assert_eq!(root.names(), Vec::<String>::new());
}

#[test]
fn an_entry_already_filed_is_never_written_over() {
    let (_root, mut capability) = writing();
    block_on(capability.create_exclusive_file(ManagedChildKind::ToolResults, &named("a.txt")))
        .expect("a file trogonai may file");

    assert_eq!(
        block_on(capability.create_exclusive_file(ManagedChildKind::ToolResults, &named("a.txt"))).err(),
        Some(ChildStoreError::AlreadyExists)
    );
}

#[test]
fn what_was_put_under_a_name_reads_back_under_it() {
    let (_root, mut capability) = writing();

    let entry = block_on(capability.atomic_replace(ManagedChildKind::SubagentControl, &named("brief.json"), b"{}"))
        .expect("a write that lands");

    assert_eq!(entry.relative_name, named("brief.json"));
    assert_eq!(
        entry.display_path.as_deref(),
        Some("/home/p/.trogonai-agent/sessions/s1/subagent/brief.json")
    );
    let file = block_on(capability.open_file_read_only(ManagedChildKind::SubagentControl, &named("brief.json")))
        .expect("a file that is there");
    assert_eq!(block_on(file.read_to_end(64)), Ok(b"{}".to_vec()));
}

#[test]
fn a_branch_says_how_much_an_entry_holds() {
    let (_root, mut capability) = writing();
    block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &named("a.txt"), b"hello"))
        .expect("a write that lands");

    let stat = block_on(capability.stat(ManagedChildKind::ToolResults, &named("a.txt"))).expect("a file that is there");

    assert_eq!(stat.size, 5);
    assert!(stat.modified_at_ns > 0, "nothing stamped the write");
}

#[test]
fn the_logs_a_branch_keeps_under_it_are_not_records_of_its_own() {
    let (_root, mut capability) = writing();
    block_on(capability.atomic_replace(ManagedChildKind::BackgroundRecords, &named("p.json"), b"{}"))
        .expect("a write that lands");
    block_on(capability.create_exclusive_file(ManagedChildKind::BackgroundLogs, &named("p.log")))
        .expect("a file trogonai may file");

    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::BackgroundRecords)),
        Ok(vec![named("p.json")])
    );
}

#[test]
fn a_hold_good_for_one_branch_reaches_no_other() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init_subagent_control(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/s",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold");

    assert_eq!(capability.allowed_kind(), Some(ManagedChildKind::SubagentControl));
    block_on(capability.atomic_replace(ManagedChildKind::SubagentControl, &named("brief.json"), b"{}"))
        .expect("a write that lands");
    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::ToolResults)),
        Err(ChildStoreError::OutsideCapability(ManagedChildKind::SubagentControl))
    );
}

#[test]
fn a_terminal_hold_does_not_reach_the_proofs_beside_it() {
    let root = MemoryPrivateDir::new();
    let mut state = block_on(SessionChildCapability::init_terminal_state(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/s",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold");
    let mut proofs = block_on(SessionChildCapability::init_terminal_proofs(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/s",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold");

    assert_eq!(
        block_on(state.iterate(ManagedChildKind::TerminalProofs)),
        Err(ChildStoreError::OutsideCapability(ManagedChildKind::TerminalState))
    );
    assert_eq!(
        block_on(proofs.iterate(ManagedChildKind::TerminalState)),
        Err(ChildStoreError::OutsideCapability(ManagedChildKind::TerminalProofs))
    );
}

#[test]
fn an_entry_refiled_under_another_name_is_only_there_under_the_new_one() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("tool-results", FileMode::PRIVATE_DIR);
    let mut capability = holding(&root, Mode::Writable);
    block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &named("a.txt"), b"hello"))
        .expect("a write that lands");

    block_on(capability.rename(ManagedChildKind::ToolResults, &named("a.txt"), &named("b.txt")))
        .expect("a rename that lands");

    assert_eq!(branch.names(), vec!["b.txt".to_owned()]);
    assert!(
        capability
            .indeterminate_entry_name(ManagedChildKind::ToolResults)
            .is_none()
    );
}

#[test]
fn refiling_onto_a_name_already_taken_leaves_both_where_they_are() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("tool-results", FileMode::PRIVATE_DIR);
    let mut capability = holding(&root, Mode::Writable);
    for name in ["a.txt", "b.txt"] {
        block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &named(name), b"hello"))
            .expect("a write that lands");
    }

    assert_eq!(
        block_on(capability.rename(ManagedChildKind::ToolResults, &named("a.txt"), &named("b.txt"),)),
        Err(ChildStoreError::AlreadyExists)
    );
    let mut names = branch.names();
    names.sort();
    assert_eq!(names, vec!["a.txt".to_owned(), "b.txt".to_owned()]);
}

#[test]
fn an_entry_that_is_not_there_is_neither_refiled_nor_unfiled() {
    let (_root, mut capability) = writing();
    block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &named("a.txt"), b"x"))
        .expect("a write that lands");

    assert_eq!(
        block_on(capability.delete(ManagedChildKind::ToolResults, &named("gone.txt"))),
        Err(ChildStoreError::NotFound)
    );
    assert_eq!(
        block_on(capability.rename(ManagedChildKind::ToolResults, &named("gone.txt"), &named("b.txt"),)),
        Err(ChildStoreError::NotFound)
    );
}

#[test]
fn what_was_unfiled_is_gone_from_the_branch() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("tool-results", FileMode::PRIVATE_DIR);
    let mut capability = holding(&root, Mode::Writable);
    block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &named("a.txt"), b"x"))
        .expect("a write that lands");

    block_on(capability.delete(ManagedChildKind::ToolResults, &named("a.txt"))).expect("an entry trogonai may unfile");

    assert_eq!(branch.names(), Vec::<String>::new());
}

#[test]
fn a_file_cut_back_holds_only_what_is_left() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("tool-results", FileMode::PRIVATE_DIR);
    let mut capability = holding(&root, Mode::Writable);
    block_on(capability.atomic_replace(ManagedChildKind::ToolResults, &named("a.txt"), b"hello there"))
        .expect("a write that lands");

    block_on(capability.truncate(ManagedChildKind::ToolResults, &named("a.txt"), 5))
        .expect("a file trogonai may cut back");

    assert_eq!(branch.read("a.txt"), Some(b"hello".to_vec()));
}

#[test]
fn a_branch_that_is_not_there_has_nothing_to_cut_back_or_unfile() {
    let (_root, mut capability) = writing();

    assert_eq!(
        block_on(capability.truncate(ManagedChildKind::ToolResults, &named("a.txt"), 0)),
        Err(ChildStoreError::NotFound)
    );
    assert_eq!(
        block_on(capability.delete(ManagedChildKind::ToolResults, &named("a.txt"))),
        Err(ChildStoreError::NotFound)
    );
}

#[test]
fn where_a_branch_is_is_what_a_report_prints() {
    let (_root, capability) = writing();

    assert_eq!(
        capability.display_route_path(ManagedChildKind::CommandArtifacts),
        "/home/p/.trogonai-agent/sessions/s1/logs/commands"
    );
    assert_eq!(
        capability.display_path(ManagedChildKind::BrowserArtifacts, &named("shot.png")),
        "/home/p/.trogonai-agent/sessions/s1/artifacts/browser/shot.png"
    );
}

#[test]
fn a_session_directory_anybody_could_enter_is_not_one_trogonai_keeps_state_in() {
    let root = MemoryPrivateDir::with_mode(FileMode::new(0o755));

    assert_eq!(
        block_on(SessionChildCapability::init(
            root as Arc<dyn PrivateDirHandle>,
            "/s",
            Mode::ReadOnly,
        ))
        .err(),
        Some(ChildStoreError::PermissionsUnsupported)
    );
}

#[test]
fn something_filed_in_a_branch_that_trogonai_did_not_file_stops_the_walk() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("tool-results", FileMode::PRIVATE_DIR);
    branch.put_file("not a name", b"x".to_vec(), FileMode::PRIVATE_FILE);
    let mut capability = holding(&root, Mode::Writable);

    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::ToolResults)),
        Err(ChildStoreError::InvalidName("not a name".to_owned()))
    );
}

#[test]
fn a_branch_anybody_could_enter_is_not_one_trogonai_reads_from() {
    let root = MemoryPrivateDir::new();
    root.put_dir("tool-results", FileMode::new(0o755));
    let mut capability = holding(&root, Mode::ReadOnly);

    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::ToolResults)),
        Err(ChildStoreError::PermissionsUnsupported)
    );
}

#[test]
fn a_lock_on_a_managed_child_is_given_back_when_it_is_let_go() {
    let (_root, mut capability) = writing();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();

    let lock = block_on(capability.acquire_timed_advisory_lock(
        ManagedChildKind::SubagentControl,
        &named("brief.lock"),
        Duration::from_millis(50),
        &clock,
        &timer,
        &cancel,
    ))
    .expect("a lock nobody else holds");
    drop(lock);

    block_on(capability.acquire_timed_advisory_lock(
        ManagedChildKind::SubagentControl,
        &named("brief.lock"),
        Duration::from_millis(50),
        &clock,
        &timer,
        &cancel,
    ))
    .expect("a lock that was let go");
}

#[test]
fn a_lock_somebody_else_still_holds_when_the_wait_runs_out_is_refused() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("subagent", FileMode::PRIVATE_DIR);
    branch.put_file("brief.lock", Vec::new(), FileMode::PRIVATE_FILE);
    branch.hold_lock("brief.lock");
    let mut capability = holding(&root, Mode::Writable);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());

    assert_eq!(
        block_on(capability.acquire_timed_advisory_lock(
            ManagedChildKind::SubagentControl,
            &named("brief.lock"),
            Duration::from_millis(50),
            &clock,
            &timer,
            &CancelToken::new(),
        ))
        .err(),
        Some(ChildStoreError::LockBusy)
    );
}

#[test]
fn a_host_that_cannot_promise_a_caller_is_alone_says_so() {
    let (root, mut capability) = writing();
    root.faults().refuse_locks();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());

    assert_eq!(
        block_on(capability.acquire_timed_advisory_lock(
            ManagedChildKind::SubagentControl,
            &named("brief.lock"),
            Duration::from_millis(50),
            &clock,
            &timer,
            &CancelToken::new(),
        ))
        .err(),
        Some(ChildStoreError::LockUnsupported)
    );
}

#[test]
fn a_hold_that_may_only_read_takes_no_lock() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root, Mode::ReadOnly);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());

    assert_eq!(
        block_on(capability.acquire_timed_advisory_lock(
            ManagedChildKind::SubagentControl,
            &named("brief.lock"),
            Duration::from_millis(50),
            &clock,
            &timer,
            &CancelToken::new(),
        ))
        .err(),
        Some(ChildStoreError::ReadOnly)
    );
    assert_eq!(root.names(), Vec::<String>::new());
}

#[test]
fn a_wait_the_caller_called_off_is_not_a_lock() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("subagent", FileMode::PRIVATE_DIR);
    branch.put_file("brief.lock", Vec::new(), FileMode::PRIVATE_FILE);
    branch.hold_lock("brief.lock");
    let mut capability = holding(&root, Mode::Writable);
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    cancel.cancel();

    assert_eq!(
        block_on(capability.acquire_timed_advisory_lock(
            ManagedChildKind::SubagentControl,
            &named("brief.lock"),
            Duration::from_millis(50),
            &clock,
            &timer,
            &cancel,
        ))
        .err(),
        Some(ChildStoreError::LockCancelled)
    );
}

fn legacy_direct(root: &Arc<MemoryPrivateDir>, kind: ManagedChildKind, mode: Mode) -> SessionChildCapability {
    block_on(SessionChildCapability::init_legacy_route(
        Arc::clone(root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/tool-results",
        kind,
        mode,
    ))
    .expect("a directory trogonai may hold")
}

#[test]
fn a_branch_an_older_trogonai_kept_on_its_own_is_the_directory_it_was_opened_on() {
    let root = MemoryPrivateDir::new();
    let mut capability = legacy_direct(&root, ManagedChildKind::ToolResults, Mode::Writable);

    block_on(capability.create_exclusive_file(ManagedChildKind::ToolResults, &named("a.txt")))
        .expect("a file trogonai may file");

    assert_eq!(root.names(), vec!["a.txt".to_owned()]);
    assert_eq!(
        capability.display_route_path(ManagedChildKind::ToolResults),
        "/home/p/.trogonai-agent/tool-results"
    );
}

#[test]
fn a_hold_on_one_branch_an_older_trogonai_kept_reaches_no_other() {
    let root = MemoryPrivateDir::new();
    let mut capability = legacy_direct(&root, ManagedChildKind::ToolResults, Mode::Writable);

    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::SubagentControl)),
        Err(ChildStoreError::OutsideCapability(ManagedChildKind::ToolResults))
    );
}

#[test]
fn background_records_an_older_trogonai_kept_are_the_directory_and_the_logs_sit_under_it() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init_legacy_background_routes(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/background",
        Mode::Writable,
    ))
    .expect("a directory trogonai may hold");

    block_on(capability.create_exclusive_file(ManagedChildKind::BackgroundRecords, &named("r.json")))
        .expect("a record trogonai may file");
    block_on(capability.create_exclusive_file(ManagedChildKind::BackgroundLogs, &named("p.log")))
        .expect("a log trogonai may file");

    let mut names = root.names();
    names.sort();
    assert_eq!(names, vec!["logs".to_owned(), "r.json".to_owned()]);
    assert_eq!(
        capability.display_route_path(ManagedChildKind::BackgroundLogs),
        "/home/p/.trogonai-agent/background/logs"
    );
    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::ToolResults)),
        Err(ChildStoreError::OutsideLegacyRoot)
    );
}

#[test]
fn logs_an_older_trogonai_never_wrote_read_as_a_branch_that_is_not_there() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init_legacy_background_routes(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/background",
        Mode::ReadOnly,
    ))
    .expect("a directory trogonai may hold");

    assert_eq!(
        block_on(capability.iterate(ManagedChildKind::BackgroundLogs)),
        Ok(Vec::new())
    );
    assert_eq!(root.names(), Vec::<String>::new());
}

#[test]
fn the_file_handed_out_is_the_file_that_was_written_to() {
    let (_root, mut capability) = writing();
    let mut file = block_on(capability.create_exclusive_file(ManagedChildKind::ToolResults, &named("a.txt")))
        .expect("a file trogonai may file");

    block_on(file.write_all(b"hello")).expect("a host that writes");

    assert_eq!(block_on(file.handle().stat()).map(|stat| stat.size), Ok(5));
}
