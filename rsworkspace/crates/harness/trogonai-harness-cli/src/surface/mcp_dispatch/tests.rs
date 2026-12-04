//! Unit tests for the `surface::mcp_dispatch` module.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::NoUrlOpener;
use trogonai_harness_host::ProcessSpawn;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_mcp::command_provider::AddIntent;

use super::super::parse::{RunDeps, RunResult};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};
use trogonai_harness_mcp::contract::{McpTransport, ServerConfig};
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_mcp::server_runtime::server::McpServer;

struct UnreachableProcess;

#[async_trait]
impl ProcessSpawn for UnreachableProcess {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        unreachable!("not exercised by this test")
    }
}

pub(crate) fn recording_deps(sink: Rc<RefCell<Vec<String>>>) -> RunDeps {
    let stdout_sink = Rc::clone(&sink);
    let stderr_sink = Rc::clone(&sink);
    RunDeps {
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
        getenv: Rc::new(|key| {
            if key == "HOME" {
                Some("/tmp/test-home".to_owned())
            } else {
                None
            }
        }),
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
    }
}

#[test]
fn open_top_level_mcp_url_writes_the_url_and_skips_the_browser_when_disabled() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let opener = NoUrlOpener;
    let presentation = McpCliAuthorization {
        opener: &opener,
        deps: &deps,
    };
    open_top_level_mcp_url(&presentation, "https://example.test/auth", false).expect("write");
    assert_eq!(sink.borrow()[0], "Open this URL to authenticate the MCP server:\n");
    assert_eq!(sink.borrow()[1], "https://example.test/auth");
}

#[test]
fn mcp_path_prints_the_profile_location() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);
    let result = run_top_level_mcp(&["path".to_owned()], &cfg, &deps);
    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(sink.borrow()[0], "/tmp/test-home/.trogonai-agent/mcp.json");
    assert_eq!(sink.borrow()[1], "\n");
}

#[test]
fn add_profile_server_at_path_roundtrips_a_local_server() {
    let files = MemoryFileSystem::new();
    let path = PathBuf::from("/tmp/test-home/.trogonai-agent/mcp.json");
    let result = futures_executor::block_on(add_profile_server_at_path(
        &files,
        &path,
        AddIntent::Local {
            name: "fixture".to_owned(),
            command: "node".to_owned(),
            args: vec!["server.js".to_owned()],
        },
    ))
    .expect("save");
    assert_eq!(result.profile_path, path.display().to_string());
}

#[test]
fn run_top_level_mcp_with_no_arguments_renders_the_top_level_help() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&[], &cfg, &deps);

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(
        sink.borrow()[0].starts_with("trogonai-agent mcp"),
        "empty arguments render the mcp help rather than doing nothing: {:?}",
        sink.borrow()
    );
}

#[test]
fn run_top_level_mcp_rejects_an_unknown_subcommand() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["frobnicate".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
}

#[test]
fn run_top_level_mcp_list_reports_no_servers_configured_when_the_profile_is_empty() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.load_startup_state_without_credentials =
        Rc::new(super::super::test_config::stub_load_startup_state_without_credentials);
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["list".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(sink.borrow().last(), Some(&"No MCP servers configured.\n".to_owned()));
}

