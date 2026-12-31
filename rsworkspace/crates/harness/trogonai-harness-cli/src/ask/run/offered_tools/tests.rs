//! Unit tests for the `ask::run::offered_tools` module.

use super::*;

fn names(list: &[&str]) -> Vec<ToolName> {
    list.iter().map(|name| ToolName::new(*name).unwrap()).collect()
}

#[test]
fn all_offers_every_tool() {
    assert_eq!(OfferedTools::parse("all"), Ok(OfferedTools::Every));
}

#[test]
fn adjustments_add_and_remove_by_name() {
    assert_eq!(
        OfferedTools::parse("+web_fetch, -shell"),
        Ok(OfferedTools::Unattended {
            add: names(&["web_fetch"]),
            remove: names(&["shell"]),
        })
    );
}

#[test]
fn the_script_tools_retired_name_adjusts_the_tool_it_became() {
    assert_eq!(
        OfferedTools::parse("-mcp_run_script"),
        Ok(OfferedTools::Unattended {
            add: Vec::new(),
            remove: names(&["run_script"]),
        })
    );
}

#[test]
fn a_bare_name_is_refused_rather_than_read_as_an_exact_list() {
    assert_eq!(
        OfferedTools::parse("read_file"),
        Err(OfferedToolsError::Unrecognized("read_file".to_owned()))
    );
}

fn builtin_registry() -> Registry {
    let mut registry = Registry::new();
    for tool in trogonai_harness_tools::builtin_tools::builtin_tools("/skills") {
        registry.register(tool).unwrap();
    }
    registry
}

fn registered(registry: &Registry) -> Vec<&str> {
    registry.names().map(ToolName::as_str).collect()
}

#[test]
fn an_unattended_run_takes_the_on_request_tools_out_of_the_registry() {
    let mut registry = builtin_registry();
    let applied = OfferedTools::unattended().apply(&mut registry);
    assert_eq!(applied.left_out, names(&["memory", "open_file", "semantic_search"]));
    assert_eq!(registered(&registry), ["file_info", "read_tool_result", "skill"]);
}

#[test]
fn an_added_tool_stays_and_a_removed_one_goes() {
    let mut registry = builtin_registry();
    let applied = OfferedTools::parse("+memory,-file_info,+web_fetch")
        .unwrap()
        .apply(&mut registry);
    assert_eq!(registered(&registry), ["memory", "read_tool_result", "skill"]);
    assert_eq!(
        applied.unknown,
        names(&["web_fetch"]),
        "a tool this run never registered is reported, not silently ignored"
    );
}

#[test]
fn every_leaves_the_registry_alone() {
    let mut registry = builtin_registry();
    assert_eq!(OfferedTools::Every.apply(&mut registry), Applied::default());
    assert_eq!(registered(&registry).len(), 6);
}

#[test]
fn the_notice_names_what_was_left_out_and_the_fallback() {
    let applied = Applied {
        left_out: names(&["subagent", "web_fetch"]),
        unknown: Vec::new(),
    };
    assert_eq!(
        applied.notice(true).as_deref(),
        Some(
            "This run does not offer `subagent`, `web_fetch`; do not call them. \
                 Use `shell` for work they would do, such as `curl` to fetch a URL."
        )
    );
    assert_eq!(
        applied.notice(false).as_deref(),
        Some("This run does not offer `subagent`, `web_fetch`; do not call them.")
    );
}

#[test]
fn nothing_left_out_means_no_notice() {
    assert_eq!(Applied::default().notice(true), None);
}

#[test]
fn withholding_shell_withholds_shell_session_too() {
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the shell carries a terminal owner seam that is not Send/Sync"
    )]
    fn with_shells() -> Registry {
        let shell = trogonai_harness_tools::shell::ShellTool::new();
        let mut registry = builtin_registry();
        registry.register(std::sync::Arc::new(shell.session())).unwrap();
        registry.register(std::sync::Arc::new(shell)).unwrap();
        registry
    }

    let mut registry = with_shells();
    let applied = OfferedTools::parse("-shell").unwrap().apply(&mut registry);
    assert!(applied.left_out.contains(&ToolName::new("shell").unwrap()));
    assert!(applied.left_out.contains(&ToolName::new("shell_session").unwrap()));
    assert!(!registered(&registry).iter().any(|name| name.starts_with("shell")));

    let mut registry = with_shells();
    OfferedTools::parse("-shell,+shell_session")
        .unwrap()
        .apply(&mut registry);
    assert!(registered(&registry).contains(&"shell_session"));
    assert!(!registered(&registry).contains(&"shell"));

    let mut registry = with_shells();
    OfferedTools::parse("-shell_session").unwrap().apply(&mut registry);
    assert!(registered(&registry).contains(&"shell"));
    assert!(!registered(&registry).contains(&"shell_session"));
}

#[test]
fn only_tools_rejects_adjustments_duplicates_and_empty_names() {
    for value in [
        "only:",
        "only:skill,",
        "only:+skill",
        "only:skill,-memory",
        "only:skill, skill",
    ] {
        assert!(OfferedTools::parse(value).is_err(), "{value}");
    }
}

#[test]
fn only_tools_removes_every_other_entry() {
    let mut registry = builtin_registry();
    OfferedTools::parse("only:memory,file_info")
        .unwrap()
        .apply(&mut registry);
    assert_eq!(registered(&registry), ["file_info", "memory"]);
}
