//! Each ACP session's language servers: opened for its workspace, offered as a
//! tool, and shut down with the session.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_host::language_services::ScriptedLanguageServices;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::fixture::{Collected, active_session, launch_config, server_host};
use crate::server::{OpenedLanguage, ServerHost, ServerState};

type State = ServerState<trogonai_harness_host::memory::OfflineTransport>;

/// Every set of roots the opener was asked to open servers for.
type Asked = Rc<RefCell<Vec<Vec<PathBuf>>>>;

/// A server whose host opens `services` and records the roots it was asked for.
fn state_with(services: Arc<ScriptedLanguageServices>, native_tools: bool) -> (State, Asked) {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&asked);
    let opener: crate::server::LanguageOpener = Rc::new(move |roots: &[PathBuf]| {
        recorded.borrow_mut().push(roots.to_vec());
        Some(OpenedLanguage {
            services: services.clone(),
            deadline: Duration::from_secs(1),
        })
    });
    let host = ServerHost {
        language: Some(opener),
        contract_checker: None,
        telemetry: None,
        ..server_host()
    };
    let config = launch_config().with_allow_native_tools(native_tools);
    let state = ServerState::new(config, Box::new(Collected::default()), host);
    state.connection.borrow_mut().workspace_root = Some(WorkspaceRoot::new("/w").unwrap());
    (state, asked)
}

#[test]
fn a_session_opens_language_servers_for_its_workspace() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let (state, asked) = state_with(services, true);

    let opened = state.open_session_language();

    assert!(opened.is_some());
    assert_eq!(*asked.borrow(), vec![vec![PathBuf::from("/w")]]);
}

#[test]
fn a_session_without_a_workspace_or_an_opener_has_no_language_servers() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let (state, asked) = state_with(services, true);
    state.connection.borrow_mut().workspace_root = None;
    assert!(state.open_session_language().is_none());
    assert!(asked.borrow().is_empty(), "nothing is opened without a workspace");

    let plain = crate::fixture::server_state();
    plain.connection.borrow_mut().workspace_root = Some(WorkspaceRoot::new("/w").unwrap());
    assert!(plain.open_session_language().is_none());
}

#[test]
fn closing_a_session_shuts_its_language_servers_down() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let (mut state, _) = state_with(services.clone(), true);
    let mut session = active_session();
    session.language = state.open_session_language();
    state.active_session = Some(session);

    block_on(state.close_active_session());

    assert!(services.shut_down());
}

#[test]
fn the_lsp_tool_and_code_mode_are_offered_only_when_the_session_has_language_servers() {
    let services = Arc::new(ScriptedLanguageServices::new());
    let (mut state, _) = state_with(services, true);
    let offered = |state: &State, tool: &str| {
        let handles = state.prompt_handles().expect("an active session");
        crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, None)
            .expect("active tools")
            .registry
            .get(&trogonai_harness_types::ToolName::new(tool.to_owned()).unwrap())
            .map(|tool| tool.spec().description.clone())
    };

    state.active_session = Some(active_session());
    assert!(offered(&state, "lsp").is_none());
    assert!(
        offered(&state, "run_script").is_none(),
        "no MCP and no language servers: nothing for a program to call"
    );

    let mut session = active_session();
    session.language = state.open_session_language();
    state.active_session = Some(session);
    assert!(offered(&state, "lsp").is_some());
    let script = offered(&state, "run_script").expect("code mode reaches lsp");
    assert!(script.contains("await lsp.references("), "{script}");
}

/// A read-only file tool is enough for code mode, and what the model is told
/// then says nothing about MCP or language servers the session does not have.
#[test]
fn code_mode_is_offered_over_file_tools_alone_and_describes_only_those() {
    let offered = |registry: trogonai_harness_tooling::Registry, rules: Vec<PermissionRule>| {
        let config = launch_config()
            .with_allow_native_tools(true)
            .with_tool_registry(registry);
        let mut state = ServerState::new(config, Box::new(Collected::default()), server_host());
        state.active_session = Some(active_session());
        let handles = state.prompt_handles().expect("an active session");
        handles.session.settings_mut().permission_rules = PermissionRuleSet::new(rules);
        crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, None)
            .expect("active tools")
            .registry
            .get(&trogonai_harness_types::ToolName::from_static("run_script"))
            .map(|tool| format!("{} {}", tool.spec().description, tool.spec().input_schema))
    };
    let files = || {
        trogonai_harness_tooling::Registry::new()
            .with(Arc::new(trogonai_harness_tools::FileInfoTool::new()))
            .expect("one tool")
    };

    let told = offered(files(), Vec::new()).expect("a file tool to call");
    assert!(told.contains("file_info"), "{told}");
    assert!(
        !told.contains("MCP") && !told.contains("mcp.") && !told.contains("lsp."),
        "{told}"
    );

    assert!(offered(trogonai_harness_tooling::Registry::new(), Vec::new()).is_none());
    let denied = PermissionRule::new("file_info", "*", PermissionAction::Deny);
    assert!(
        offered(files(), vec![denied]).is_none(),
        "a tool the rules keep from the model is nothing to call"
    );
}
