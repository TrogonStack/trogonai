use super::*;

fn kind_of(name: &str) -> ToolCallKind {
    map_tool_kind(&ToolName::new(name).expect("a tool name"))
}

#[test]
fn a_glob_reads_and_a_grep_searches() {
    assert_eq!(kind_of("glob_files"), ToolCallKind::Read);
    assert_eq!(kind_of("grep_files"), ToolCallKind::Search);
}

#[test]
fn every_file_tool_is_drawn_as_what_it_does_to_the_file() {
    assert_eq!(kind_of("read_file"), ToolCallKind::Read);
    assert_eq!(kind_of("file_info"), ToolCallKind::Read);
    assert_eq!(kind_of("list_files"), ToolCallKind::Read);
    assert_eq!(kind_of("glob_files"), ToolCallKind::Read);
    assert_eq!(kind_of("write_file"), ToolCallKind::Edit);
    assert_eq!(kind_of("edit_file"), ToolCallKind::Edit);
    assert_eq!(kind_of("create_folder"), ToolCallKind::Edit);
    assert_eq!(kind_of("delete_file"), ToolCallKind::Delete);
    assert_eq!(kind_of("rename_file"), ToolCallKind::Move);
    assert_eq!(kind_of("copy_file"), ToolCallKind::Move);
}

#[test]
fn every_way_of_running_something_is_execute() {
    assert_eq!(kind_of("shell"), ToolCallKind::Execute);
    assert_eq!(kind_of("terminal"), ToolCallKind::Execute);
    assert_eq!(kind_of("run_command"), ToolCallKind::Execute);
}

#[test]
fn fetching_a_page_reads_and_searching_the_web_searches() {
    assert_eq!(kind_of("web_fetch"), ToolCallKind::Read);
    assert_eq!(kind_of("web_search"), ToolCallKind::Search);
}

#[test]
fn a_tool_the_table_has_never_heard_of_is_drawn_as_other() {
    assert_eq!(kind_of("memory"), ToolCallKind::Other);
    assert_eq!(kind_of("skill"), ToolCallKind::Other);
    assert_eq!(kind_of("install_skill"), ToolCallKind::Other);
    assert_eq!(kind_of("mcp_weather_forecast"), ToolCallKind::Other);
}

#[test]
fn provider_search_aliases_are_advertised_as_web_search() {
    assert_eq!("web_search", acp_tool_name("exa_search"));
    assert_eq!("web_search", acp_tool_name("perplexity_search"));
    assert_eq!("read_file", acp_tool_name("read_file"));
}

#[test]
fn provider_terminal_status_maps_only_terminal_outcomes() {
    assert_eq!(
        Some(ToolCallStatus::Completed),
        provider_terminal_status(ToolOutcomeKind::Completed)
    );
    assert_eq!(
        Some(ToolCallStatus::Failed),
        provider_terminal_status(ToolOutcomeKind::Failed)
    );
    assert_eq!(
        Some(ToolCallStatus::Failed),
        provider_terminal_status(ToolOutcomeKind::Denied)
    );
    assert_eq!(
        Some(ToolCallStatus::Failed),
        provider_terminal_status(ToolOutcomeKind::Cancelled)
    );
    assert_eq!(None, provider_terminal_status(ToolOutcomeKind::Deferred));
}
