use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

thread_local! {
    pub(super) static FULL_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn full_parses_during<T>(work: impl FnOnce() -> T) -> (T, usize) {
    FULL_PARSES.with(|count| count.set(0));
    let result = work();
    (result, FULL_PARSES.with(std::cell::Cell::get))
}

#[test]
fn other_workspaces_lines_are_not_fully_parsed() {
    let mut records = Vec::new();
    for index in 0..50 {
        records.push(record(index, OTHER, "elsewhere"));
    }
    records.push(record(100, ROOT, "mine"));
    let contents = file(&records);

    let (recent, parses) = full_parses_during(|| recent_for_workspace(&contents, ROOT, 10));

    assert_eq!(texts(&recent), vec!["mine"]);
    assert_eq!(parses, 1);
}

#[test]
fn the_workspace_prefilter_leaves_unusual_lines_to_the_full_parse() {
    let mut contents = Vec::new();
    contents.extend(record(1, ROOT, "plain").to_line().into_bytes());
    contents.extend(
        b"{\"schema_version\":1,\"timestamp_ms\":2,\"workspace_root\":\"\\/work\\/repo\",\"text\":\"escaped\"}\n",
    );
    contents.extend(
        b"{\"schema_version\":1, \"timestamp_ms\":3, \"workspace_root\" : \"/work/repo\", \"text\":\"spaced\"}\n",
    );
    contents.extend(
            b"{\"schema_version\":1,\"timestamp_ms\":4,\"workspace_root\":\"/work/other\",\"workspace_root\":\"/work/repo\",\"text\":\"duplicate\"}\n",
        );
    contents.extend(record(5, "/work/repo/sub", "child").to_line().into_bytes());
    contents.extend(record(6, "/work/rep", "prefix").to_line().into_bytes());
    contents.extend(
        record(7, OTHER, "\"workspace_root\":\"/work/repo\"")
            .to_line()
            .into_bytes(),
    );
    contents.extend(b"{\"schema_version\":1,\"workspace_root\":\"/work/repo\n");

    let recent = recent_for_workspace(&contents, ROOT, 10);

    assert_eq!(texts(&recent), vec!["plain", "escaped", "spaced", "duplicate"]);
}

const ROOT: &str = "/work/repo";
const OTHER: &str = "/work/other";

fn record(millis: i64, root: &str, text: &str) -> PromptHistoryRecord {
    PromptHistoryRecord {
        timestamp: UnixMillis::new(millis),
        workspace_root: root.to_owned(),
        text: DurableBytes::from(text),
    }
}

fn file(records: &[PromptHistoryRecord]) -> Vec<u8> {
    records
        .iter()
        .map(PromptHistoryRecord::to_line)
        .collect::<String>()
        .into_bytes()
}

fn texts(entries: &[DurableBytes]) -> Vec<&str> {
    entries.iter().map(|entry| entry.as_str().expect("text")).collect()
}

#[test]
fn a_record_comes_back_saying_what_it_was_written_saying() {
    let written = record(1_700_000_000_000, ROOT, "ship it");
    assert_eq!(
        written.to_line(),
        "{\"schema_version\":1,\"timestamp_ms\":1700000000000,\
             \"workspace_root\":\"/work/repo\",\"text\":\"ship it\"}\n"
    );
    assert_eq!(
        PromptHistoryRecord::from_line(written.to_line().trim_end()),
        Ok(written)
    );
}

#[test]
fn a_prompt_that_is_not_text_survives_being_remembered() {
    let written = PromptHistoryRecord {
        text: DurableBytes::new(vec![0xff, 0xfe]),
        ..record(1, ROOT, "")
    };
    let line = written.to_line();
    assert!(line.contains(r#""text":{"encoding":"base64","data":"//4="}"#));
    assert_eq!(PromptHistoryRecord::from_line(line.trim_end()), Ok(written));
}

#[test]
fn a_line_that_is_not_a_record_this_trogonai_stores_is_not_read_as_one() {
    for line in [
        "",
        "not json",
        r#"{"schema_version":2,"timestamp_ms":1,"workspace_root":"/w","text":"a"}"#,
        r#"{"schema_version":1,"timestamp_ms":1,"workspace_root":"/w"}"#,
        r#"{"schema_version":1,"timestamp_ms":1,"workspace_root":"/w","text":"a","x":1}"#,
        r#"{"schema_version":1,"timestamp_ms":"1","workspace_root":"/w","text":"a"}"#,
        r#"{"schema_version":1,"timestamp_ms":1,"workspace_root":"w","text":"a"}"#,
        r#"{"schema_version":1,"timestamp_ms":1,"workspace_root":7,"text":"a"}"#,
        r#"{"schema_version":1,"timestamp_ms":1,"workspace_root":"/w","text":7}"#,
    ] {
        assert_eq!(
            PromptHistoryRecord::from_line(line),
            Err(SessionFormatError::Malformed),
            "{line}"
        );
    }
}

#[test]
fn prompts_read_back_oldest_first_and_only_this_workspaces() {
    let contents = file(&[
        record(1, ROOT, "first"),
        record(2, OTHER, "theirs"),
        record(3, ROOT, "second"),
        record(4, ROOT, "third"),
    ]);
    assert_eq!(
        texts(&recent_for_workspace(&contents, ROOT, 10)),
        ["first", "second", "third"]
    );
    assert_eq!(texts(&recent_for_workspace(&contents, OTHER, 10)), ["theirs"]);
}

#[test]
fn asking_for_fewer_prompts_asks_for_the_newest_of_them() {
    let contents = file(&[
        record(1, ROOT, "first"),
        record(2, ROOT, "second"),
        record(3, ROOT, "third"),
    ]);
    assert_eq!(texts(&recent_for_workspace(&contents, ROOT, 2)), ["second", "third"]);
    assert!(recent_for_workspace(&contents, ROOT, 0).is_empty());
    assert!(recent_for_workspace(b"", ROOT, 5).is_empty());
}

#[test]
fn a_prompt_nobody_finished_writing_is_not_read_as_a_prompt() {
    let mut contents = file(&[record(1, ROOT, "first")]);
    contents.extend_from_slice(&file(&[record(2, ROOT, "half")])[..20]);
    assert_eq!(texts(&recent_for_workspace(&contents, ROOT, 10)), ["first"]);
}

#[test]
fn a_line_nothing_can_read_costs_only_that_line() {
    let mut contents = file(&[record(1, ROOT, "first")]);
    contents.extend_from_slice(b"{not json}\n\n");
    contents.extend_from_slice(&[0xff, b'\n']);
    contents.extend_from_slice(&file(&[record(2, ROOT, "second")]));
    assert_eq!(texts(&recent_for_workspace(&contents, ROOT, 10)), ["first", "second"]);
}

#[test]
fn a_record_larger_than_one_may_be_is_passed_over() {
    let huge = record(1, ROOT, &"x".repeat(MAX_RECORD_BYTES));
    let mut contents = file(&[huge]);
    contents.extend_from_slice(&file(&[record(2, ROOT, "small")]));
    assert_eq!(texts(&recent_for_workspace(&contents, ROOT, 10)), ["small"]);
}

#[test]
fn the_same_prompt_twice_running_is_remembered_once() {
    let contents = file(&[record(1, ROOT, "first"), record(2, ROOT, "second")]);
    assert!(is_duplicate_of_latest(&contents, ROOT, &DurableBytes::from("second")));
    assert!(!is_duplicate_of_latest(&contents, ROOT, &DurableBytes::from("first")));
    assert!(!is_duplicate_of_latest(&contents, OTHER, &DurableBytes::from("second")));
    assert!(!is_duplicate_of_latest(b"", ROOT, &DurableBytes::from("second")));
}

#[test]
fn a_rewrite_keeps_the_newest_records_and_drops_what_cannot_be_read() {
    let mut contents = file(&[record(1, ROOT, "first")]);
    contents.extend_from_slice(b"{not json}\n");
    contents.extend_from_slice(&file(&[record(2, OTHER, "theirs")]));
    let rewritten = compacted(&contents);
    assert_eq!(
        rewritten,
        String::from_utf8(file(&[record(1, ROOT, "first"), record(2, OTHER, "theirs")])).expect("text")
    );
}

#[test]
fn a_rewrite_stops_at_the_number_of_records_it_keeps() {
    let records: Vec<_> = (0..COMPACTION_RECORD_LIMIT + 5)
        .map(|index| {
            record(
                i64::try_from(index).expect("a small index"),
                ROOT,
                &format!("prompt {index}"),
            )
        })
        .collect();
    let rewritten = compacted(&file(&records));
    let kept = recent_for_workspace(rewritten.as_bytes(), ROOT, usize::MAX);
    assert_eq!(kept.len(), COMPACTION_RECORD_LIMIT);
    assert_eq!(kept.first().and_then(DurableBytes::as_str), Some("prompt 5"));
}

#[test]
fn a_rewrite_stops_at_the_bytes_it_keeps() {
    let each = "x".repeat(4096);
    let records: Vec<_> = (0..400).map(|index| record(i64::from(index), ROOT, &each)).collect();
    let rewritten = compacted(&file(&records));
    assert!(rewritten.len() <= COMPACTION_BYTE_LIMIT);
    assert!(!rewritten.is_empty());
}

#[test]
fn clearing_one_project_leaves_every_other_project_alone() {
    let mut contents = file(&[
        record(1, ROOT, "mine"),
        record(2, OTHER, "theirs"),
        record(3, ROOT, "mine again"),
    ]);
    contents.extend_from_slice(b"{not json}\n");
    assert_eq!(
        without_workspace(&contents, ROOT),
        String::from_utf8(file(&[record(2, OTHER, "theirs")])).expect("text")
    );
    assert_eq!(without_workspace(&contents, "/work/nobody").len(), {
        String::from_utf8(file(&[
            record(1, ROOT, "mine"),
            record(2, OTHER, "theirs"),
            record(3, ROOT, "mine again"),
        ]))
        .expect("text")
        .len()
    });
}

fn home_dir() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn store_of(home: &PrivateStore) -> PromptHistoryStore {
    block_on(PromptHistoryStore::open(home, "/home/history.jsonl")).expect("a home trogonai can look in")
}

fn moment() -> (FixedClock, FixedTimer) {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    (clock, timer)
}

fn remember(
    store: &mut PromptHistoryStore,
    millis: i64,
    root: &str,
    text: &str,
) -> Result<AppendOutcome, PromptHistoryError> {
    let (clock, timer) = moment();
    block_on(store.append(
        UnixMillis::new(millis),
        root,
        &DurableBytes::from(text),
        &clock,
        &timer,
        &CancelToken::new(),
    ))
}

fn forget(store: &mut PromptHistoryStore, root: &str) -> Result<(), PromptHistoryError> {
    let (clock, timer) = moment();
    block_on(store.clear_workspace(root, &clock, &timer, &CancelToken::new()))
}

fn stored(store: &mut PromptHistoryStore, root: &str, limit: usize) -> Vec<String> {
    block_on(store.recent(root, limit))
        .expect("a history trogonai can read")
        .iter()
        .map(|text| String::from_utf8(text.as_bytes().to_vec()).expect("prompts trogonai wrote"))
        .collect()
}

fn with_history(bytes: impl Into<Vec<u8>>) -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let (dir, home) = home_dir();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(Profile::PROMPT_HISTORY_FILE, bytes, Mode::PRIVATE_FILE);
    // The lock is left standing as an earlier writer would have left it, so
    // a test that refuses a directory sync refuses only the one it means to.
    profile.put_file(HISTORY_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    (profile, home)
}

#[test]
fn the_first_prompt_a_home_remembers_brings_the_history_into_being() {
    let (dir, home) = home_dir();
    let mut store = store_of(&home);

    assert_eq!(remember(&mut store, 1, ROOT, "hello"), Ok(AppendOutcome::Appended));

    let profile = block_on(home.handle().open_child_dir(&profile_name()))
        .expect("a directory trogonai made")
        .expect("the profile directory is there");
    let written = block_on(profile.open_child_file(&history_name()))
        .expect("a file trogonai made")
        .expect("the history is there");
    let bytes = block_on(written.read_all(MAX_RECORD_BYTES)).expect("a history trogonai wrote");
    assert_eq!(
        String::from_utf8(bytes).expect("a history trogonai wrote"),
        record(1, ROOT, "hello").to_line()
    );
    assert_eq!(
        block_on(written.stat()).expect("a file trogonai made").mode.bits(),
        Mode::PRIVATE_FILE.bits(),
        "the history is nobody else's to read"
    );
    drop(dir);
}

#[test]
fn the_same_prompt_typed_twice_in_a_row_is_remembered_once() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);

    assert_eq!(remember(&mut store, 1, ROOT, "ls"), Ok(AppendOutcome::Appended));
    assert_eq!(remember(&mut store, 2, ROOT, "ls"), Ok(AppendOutcome::Duplicate));

    assert_eq!(stored(&mut store, ROOT, 10), vec!["ls".to_owned()]);
}

#[test]
fn the_same_prompt_typed_again_later_is_remembered_again() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);

    remember(&mut store, 1, ROOT, "ls").expect("a history trogonai can write");
    remember(&mut store, 2, ROOT, "build").expect("a history trogonai can write");
    assert_eq!(remember(&mut store, 3, ROOT, "ls"), Ok(AppendOutcome::Appended));

    assert_eq!(stored(&mut store, ROOT, 10), vec!["ls", "build", "ls"]);
}

