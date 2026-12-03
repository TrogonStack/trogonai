use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{ChildStoreError, Mode, SessionChildCapability};

use super::*;

fn holding(root: &Arc<MemoryPrivateDir>) -> SessionChildCapability {
    block_on(SessionChildCapability::init(
        Arc::clone(root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

fn filed(text: &str) -> (SessionChildCapability, ResultHandle) {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let handle = block_on(store_large_result(&mut capability, "q-call", "run_command", text))
        .expect("a result trogonai may file");
    (capability, handle)
}

fn handle_of(name: &str) -> ResultHandle {
    ResultHandle::parse(name).expect("a handle")
}

fn reading(root: &Arc<MemoryPrivateDir>) -> SessionToolResults {
    SessionToolResults::new(
        Arc::clone(root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
    )
}

#[test]
fn a_tool_going_back_for_a_stored_result_reads_the_one_the_session_filed() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let handle = block_on(store_large_result(
        &mut capability,
        "q-call",
        "run_command",
        "abcdefghij",
    ))
    .expect("a result trogonai may file");
    let window =
        block_on(reading(&root).read_window(handle.as_str(), WindowStart::Byte(3), 4)).expect("a window on the result");
    assert!(window.contains("start_byte=\"3\" end_byte=\"6\""));
    assert!(window.contains("\ncdef\n"));
}

#[test]
fn a_tool_searching_a_stored_result_is_answered_out_of_the_session() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let handle = block_on(store_large_result(
        &mut capability,
        "q-call",
        "run_command",
        "alpha\nbeta\n",
    ))
    .expect("a result trogonai may file");
    let found = block_on(reading(&root).search(handle.as_str(), "beta")).expect("a search answer");
    assert!(found.contains("2|beta\n"));
}

#[test]
fn a_handle_the_session_never_filed_is_told_apart_from_a_store_that_refused() {
    let root = MemoryPrivateDir::new();
    let missing = block_on(reading(&root).read_window("result-absent.txt", WindowStart::Byte(1), 0))
        .expect_err("nothing under the handle");
    assert_eq!(missing, ToolResultFailure::HandleNotFound);
    let refused = block_on(reading(&root).search("result-absent.txt", "  ")).expect_err("nothing to search for");
    assert_eq!(refused, ToolResultFailure::Refused("InvalidQuery".to_owned()));
}

#[test]
fn text_that_could_leave_the_store_is_not_a_handle_the_session_is_asked_about() {
    let root = MemoryPrivateDir::new();
    let refused =
        block_on(reading(&root).read_window("../elsewhere.txt", WindowStart::Byte(1), 0)).expect_err("not a handle");
    assert_eq!(refused, ToolResultFailure::Refused("InvalidHandle".to_owned()));
}

#[test]
fn a_result_too_large_to_show_is_read_back_out_of_the_name_it_was_filed_under() {
    let (mut capability, handle) = filed("the whole of it");
    let text = block_on(read_for_replay(&mut capability, &handle, 15)).expect("the result that was filed");
    assert_eq!(text, "the whole of it");
}

#[test]
fn stored_text_accepts_eight_mib_and_reads_its_final_bytes() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let text = format!("{}TAIL", "x".repeat(STORED_TEXT_MAX_BYTES - 4));
    let handle = block_on(store_large_result(&mut capability, "limit", "mcp_large", &text))
        .expect("the complete durable bound fits");
    let restored =
        block_on(read_for_replay(&mut capability, &handle, text.len())).expect("the whole stored text reads back");
    assert_eq!(restored.len(), STORED_TEXT_MAX_BYTES);
    assert!(restored.ends_with("TAIL"));
}

#[test]
fn stored_text_over_eight_mib_is_refused_before_an_artifact_is_published() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let text = "x".repeat(STORED_TEXT_MAX_BYTES + 1);
    let handle = ResultHandle::for_call("over-limit", "mcp_large", &text);
    let outcome = block_on(store_large_result(&mut capability, "over-limit", "mcp_large", &text));
    assert!(matches!(outcome, Err(ResultStoreError::ResultTooLarge)));
    assert!(matches!(
        block_on(open_reader(&mut capability, &handle)),
        Err(ResultStoreError::HandleNotFound)
    ));
}

#[test]
fn the_same_result_from_the_same_call_is_filed_under_the_same_name_twice() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let first =
        block_on(store_large_result(&mut capability, "c", "t", "same bytes")).expect("a result trogonai may file");
    let second =
        block_on(store_large_result(&mut capability, "c", "t", "same bytes")).expect("a result trogonai may file");
    assert_eq!(first, second);
}