#[test]
fn run_top_level_mcp_add_saves_a_local_server_to_the_profile() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    let (add, calls) = super::super::test_config::capture_mcp_profile_add_for_test();
    cfg.add_mcp_profile_server = add;

    let result = run_top_level_mcp(
        &[
            "add".to_owned(),
            "fixture".to_owned(),
            "node".to_owned(),
            "server.js".to_owned(),
        ],
        &cfg,
        &deps,
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(calls.get(), 1, "the add seam runs exactly once");
    assert_eq!(
        sink.borrow().last(),
        Some(&"Saved MCP server 'fixture' to /tmp/test-home/.trogonai-agent/mcp.json.\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_add_slack_guides_the_user_to_the_existing_auth_action() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    cfg.add_mcp_profile_server = Rc::new(|intent| {
        assert!(matches!(
            intent,
            AddIntent::Slack {
                client_id,
                client_secret_env,
                callback_port: Some(43127),
            } if client_id == "registered-app-id" && client_secret_env == "SLACK_APP_SECRET"
        ));
        Ok(ProfileAddResult {
            profile_path: "/tmp/test-home/.trogonai-agent/mcp.json".to_owned(),
            warning: None,
        })
    });

    let result = run_top_level_mcp(
        &[
            "add".to_owned(),
            "--preset".to_owned(),
            "slack".to_owned(),
            "--client-id".to_owned(),
            "registered-app-id".to_owned(),
            "--client-secret-env".to_owned(),
            "SLACK_APP_SECRET".to_owned(),
            "--callback-port".to_owned(),
            "43127".to_owned(),
        ],
        &cfg,
        &deps,
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert!(
        sink.borrow()
            .iter()
            .any(|text| { text == "Run `trogonai-agent mcp auth slack` to authenticate the Slack app.\n" })
    );
}

#[test]
fn run_top_level_mcp_remove_reports_the_removal_it_made() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    let (remove, calls) = super::super::test_config::capture_mcp_profile_remove_for_test();
    cfg.remove_mcp_profile_server = remove;

    let result = run_top_level_mcp(&["remove".to_owned(), "fixture".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(calls.get(), 1, "the remove seam runs exactly once");
    assert_eq!(
        sink.borrow().last(),
        Some(&"Removed MCP server 'fixture' from /tmp/test-home/.trogonai-agent/mcp.json.\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_auth_reports_no_server_when_none_are_configured() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.load_startup_state_without_credentials =
        Rc::new(super::super::test_config::stub_load_startup_state_without_credentials);
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["auth".to_owned(), "fixture".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().last(),
        Some(&"trogonai-agent mcp auth failed: McpServerNotFound.\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_auth_refuses_a_local_server_because_it_has_no_remote_credentials() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.load_startup_state_without_credentials =
        Rc::new(super::super::test_config::stub_load_startup_state_without_credentials);
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    cfg.load_mcp_runtime = super::super::test_config::configured_mcp_runtime_for_test();

    let result = run_top_level_mcp(&["auth".to_owned(), "fixture".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().last(),
        Some(&"trogonai-agent mcp auth failed: McpAuthenticationNotRemote.\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_auth_rejects_a_missing_server_name() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["auth".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().last(),
        Some(&"usage: trogonai-agent mcp auth <name> [--open]\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_logout_reports_no_server_when_none_are_configured() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.load_startup_state_without_credentials =
        Rc::new(super::super::test_config::stub_load_startup_state_without_credentials);
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["logout".to_owned(), "fixture".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().last(),
        Some(&"trogonai-agent mcp logout failed: McpServerNotFound.\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_logout_refuses_a_local_server_because_it_has_no_remote_credentials() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.load_startup_state_without_credentials =
        Rc::new(super::super::test_config::stub_load_startup_state_without_credentials);
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    cfg.load_mcp_runtime = super::super::test_config::configured_mcp_runtime_for_test();

    let result = run_top_level_mcp(&["logout".to_owned(), "fixture".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
    assert_eq!(
        sink.borrow().last(),
        Some(&"trogonai-agent mcp logout failed: McpAuthenticationNotRemote.\n".to_owned())
    );
}

#[test]
fn run_top_level_mcp_logout_rejects_a_missing_server_name() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["logout".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
}

#[test]
fn run_top_level_mcp_trust_rejects_an_unrecognized_action() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let cfg = fixture.config(&resolver);

    let result = run_top_level_mcp(&["trust".to_owned()], &cfg, &deps);

    assert_eq!(result, RunResult::HandledFailure);
}

#[test]
fn run_top_level_mcp_trust_approves_the_named_server_for_the_current_workspace() {
    let sink = Rc::new(RefCell::new(Vec::new()));
    let deps = recording_deps(Rc::clone(&sink));
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    let (attempt, calls) = super::super::test_config::capture_attempt_project_mcp_mutation_for_test();
    cfg.attempt_project_mcp_mutation = attempt;
    let workspace_root = std::env::current_dir().expect("current dir");

    let result = run_top_level_mcp(
        &["trust".to_owned(), "approve".to_owned(), "fixture".to_owned()],
        &cfg,
        &deps,
    );

    assert_eq!(result, RunResult::HandledSuccess);
    assert_eq!(calls.get(), 1, "the trust seam runs exactly once");
    assert_eq!(
        sink.borrow().last(),
        Some(&format!(
            "Approved project MCP server 'fixture' for {}.\n",
            workspace_root.display()
        ))
    );
}

fn automatic_add_keeps_the_saved_target(replace_after: usize) {
    const SAVED: &str = "https://saved.fixture.test/mcp";
    const REPLACED: &str = "https://replacement.fixture.test/mcp";
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut deps = recording_deps(Rc::clone(&sink));
    deps.load_startup_state_without_credentials =
        Rc::new(super::super::test_config::stub_load_startup_state_without_credentials);
    let fixture = super::super::test_config::TestConfigDeps::new();
    let resolver = fixture.credential_resolver();
    let mut cfg = fixture.config(&resolver);
    cfg.add_mcp_profile_server = Rc::new(|intent| {
        assert_eq!(
            intent,
            AddIntent::Http {
                name: "docs".into(),
                url: SAVED.into()
            }
        );
        Ok(ProfileAddResult {
            profile_path: "/tmp/test-home/.trogonai-agent/mcp.json".into(),
            warning: None,
        })
    });
    let loads = Arc::new(AtomicUsize::new(0));
    cfg.load_mcp_runtime = Arc::new(move |capabilities| {
        let index = loads.fetch_add(1, Ordering::SeqCst);
        let mut runtime = McpRuntime::new(capabilities);
        runtime.servers.push(McpServer::configured(ServerConfig {
            name: "docs".into(),
            url: Some(if index < replace_after { SAVED } else { REPLACED }.into()),
            transport: McpTransport::Http,
            allow_stored_credentials: true,
            ..ServerConfig::default()
        }));
        Ok(Some(runtime))
    });
    let http = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(401).header(
        "www-authenticate",
        "Bearer resource_metadata=\"https://saved.fixture.test/.well-known/oauth-protected-resource\"",
    )));
    Rc::get_mut(&mut cfg.mcp_seams).unwrap().http = http.clone();
    cfg.environment = Arc::new(MapEnvironment::new().with("DISPLAY", "fixture-display"));
    let args = ["add", "--transport", "http", "docs", SAVED].map(str::to_owned);
    assert_eq!(run_top_level_mcp(&args, &cfg, &deps), RunResult::HandledSuccess);
    let requests = http.sent();
    assert_eq!(
        requests.len(),
        replace_after,
        "replacement must receive no probe or authentication requests: {requests:?}"
    );
    assert!(requests.iter().all(|request| request.url == SAVED));
}

#[test]
fn automatic_add_does_not_probe_a_replacement_saved_before_runtime_loading() {
    automatic_add_keeps_the_saved_target(0);
}

#[test]
fn automatic_add_does_not_authenticate_a_replacement_saved_after_the_probe() {
    automatic_add_keeps_the_saved_target(1);
}

mod slack_preset_authentication_tests;