#[test]
fn a_prompt_typed_in_another_workspace_is_not_read_back_here() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);

    remember(&mut store, 1, OTHER, "theirs").expect("a history trogonai can write");
    remember(&mut store, 2, ROOT, "mine").expect("a history trogonai can write");

    assert_eq!(stored(&mut store, ROOT, 10), vec!["mine".to_owned()]);
    assert_eq!(stored(&mut store, OTHER, 10), vec!["theirs".to_owned()]);
}

#[test]
fn only_the_newest_prompts_asked_for_come_back_and_they_come_back_oldest_first() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);
    for (index, text) in ["one", "two", "three", "four"].iter().enumerate() {
        remember(&mut store, index as i64, ROOT, text).expect("a history trogonai can write");
    }

    assert_eq!(stored(&mut store, ROOT, 2), vec!["three", "four"]);
}

#[test]
fn the_newest_prompts_are_found_without_reading_the_whole_history() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);
    for index in 0..20 {
        remember(&mut store, index, ROOT, &format!("prompt {index}")).expect("a history trogonai can write");
    }
    store.set_scan_block_bytes(7);

    assert_eq!(stored(&mut store, ROOT, 2), vec!["prompt 18", "prompt 19"]);
    assert_eq!(stored(&mut store, ROOT, 20).len(), 20);
}