#[test]
fn a_name_nothing_was_filed_under_holds_no_result() {
    let (mut capability, _) = filed("something");
    let missing = handle_of("result-absent.txt");
    let error = block_on(read_by_range(&mut capability, &missing, WindowStart::Byte(1), 0))
        .expect_err("no result under a name nothing was filed under");
    assert!(matches!(error, ResultStoreError::HandleNotFound));
    assert_eq!(error.name(), "ResultHandleNotFound");
}

#[test]
fn a_window_says_where_in_the_result_it_came_from() {
    let (mut capability, handle) = filed("abcdefghij");
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(3), 4)).expect("a window on the result");
    assert_eq!(
        window,
        format!(
            "<tool_result handle=\"{}\" start_byte=\"3\" end_byte=\"6\" start_line=\"1\" total_bytes=\"10\">\ncdef\n</tool_result>",
            handle.as_str()
        )
    );
}

#[test]
fn a_window_asked_for_from_the_top_starts_at_the_top() {
    let (mut capability, handle) = filed("abcdefghij");
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(0), 3)).expect("a window on the result");
    assert!(window.contains("start_byte=\"1\" end_byte=\"3\""));
    assert!(window.contains("\nabc\n"));
}

#[test]
fn a_window_asked_for_past_the_end_of_the_result_holds_nothing() {
    let (mut capability, handle) = filed("abcdefghij");
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(400), 4)).expect("a window on the result");
    assert!(window.contains("start_byte=\"11\" end_byte=\"10\""));
    assert!(window.ends_with("total_bytes=\"10\">\n\n</tool_result>"));
}

#[test]
fn a_window_asked_for_with_no_length_is_the_usual_one() {
    let text = "x".repeat(READ_DEFAULT_BYTES * 2);
    let (mut capability, handle) = filed(&text);
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(1), 0)).expect("a window on the result");
    assert!(window.contains(&format!("end_byte=\"{READ_DEFAULT_BYTES}\"")));
}

#[test]
fn a_window_larger_than_one_is_given_is_cut_back_to_it() {
    let text = "x".repeat(READ_MAX_BYTES * 2);
    let (mut capability, handle) = filed(&text);
    let window = block_on(read_by_range(
        &mut capability,
        &handle,
        WindowStart::Byte(1),
        READ_MAX_BYTES * 2,
    ))
    .expect("a window on the result");
    assert!(window.contains(&format!("end_byte=\"{READ_MAX_BYTES}\"")));
}

#[test]
fn a_window_that_would_cut_a_character_in_two_holds_neither_half() {
    let (mut capability, handle) = filed("\u{1f600}rest");
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(2), 1)).expect("a window on the result");
    assert!(window.contains("start_byte=\"5\" end_byte=\"4\""));
    assert!(window.contains(">\n\n</tool_result>"));
}

#[test]
fn a_window_can_start_at_the_line_a_search_answered_with() {
    let (mut capability, handle) = filed("one\ntwo\nthree\nfour\n");
    let found = block_on(search_by_query(&mut capability, &handle, "three")).expect("a search answer");
    assert!(found.contains("\n3|three\n"));
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Line(3), 0)).expect("a window on the result");
    assert!(window.contains("start_byte=\"9\" end_byte=\"19\" start_line=\"3\""));
    assert!(window.contains(">\nthree\nfour\n\n</tool_result>"));
}

