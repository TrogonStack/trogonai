use super::*;

const CALL: &str = "call/1";
const TOOL: &str = "run_command";

fn large() -> String {
    "x".repeat(LARGE_RESULT_THRESHOLD_BYTES + 128)
}

#[test]
fn a_result_small_enough_to_keep_is_kept_whole() {
    let prepared = prepare(false, CALL, TOOL, 5, "short", 64 * 1024);
    let PreparedResult::Inline { model_output, memory } = prepared else {
        panic!("a short result was stored out of line");
    };
    assert_eq!(model_output, "short");
    assert!(!memory.was_truncated());
    assert_eq!(memory.output().handle(), None);
}

#[test]
fn a_result_too_large_to_keep_is_named_and_stood_in_for() {
    let text = large();
    let prepared = prepare(true, CALL, TOOL, text.len(), &text, 64 * 1024);
    let PreparedResult::Stored {
        handle,
        model_output,
        memory,
    } = prepared
    else {
        panic!("a large result was kept in the transcript");
    };
    assert!(handle.as_str().starts_with("result-run_command-"));
    assert!(handle.as_str().ends_with(".txt"));
    assert!(model_output.contains(handle.as_str()));
    assert!(model_output.contains("read_tool_result"));
    assert!(memory.was_truncated());
    assert_eq!(memory.output().handle(), Some(handle.as_str()));
    assert!(
        memory
            .output()
            .preview()
            .is_some_and(|preview| preview.len() <= PREVIEW_BYTES)
    );
}

#[test]
fn a_stored_result_preview_keeps_the_end_of_the_output() {
    let text = format!(
        "{}error: the build failed at the end\n",
        "x".repeat(LARGE_RESULT_THRESHOLD_BYTES)
    );
    let prepared = prepare(true, CALL, TOOL, text.len(), &text, 64 * 1024);
    let PreparedResult::Stored {
        model_output, memory, ..
    } = prepared
    else {
        panic!("a large result was kept in the transcript");
    };
    let preview = memory.output().preview().expect("a preview");
    assert!(preview.ends_with("error: the build failed at the end\n"), "{preview}");
    assert!(preview.contains("bytes omitted from this preview"));
    assert!(model_output.contains("error: the build failed at the end"));
}

#[test]
fn a_result_capped_in_the_transcript_keeps_its_end() {
    let text = format!("{}FINAL: 2 failed\n", "y".repeat(4096));
    let capped = capped_inline_output(TOOL, &text, 512);
    assert!(capped.len() <= 512);
    assert!(capped.ends_with("FINAL: 2 failed\n"), "{capped}");
}

#[test]
fn a_large_result_with_nowhere_to_go_is_kept_rather_than_lost() {
    let text = large();
    let prepared = prepare(false, CALL, TOOL, text.len(), &text, 1024);
    let PreparedResult::Inline { model_output, .. } = prepared else {
        panic!("a result was stored with no store to put it in");
    };
    assert!(model_output.len() <= 1024);
    assert!(model_output.contains("tool result truncated for run_command"));
}

#[test]
fn the_same_bytes_from_the_same_call_are_stored_under_the_same_name() {
    let text = large();
    assert_eq!(
        ResultHandle::for_call(CALL, TOOL, &text),
        ResultHandle::for_call(CALL, TOOL, &text)
    );
    assert_ne!(
        ResultHandle::for_call(CALL, TOOL, &text),
        ResultHandle::for_call("call/2", TOOL, &text)
    );
    assert_ne!(
        ResultHandle::for_call(CALL, TOOL, &text),
        ResultHandle::for_call(CALL, TOOL, &format!("{text}y"))
    );
}

#[test]
fn a_tool_whose_name_could_name_another_file_does_not() {
    let handle = ResultHandle::for_call(CALL, "../../etc/passwd", "text");
    assert!(!handle.as_str().contains('/'));
    assert!(!handle.as_str().contains(".."));
    assert_eq!(ResultHandle::parse(handle.as_str()), Ok(handle));
}

#[test]
fn a_tool_that_names_itself_nothing_usable_is_still_named() {
    let handle = ResultHandle::for_call(CALL, "", "text");
    assert!(handle.as_str().starts_with("result-call-"));
}