#[test]
fn a_record_left_half_written_is_taken_off_before_the_next_one_goes_on() {
    let mut contents = record(1, ROOT, "finished").to_line().into_bytes();
    contents.extend_from_slice(b"{\"schema_version\":1,\"timestamp");
    let (profile, home) = with_history(contents);
    let mut store = store_of(&home);

    assert_eq!(remember(&mut store, 2, ROOT, "next"), Ok(AppendOutcome::Appended));

    let written = profile
        .read(Profile::PROMPT_HISTORY_FILE)
        .expect("the history is there");
    assert_eq!(
        String::from_utf8(written).expect("a history trogonai wrote"),
        format!(
            "{}{}",
            record(1, ROOT, "finished").to_line(),
            record(2, ROOT, "next").to_line()
        )
    );
}

#[test]
fn a_history_that_is_nothing_but_a_half_written_record_starts_over() {
    let (profile, home) = with_history(b"{\"schema_version\":1,\"time".to_vec());
    let mut store = store_of(&home);

    remember(&mut store, 2, ROOT, "next").expect("a history trogonai can write");

    let written = profile
        .read(Profile::PROMPT_HISTORY_FILE)
        .expect("the history is there");
    assert_eq!(
        String::from_utf8(written).expect("a history trogonai wrote"),
        record(2, ROOT, "next").to_line()
    );
}