#[test]
fn a_window_from_the_first_line_or_line_zero_starts_at_the_top() {
    let (mut capability, handle) = filed("one\ntwo\n");
    for line in [0, 1] {
        let window = block_on(read_by_range(&mut capability, &handle, WindowStart::Line(line), 3))
            .expect("a window on the result");
        assert!(window.contains("start_byte=\"1\" end_byte=\"3\" start_line=\"1\""));
    }
}

#[test]
fn a_window_from_a_line_past_the_last_holds_nothing() {
    let (mut capability, handle) = filed("one\ntwo");
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Line(9), 0)).expect("a window on the result");
    assert!(window.contains("start_byte=\"8\" end_byte=\"7\" start_line=\"2\""));
    assert!(window.contains(">\n\n</tool_result>"));
}

#[test]
fn a_window_from_a_byte_says_which_line_it_starts_in() {
    let (mut capability, handle) = filed("one\ntwo\nthree\n");
    let window =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(10), 3)).expect("a window on the result");
    assert!(window.contains("start_byte=\"10\" end_byte=\"12\" start_line=\"3\""));
}

#[test]
fn every_line_of_a_result_that_carries_the_query_is_answered_with_its_number() {
    let (mut capability, handle) = filed("alpha\nbeta\nalpha again\n");
    let found = block_on(search_by_query(&mut capability, &handle, "alpha")).expect("a search answer");
    assert_eq!(
        found,
        format!(
            "<tool_result_query handle=\"{}\">\nquery: \"alpha\"\n1|alpha\n3|alpha again\n{MATCH_READ_HINT}</tool_result_query>",
            handle.as_str()
        )
    );
}

#[test]
fn a_query_no_line_carries_is_answered_and_not_left_blank() {
    let (mut capability, handle) = filed("alpha\nbeta\n");
    let found = block_on(search_by_query(&mut capability, &handle, "gamma")).expect("a search answer");
    assert!(found.contains("(no matches)\n</tool_result_query>"));
}

#[test]
fn a_search_answers_with_no_more_lines_than_a_reader_can_take() {
    let text = "hit\n".repeat(SEARCH_MATCH_LIMIT * 2);
    let (mut capability, handle) = filed(&text);
    let found = block_on(search_by_query(&mut capability, &handle, "hit")).expect("a search answer");
    assert_eq!(found.matches("|hit").count(), SEARCH_MATCH_LIMIT);
}

#[test]
fn a_search_for_nothing_is_not_a_search() {
    let (mut capability, handle) = filed("alpha\n");
    let error = block_on(search_by_query(&mut capability, &handle, " \t\r\n")).expect_err("nothing to search for");
    assert!(matches!(error, ResultStoreError::EmptyQuery));
    assert_eq!(error.name(), "InvalidQuery");
}

#[test]
fn a_query_is_shown_back_as_the_text_it_was_and_not_as_markup() {
    let (mut capability, handle) = filed("a \"quoted\" line\n");
    let found = block_on(search_by_query(&mut capability, &handle, "\"quoted\"")).expect("a search answer");
    assert!(found.contains("query: \"\\\"quoted\\\"\"\n"));
}

#[test]
fn a_result_that_is_not_the_length_the_turn_recorded_is_not_replayed() {
    let (mut capability, handle) = filed("ten bytes!");
    let error = block_on(read_for_replay(&mut capability, &handle, 9)).expect_err("not the result the turn produced");
    assert!(matches!(error, ResultStoreError::SizeMismatch));
    assert_eq!(error.name(), "ResultSizeMismatch");
}

