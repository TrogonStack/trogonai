//! Unit tests for the `surface::mcp_writers` module.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_mcp::contract::{ProfileConfigWarning, ProfileConfigWarningCause};

use super::super::parse::RunDeps;
use super::*;

struct UnreachableProcess;

#[async_trait]
impl trogonai_harness_host::ProcessSpawn for UnreachableProcess {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        unreachable!("not exercised by this test")
    }
}

fn recording_deps() -> (RunDeps, Rc<RefCell<Vec<String>>>) {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let stdout_sink = Rc::clone(&sink);
    let stderr_sink = Rc::clone(&sink);
    let deps = RunDeps {
        process: Arc::new(UnreachableProcess),
        write_stdout: Rc::new(move |text| {
            stdout_sink.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        write_stderr: Rc::new(move |text| {
            stderr_sink.borrow_mut().push(text.to_owned());
            Ok(())
        }),
        load_startup_state: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_catalog_startup_state: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_startup_state_without_credentials: Rc::new(|_, _| unreachable!("not exercised by this test")),
        load_startup_status: Rc::new(|_, _| unreachable!("not exercised by this test")),
        getenv: Rc::new(|_| unreachable!("not exercised by this test")),
        read_masked_key: Rc::new(|_| unreachable!("not exercised by this test")),
        setup_terminal_available: Rc::new(|| unreachable!("not exercised by this test")),
        run_login: Rc::new(|_provider| unreachable!("not exercised by this test")),
        run_logout: Rc::new(|_provider| unreachable!("not exercised by this test")),
        run_teams: Rc::new(|| unreachable!("not exercised by this test")),
        run_provider: Rc::new(|_provider, _model| unreachable!("not exercised by this test")),
        run_acp_server: Rc::new(|_, _| unreachable!("not exercised by this test")),
        execute_workspace_command: Rc::new(|_, _| unreachable!("not exercised by this test")),
        collect_doctor: Rc::new(|_, _, _| unreachable!("not exercised by this test")),
        lint_guidance: Rc::new(|_| unreachable!("not exercised by this test")),
        usage_host: Rc::new(|_| unreachable!("not exercised by this test")),
        set_user_preferences: Rc::new(|_| unreachable!("not exercised by this test")),
        run_upgrade: Rc::new(|_| unreachable!("not exercised by this test")),
        run_replay: Rc::new(|_| unreachable!("not exercised by this test")),
        realpath_cwd: Rc::new(|| unreachable!("not exercised by this test")),
        load_latest_session_summary: Rc::new(|_| unreachable!("not exercised by this test")),
        load_session_detail: Rc::new(|_, _| unreachable!("not exercised by this test")),
        recover_session: Rc::new(|_, _| unreachable!("not exercised by this test")),
        migrate_session: Rc::new(|_, _, _| unreachable!("not exercised by this test")),
        list_sessions_page: Rc::new(|_, _, _, _| unreachable!("not exercised by this test")),
        run_ask: Rc::new(|_, _, _, _| unreachable!("not exercised by this test")),
    };
    (deps, sink)
}

#[test]
fn mcp_add_usage_documents_command_http_and_slack_setup() {
    let (deps, stderr) = recording_deps();
    write_mcp_add_usage(&deps).expect("write");
    assert_eq!(
        stderr.borrow()[0],
        "usage: trogonai-agent mcp add [--global|--profile] [--no-login] NAME COMMAND [ARGS...] | trogonai-agent mcp add --transport http NAME URL | trogonai-agent mcp add --preset slack --client-id APP_ID --client-secret-env ENV [--callback-port PORT]\n"
    );
}

#[test]
fn mcp_operation_failure_uses_the_operation_and_error_name() {
    let (deps, stderr) = recording_deps();
    write_mcp_operation_failure(&deps, "auth", "McpServerNotFound").expect("write");
    assert_eq!(
        stderr.borrow()[0],
        "trogonai-agent mcp auth failed: McpServerNotFound.\n"
    );
}

#[test]
fn parse_top_level_project_mcp_action_reads_each_trust_shape() {
    assert_eq!(
        parse_top_level_project_mcp_action(&["approve-all".to_owned()]).expect("approve-all"),
        ProjectMcpAction::ApproveAll
    );
    assert_eq!(
        parse_top_level_project_mcp_action(&["reset".to_owned()]).expect("reset"),
        ProjectMcpAction::Reset
    );
    assert_eq!(
        parse_top_level_project_mcp_action(&["approve".to_owned(), "fixture".to_owned()]).expect("approve"),
        ProjectMcpAction::Approve("fixture".to_owned())
    );
    assert!(parse_top_level_project_mcp_action(&["approve".to_owned()]).is_err());
}

#[test]
fn mcp_profile_mutation_success_encodes_name_and_path() {
    let (deps, stdout) = recording_deps();
    write_mcp_profile_mutation_success(
        &deps,
        "Saved",
        "to",
        "fixture",
        "/tmp/test-home/.trogonai-agent/mcp.json",
    )
    .expect("write");
    assert_eq!(
        stdout.borrow()[0],
        "Saved MCP server 'fixture' to /tmp/test-home/.trogonai-agent/mcp.json.\n"
    );
}

#[test]
fn mcp_trust_success_formats_each_action() {
    let (deps, stdout) = recording_deps();
    write_mcp_trust_success(&deps, "/tmp/trogonai", ProjectMcpAction::Approve("fixture".to_owned())).expect("write");
    assert_eq!(
        stdout.borrow()[0],
        "Approved project MCP server 'fixture' for /tmp/trogonai.\n"
    );

    let (deps, stdout) = recording_deps();
    write_mcp_trust_success(&deps, "/tmp/trogonai", ProjectMcpAction::ApproveAll).expect("write");
    assert_eq!(
        stdout.borrow()[0],
        "Approved all project MCP servers for /tmp/trogonai.\n"
    );
}

#[test]
fn mcp_profile_warning_includes_cause_key_and_match_count() {
    let (deps, stderr) = recording_deps();
    let warning = ProfileConfigWarning::new(ProfileConfigWarningCause::SuspiciousServerKey, Some("fixture"), 2);
    write_mcp_profile_warning(&deps, warning).expect("write");
    assert_eq!(
        stderr.borrow()[0],
        "trogonai-agent: ~/.trogonai-agent/mcp.json warning: SuspiciousServerKey key=fixture additional_matches=2\n"
    );
}