#[test]
fn a_half_written_record_is_not_read_back_as_a_prompt() {
    let mut contents = record(1, ROOT, "finished").to_line().into_bytes();
    contents.extend_from_slice(&record(2, ROOT, "started").to_line().into_bytes()[..20]);
    let (_profile, home) = with_history(contents);
    let mut store = store_of(&home);

    assert_eq!(stored(&mut store, ROOT, 10), vec!["finished".to_owned()]);
}

#[test]
fn a_prompt_too_large_to_store_is_not_stored_and_nothing_else_changes() {
    let (dir, home) = home_dir();
    let mut store = store_of(&home);

    let outcome = remember(&mut store, 1, ROOT, &"x".repeat(MAX_RECORD_BYTES + 1));

    assert_eq!(outcome, Ok(AppendOutcome::RecordTooLarge));
    assert!(
        dir.names().is_empty(),
        "a prompt that cannot be stored does not bring a profile into being"
    );
}

#[test]
fn a_workspace_root_that_names_no_fixed_place_is_refused() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);

    assert_eq!(
        remember(&mut store, 1, "relative/path", "hello"),
        Err(PromptHistoryError::InvalidWorkspaceRoot)
    );
    assert_eq!(
        block_on(store.recent("relative/path", 1)),
        Err(PromptHistoryError::InvalidWorkspaceRoot)
    );
}

#[test]
fn a_home_with_no_history_in_it_yet_holds_no_prompts() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);

    assert!(stored(&mut store, ROOT, 10).is_empty());
    assert_eq!(forget(&mut store, ROOT), Ok(()));
}

#[test]
fn forgetting_one_workspace_leaves_every_other_workspace_alone() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);
    remember(&mut store, 1, ROOT, "mine").expect("a history trogonai can write");
    remember(&mut store, 2, OTHER, "theirs").expect("a history trogonai can write");

    assert_eq!(forget(&mut store, ROOT), Ok(()));

    assert!(stored(&mut store, ROOT, 10).is_empty());
    assert_eq!(stored(&mut store, OTHER, 10), vec!["theirs".to_owned()]);
}