#[test]
fn a_handle_carries_only_so_much_of_a_tools_name() {
    let handle = ResultHandle::for_call(CALL, &"t".repeat(200), "text");
    assert!(handle.as_str().starts_with(&format!("result-{}-", "t".repeat(48))));
    assert!(ResultHandle::parse(handle.as_str()).is_ok());
}

#[test]
fn a_handle_that_could_leave_the_store_is_not_a_handle() {
    for raw in ["", "../escape.txt", "dir/result.txt", "result .txt", "result\n.txt"] {
        assert_eq!(
            ResultHandle::parse(raw),
            Err(InvalidResultHandleError),
            "read {raw:?} as a handle"
        );
    }
    assert!(ResultHandle::parse(&"a".repeat(ResultHandle::MAX_BYTES)).is_ok());
    assert_eq!(
        ResultHandle::parse(&"a".repeat(ResultHandle::MAX_BYTES + 1)),
        Err(InvalidResultHandleError)
    );
}

#[test]
fn what_was_cut_is_said_within_the_room_that_was_left() {
    let text = "y".repeat(4096);
    let capped = capped_inline_output(TOOL, &text, 512);
    assert!(capped.len() <= 512);
    assert!(capped.contains(" of 4096 bytes omitted; cap is 512 bytes]\n"));
}

#[test]
fn a_cap_with_no_room_for_the_result_still_has_room_for_saying_so() {
    let capped = capped_inline_output(TOOL, &"y".repeat(4096), 1);
    assert!(capped.starts_with("\n... [tool result truncated"));
    assert!(!capped.starts_with('y'));
}

#[test]
fn a_result_that_fits_exactly_is_not_cut() {
    let text = "y".repeat(512);
    assert_eq!(capped_inline_output(TOOL, &text, 512), text);
}

#[test]
fn nothing_is_ever_cut_through_the_middle_of_a_character() {
    let text = "é".repeat(4096);
    let capped = capped_inline_output(TOOL, &text, 512);
    assert!(capped.is_char_boundary(0));
    let preview = preview_text(&text, 501);
    assert!(preview.len() <= 501);
    let kept: String = preview.chars().filter(|c| *c == 'é').collect();
    assert_eq!(kept.len() % 2, 0);
    assert!(preview.starts_with('é') && preview.ends_with('é'));
}

#[test]
fn a_small_result_with_a_store_is_shown_whole_and_named_for_replay() {
    let prepared = prepare(true, "call-small", "read_file", 4, "done", 64 * 1024);
    let PreparedResult::Inline { model_output, memory } = prepared else {
        panic!("a small result with a store was stored out of line");
    };
    assert_eq!(model_output, "done");
    assert!(!memory.was_truncated());
    let handle = memory.output().handle().expect("a handle");
    assert!(handle.starts_with("result-read_file-"));
    assert!(handle.ends_with(".txt"));
    assert_eq!(memory.output().preview(), Some("done"));
}

#[test]
fn a_result_over_the_inline_cap_is_stored_even_when_under_the_large_threshold() {
    let text = "x".repeat(2048);
    let prepared = prepare(true, CALL, TOOL, text.len(), &text, 1024);
    assert!(matches!(prepared, PreparedResult::Stored { .. }));
}

#[test]
fn the_read_file_description_states_the_sizes_the_store_applies() {
    let description = trogonai_harness_tool_text::READ_FILE_DESCRIPTION;
    let stated = format!(
        "A result over {} KB can come back as a {} KB preview",
        LARGE_RESULT_THRESHOLD_BYTES / 1024,
        PREVIEW_BYTES / 1024
    );
    assert!(
        description.contains(&stated),
        "read_file must tell the model the cap that turns a read into a preview: {description}"
    );
}

#[test]
fn a_read_over_the_preview_cap_stays_whole_when_there_is_no_store() {
    // Why the read_file description says a large result "can", not "does",
    // come back as a preview: a run with no store, such as a subagent, keeps
    // the read inline up to its result limit.
    let text = large();
    let prepared = prepare(false, CALL, "read_file", text.len(), &text, 64 * 1024);
    let PreparedResult::Inline { model_output, memory } = prepared else {
        panic!("a storeless run stood a preview in for a read it had no store for");
    };
    assert_eq!(model_output, text);
    assert!(!memory.was_truncated());
    assert!(
        !trogonai_harness_tool_text::READ_FILE_DESCRIPTION.contains("comes back as a"),
        "the description must not promise a preview a storeless run never gives"
    );
}