#[test]
fn a_replay_of_more_than_is_ever_read_back_whole_is_refused_before_the_read() {
    let (mut capability, handle) = filed("ten bytes!");
    let error = block_on(read_for_replay(&mut capability, &handle, STORED_TEXT_MAX_BYTES + 1))
        .expect_err("more than is read back whole");
    assert!(matches!(error, ResultStoreError::SizeUnsupported));
    assert_eq!(error.name(), "ResultSizeUnsupported");
}

#[test]
fn a_result_says_how_much_it_holds_without_being_read() {
    let (mut capability, handle) = filed("ten bytes!");
    let found: ManagedStat = block_on(stat(&mut capability, &handle)).expect("what is known");
    assert_eq!(found.size, 10);
}

#[test]
fn a_result_is_paged_through_without_holding_all_of_it() {
    let (mut capability, handle) = filed("abcdefghij");
    let reader = block_on(open_reader(&mut capability, &handle)).expect("a reader");
    assert_eq!(reader.size(), 10);
    assert_eq!(block_on(reader.read_page(0, 4)).expect("a page"), b"abcd");
    assert_eq!(block_on(reader.read_page(8, 4)).expect("a page"), b"ij");
    assert!(block_on(reader.read_page(10, 4)).expect("a page").is_empty());
    assert!(block_on(reader.read_page(0, 0)).expect("a page").is_empty());
}

#[test]
fn a_result_taken_out_of_the_session_is_no_longer_found_in_it() {
    let (mut capability, handle) = filed("gone soon");
    block_on(delete(&mut capability, &handle)).expect("a result trogonai may take back");
    let error = block_on(stat(&mut capability, &handle)).expect_err("nothing under the name any more");
    assert!(matches!(error, ResultStoreError::HandleNotFound));
    let again = block_on(delete(&mut capability, &handle)).expect_err("nothing under the name any more");
    assert!(matches!(again, ResultStoreError::HandleNotFound));
}

#[test]
fn a_handle_that_names_no_entry_at_all_is_refused_by_the_store() {
    let (mut capability, _) = filed("something");
    let error = block_on(stat(&mut capability, &handle_of("."))).expect_err("a handle that names no entry");
    assert!(matches!(
        error,
        ResultStoreError::Store(ChildStoreError::InvalidName(_))
    ));
    assert_eq!(error.name(), "InvalidManagedChildName");
}

#[test]
fn a_result_replaced_by_something_that_is_not_text_is_refused_rather_than_cut() {
    let root = MemoryPrivateDir::new();
    let branch = root.put_dir("tool-results", FileMode::PRIVATE_DIR);
    let mut capability = holding(&root);
    let handle = block_on(store_large_result(&mut capability, "c", "t", "text")).expect("a result trogonai may file");
    branch.put_file(handle.as_str(), vec![0xff, 0xfe], FileMode::PRIVATE_FILE);
    let error =
        block_on(read_by_range(&mut capability, &handle, WindowStart::Byte(1), 0)).expect_err("not text any more");
    assert!(matches!(error, ResultStoreError::NotText));
    assert_eq!(error.name(), "ResultNotText");
}

#[test]
fn a_hold_that_may_only_read_files_nothing() {
    let root = MemoryPrivateDir::new();
    let mut capability = block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::ReadOnly,
    ))
    .expect("a session directory trogonai may hold");
    let error = block_on(store_large_result(&mut capability, "c", "t", "text")).expect_err("a hold that may only read");
    assert!(matches!(error, ResultStoreError::Store(ChildStoreError::ReadOnly)));
}

#[test]
fn stored_tool_images_are_filed_under_an_image_handle() {
    let root = MemoryPrivateDir::new();
    let mut capability = holding(&root);
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let handle = block_on(store_tool_images(
        &mut capability,
        "screenshot",
        "browser",
        &[ToolImage {
            data: png.to_owned(),
            mime_type: "image/png".to_owned(),
        }],
    ))
    .expect("images trogonai may file");
    assert!(handle.as_str().starts_with("image-result-"));
}