#[test]
fn a_history_another_process_is_holding_is_not_written() {
    let (profile, home) = with_history(record(1, ROOT, "mine").to_line().into_bytes());
    profile.hold_lock(HISTORY_LOCK_FILE);
    let mut store = store_of(&home);

    assert_eq!(remember(&mut store, 2, ROOT, "next"), Err(PromptHistoryError::Busy));
    assert_eq!(
        stored(&mut store, ROOT, 10),
        vec!["mine".to_owned()],
        "reading does not wait on the writer's lock"
    );
}

#[test]
fn a_rewrite_that_could_not_report_itself_is_settled_by_the_newline_at_the_end() {
    let (profile, home) = with_history(record(1, ROOT, "mine").to_line().into_bytes());
    let mut store = store_of(&home);
    profile.faults().fail_dir_sync();

    assert_eq!(forget(&mut store, ROOT), Err(PromptHistoryError::WriteFailed));

    assert!(
        stored(&mut store, ROOT, 10).is_empty(),
        "the rewrite did land, and the newline at the end says so"
    );
}

#[test]
fn a_rewrite_that_left_a_fragment_behind_stops_the_store_writing_again() {
    let (profile, home) = with_history(record(1, ROOT, "mine").to_line().into_bytes());
    let mut store = store_of(&home);
    profile.faults().fail_dir_sync();
    forget(&mut store, ROOT).expect_err("the rewrite could not report itself");
    profile.put_file(Profile::PROMPT_HISTORY_FILE, b"half".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(
        remember(&mut store, 2, ROOT, "next"),
        Err(PromptHistoryError::WriteFailed)
    );
}

#[test]
fn a_history_grown_past_its_budget_is_rewritten_down_to_it() {
    let (profile, home) = home_dir();
    let filler = "x".repeat(2048);
    let mut contents = String::new();
    let mut millis = 0;
    while contents.len() as u64 <= COMPACTION_THRESHOLD_BYTES {
        millis += 1;
        contents.push_str(&record(millis, ROOT, &filler).to_line());
    }
    let dir = profile.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    dir.put_file(Profile::PROMPT_HISTORY_FILE, contents.into_bytes(), Mode::PRIVATE_FILE);
    let mut store = store_of(&home);

    assert_eq!(
        remember(&mut store, millis + 1, ROOT, "last"),
        Ok(AppendOutcome::Appended)
    );

    let written = dir.read(Profile::PROMPT_HISTORY_FILE).expect("the history is there");
    assert!(
        written.len() as u64 <= COMPACTION_THRESHOLD_BYTES,
        "the rewrite brought the history back under its budget"
    );
    assert_eq!(
        stored(&mut store, ROOT, 1),
        vec!["last".to_owned()],
        "the newest prompt survives the rewrite"
    );
}

#[test]
fn a_profile_directory_anybody_could_read_is_not_written_to() {
    let (dir, home) = home_dir();
    dir.put_dir(Profile::DIR_NAME, Mode::new(0o755));
    let mut store = store_of(&home);
    dir.faults().refuse_permissions();

    assert_eq!(
        remember(&mut store, 1, ROOT, "hello"),
        Err(PromptHistoryError::Unavailable)
    );
}

#[test]
fn a_link_where_the_history_should_be_is_not_followed() {
    let (dir, home) = home_dir();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_symlink(Profile::PROMPT_HISTORY_FILE);
    let mut store = store_of(&home);

    assert_eq!(block_on(store.recent(ROOT, 10)), Err(PromptHistoryError::Unavailable));
}

#[test]
fn a_history_somebody_else_also_has_a_name_for_is_not_written() {
    let (dir, home) = home_dir();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_linked_file(
        Profile::PROMPT_HISTORY_FILE,
        record(1, ROOT, "mine").to_line().into_bytes(),
        Mode::PRIVATE_FILE,
        2,
    );
    let mut store = store_of(&home);

    assert_eq!(
        remember(&mut store, 2, ROOT, "next"),
        Err(PromptHistoryError::Unavailable)
    );
}

#[test]
fn no_prompts_are_asked_for_and_none_come_back() {
    let (_dir, home) = home_dir();
    let mut store = store_of(&home);
    remember(&mut store, 1, ROOT, "hello").expect("a history trogonai can write");

    assert!(stored(&mut store, ROOT, 0).is_empty());
}

#[test]
fn the_history_is_named_by_where_the_caller_says_it_lives() {
    let (_dir, home) = home_dir();

    assert_eq!(store_of(&home).display_path(), "/home/history.jsonl");
}
