//! Model-driven configured tool roles through the production terminal.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]
use super::{support, terminal_tools_ui};
use async_trait::async_trait;
use futures_util::{FutureExt, stream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use terminal_tools_ui::{Keys, Screen, ScriptedTerminal};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{
    FinishReason, Message, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostStores, NativeCapabilityOptions, NativeToolRoles, ToolComponentPath,
    run_terminal_with_state,
};

#[derive(Clone, Copy, Debug)]
enum Role {
    Read,
    Grep,
    Glob,
    Write,
    Edit,
    Process,
    Pty,
    Desktop,
    HttpDenied,
}
impl Role {
    fn artifact(self) -> &'static str {
        match self {
            Self::Read => "trogonai-workspace-read-tool.wasm",
            Self::Grep => "trogonai-grep-tool.wasm",
            Self::Glob => "trogonai-glob-tool.wasm",
            Self::Write => "trogonai-write-tool.wasm",
            Self::Edit => "trogonai-edit-tool.wasm",
            Self::Process => "trogonai-process-tool.wasm",
            Self::Pty => "trogonai-pty-tool.wasm",
            Self::Desktop => "trogonai-desktop-tool.wasm",
            Self::HttpDenied => "trogonai-http-tool.wasm",
        }
    }
    fn tool(self) -> &'static str {
        match self {
            Self::Read => "read_file",
            Self::Grep => "grep_files",
            Self::Glob => "glob_files",
            Self::Write => "write_file",
            Self::Edit => "edit_file",
            Self::Process => "workspace_execute",
            Self::Pty => "terminal_run",
            Self::Desktop => "open_file",
            Self::HttpDenied => "web_fetch",
        }
    }
    fn args(self) -> serde_json::Value {
        match self {
            Self::Read => serde_json::json!({"path":"control.txt"}),
            Self::Grep => serde_json::json!({"pattern":"TERMINAL_ROLE_CONTROL","path":"."}),
            Self::Glob => serde_json::json!({"pattern":"*.txt","path":"."}),
            Self::Write => {
                serde_json::json!({"path":"result.txt","content":"TERMINAL_ROLE_WRITTEN"})
            }
            Self::Edit => {
                serde_json::json!({"path":"control.txt","old_string":"CONTROL","new_string":"EDITED"})
            }
            Self::Process | Self::Pty => {
                serde_json::json!({"command":"printf 'one\n' >> effects.txt; printf TERMINAL_ROLE_PROCESS"})
            }
            Self::Desktop => serde_json::json!({"path":"control.txt"}),
            Self::HttpDenied => unreachable!("HTTP fixture supplies its admitted endpoint"),
        }
    }
    fn mutation(self) -> bool {
        matches!(self, Self::Write | Self::Edit)
    }
}
#[derive(Clone, Copy, Debug)]
enum Decision {
    Allow,
    Deny,
    Cancel,
    Stale,
    /// Auto mode writes inside the workspace without asking anyone.
    AutoRule,
    /// Auto mode puts a sensitive write to the reviewer, which clears it.
    AutoReviewed,
    /// Auto mode admits a workspace write by rule, and the host refuses to
    /// commit on that approval.
    AutoVetoed,
}
impl Decision {
    /// Whether the journey runs in auto mode with nobody asked.
    const fn unattended(self) -> bool {
        matches!(self, Self::AutoRule | Self::AutoReviewed | Self::AutoVetoed)
    }
    /// Whether the configured component runs the call.
    const fn dispatches(self) -> bool {
        matches!(self, Self::Allow | Self::AutoRule | Self::AutoReviewed)
    }
}
/// Where a sensitive write lands: the ladder puts it to the reviewer.
const SENSITIVE_TARGET: &str = ".bashrc";

struct Provider {
    role: Role,
    endpoint: String,
    decision: Decision,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
    /// Automatic permission reviews, kept apart from the turns this script answers.
    reviews: Arc<Mutex<Vec<ProviderRequest>>>,
}
#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        if support::automatic_review::is_review(&request) {
            self.reviews.lock().unwrap().push(request);
            return Ok(if matches!(self.decision, Decision::AutoReviewed) {
                support::automatic_review::allowing_verdict()
            } else {
                support::automatic_review::cautious_verdict()
            });
        }
        let mut requests = self.requests.lock().unwrap();
        requests.push(request);
        let completion = if requests.len() == 1 {
            assert_eq!(
                requests[0]
                    .tools
                    .iter()
                    .filter(|tool| tool.name.as_str() == self.role.tool())
                    .count(),
                1,
                "configured role must be registered exactly once"
            );
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("terminal-role-call").unwrap(),
                    ToolName::new(self.role.tool()).unwrap(),
                    (if matches!(self.role, Role::HttpDenied) {
                        serde_json::json!({"url":self.endpoint})
                    } else if matches!(self.decision, Decision::AutoReviewed) {
                        serde_json::json!({"path":SENSITIVE_TARGET,"content":"TERMINAL_ROLE_WRITTEN"})
                    } else {
                        self.role.args()
                    })
                    .to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            }
        } else {
            assert_eq!(requests.len(), 2, "a role call must not duplicate provider work");
            let results: Vec<_> = requests[1]
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        ..
                    } if tool_call_id.as_str() == "terminal-role-call" => Some((content, status)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 1, "exactly one role completion");
            assert_eq!(
                *results[0].1,
                if matches!(self.decision, Decision::Stale) {
                    ToolStatus::Error
                } else if matches!(self.role, Role::HttpDenied)
                    || matches!(self.decision, Decision::Deny | Decision::AutoVetoed)
                {
                    ToolStatus::Denied
                } else {
                    ToolStatus::Success
                },
                "configured role must reach its real result: {}",
                results[0].0
            );
            if matches!(self.decision, Decision::Allow) {
                match self.role {
                    Role::Read => assert!(results[0].0.contains("TERMINAL_ROLE_CONTROL")),
                    Role::Grep | Role::Glob => assert!(results[0].0.contains("control.txt")),
                    Role::Process | Role::Pty => {
                        assert!(results[0].0.contains("TERMINAL_ROLE_PROCESS"))
                    }
                    _ => {}
                }
            }
            ProviderCompletion {
                content: Some("TERMINAL_ROLE_DONE".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}
struct Opens(Mutex<Vec<String>>);
#[async_trait]
impl trogonai_harness_host::UrlOpener for Opens {
    async fn launch(&self, target: &str) -> trogonai_harness_host::LaunchOutcome {
        self.0.lock().unwrap().push(target.to_owned());
        trogonai_harness_host::LaunchOutcome::Opened
    }
}
async fn journey(role: Role) -> anyhow::Result<()> {
    journey_with(role, Decision::Allow).await
}
async fn journey_with(role: Role, decision: Decision) -> anyhow::Result<()> {
    let _admission = terminal_tools_ui::terminal_journey_permit().await;
    let artifact = super::terminal_artifact();
    let role_artifact = if let Some(directory) = std::env::var_os("TROGONAI_AGENT_TERMINAL_PARITY_ROLES_DIR") {
        let path = std::path::PathBuf::from(directory).join(role.artifact());
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        support::verify_provenance_at(&path, role.artifact(), root);
        path
    } else {
        support::required_component(role.artifact()).expect("role required")
    };
    let root = std::env::temp_dir().join(format!(
        "trogonai-terminal-role-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    std::fs::write(root.join("control.txt"), "TERMINAL_ROLE_CONTROL")?;
    let process = trogonai_harness_wasmtime_host::process_service::ProcessAdmission {
        environment: trogonai_harness_wasmtime_host::process_service::HostEnvironment::from_environment(
            &trogonai_harness_host::NoEnvironment,
        ),
        limits: Default::default(),
    };
    let pty = trogonai_harness_wasmtime_host::pty_service::PtyAdmission {
        environment: process.environment.clone(),
        limits: Default::default(),
    };
    let opens = Arc::new(Opens(Mutex::new(Vec::new())));
    let desktop = trogonai_harness_wasmtime_host::desktop_service::DesktopAdmission {
        opener: opens.clone(),
        home: None,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://127.0.0.1:{}/page", listener.local_addr()?.port());
    let network = trogonai_harness_wasmtime_host::NetworkGrant::to_hosts(["127.0.0.1"]);
    let roles = Arc::new(
        NativeToolRoles::load_admitted(
            &[ToolComponentPath::new(role_artifact)?],
            Some(&root),
            matches!(role, Role::Process).then_some(&process),
            matches!(role, Role::HttpDenied).then_some(&network),
            matches!(role, Role::Pty).then_some(&pty),
            matches!(role, Role::Desktop).then_some(&desktop),
        )
        .await?,
    );
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let reviews = Arc::new(Mutex::new(Vec::new()));
    let wasi = wasmtime_wasi::WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(roles)
        .with_workspace_info(WorkspaceInfo {
            root: root.to_string_lossy().into_owned(),
            cwd: root.to_string_lossy().into_owned(),
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: true,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    capabilities.check_tool_roles()?;
    let role_calls = Arc::new(Mutex::new(Vec::new()));
    struct Trace {
        calls: Arc<Mutex<Vec<(String, String)>>>,
        root: std::path::PathBuf,
    }
    impl Drop for Trace {
        fn drop(&mut self) {
            eprintln!(
                "configured component dispatches={:?}; result_file={:?}; control={:?}; process_effect={:?}",
                *self.calls.lock().unwrap(),
                std::fs::read_to_string(self.root.join("result.txt")),
                std::fs::read_to_string(self.root.join("control.txt")),
                std::fs::read_to_string(self.root.join("effects.txt"))
            );
        }
    }
    let _trace = Trace {
        calls: role_calls.clone(),
        root: root.clone(),
    };
    let approvals = Arc::new(Mutex::new(Vec::new()));
    let policy = super::terminal_parity_policy::CountingPolicy {
        inner: trogonai_harness_wasmtime_host::NativeHostPolicy::new(capabilities),
        calls: role_calls.clone(),
        approvals: approvals.clone(),
        refuses_approvals: matches!(decision, Decision::AutoVetoed),
    };
    let state = super::terminal_parity_policy::state(policy, HostStores::in_memory(), wasi).with_provider_service(
        support::host_provider_service(Arc::new(Provider {
            role,
            endpoint,
            decision,
            requests: requests.clone(),
            reviews: reviews.clone(),
        })),
    );
    let run = run_terminal_with_state(&artifact, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        if role.mutation() && !decision.unattended() {
            // Auto mode settles a workspace write itself; asking the person
            // about one needs ask mode.
            keys.press(b"/permissions ask\r");
            screen.wait_for(|text| text.contains("permissions: ask")).await?;
        }
        keys.press(b"perform the configured role\r");
        if decision.unattended() {
            screen.wait_for(|text| text.contains("TERMINAL_ROLE_DONE")).await?;
            assert!(
                !screen.text().contains("Apply this change?"),
                "nobody is asked about an unattended write"
            );
            let reviewed = reviewed_role_calls(&reviews.lock().unwrap());
            let approved = approvals.lock().unwrap().clone();
            if matches!(decision, Decision::AutoVetoed) {
                // The host's refusal is a refusal, not a failure: the row says
                // so, and nothing is written.
                let text = screen.text();
                assert!(
                    text.contains("Denied") && !text.contains("Failed"),
                    "a host veto closes the row as Denied: {text}"
                );
                assert!(!root.join("result.txt").exists(), "the vetoed write has no effect");
                assert!(reviewed.is_empty(), "a plain workspace write is not reviewed");
                assert_eq!(
                    approved,
                    [trogonai_harness_contracts::MutationApprover::Rule],
                    "the host was offered the rule's approval, and refused it"
                );
                keys.press(&[4]);
                return Ok::<(), anyhow::Error>(());
            }
            let written = if matches!(decision, Decision::AutoReviewed) {
                SENSITIVE_TARGET
            } else {
                "result.txt"
            };
            assert_eq!(std::fs::read_to_string(root.join(written))?, "TERMINAL_ROLE_WRITTEN");
            if matches!(decision, Decision::AutoReviewed) {
                assert_eq!(reviewed, [role.tool()], "the sensitive write was reviewed");
                assert!(
                    matches!(
                        approved.as_slice(),
                        [trogonai_harness_contracts::MutationApprover::Reviewer { .. }]
                    ),
                    "the host is told the reviewer approved it: {approved:?}"
                );
            } else {
                assert!(reviewed.is_empty(), "a plain workspace write is not reviewed");
                assert_eq!(
                    approved,
                    [trogonai_harness_contracts::MutationApprover::Rule],
                    "the host is told no person was asked"
                );
            }
            keys.press(&[4]);
            return Ok::<(), anyhow::Error>(());
        }
        screen
            .wait_for(|text| {
                if role.mutation() {
                    text.contains("Apply this change?")
                } else {
                    text.contains("1. Confirm")
                }
            })
            .await?;
        assert_eq!(
            requests.lock().unwrap().len(),
            1,
            "approval precedes provider continuation"
        );
        {
            // A change to a file is asked about in ask mode, so no reviewer sees it; every other
            // role is put to the automatic reviewer first, which leaves it to the person.
            let reviewed = reviewed_role_calls(&reviews.lock().unwrap());
            if role.mutation() {
                assert!(reviewed.is_empty(), "ask mode puts no change to the reviewer");
            } else {
                assert_eq!(reviewed, [role.tool()], "auto mode reviews the role call before asking");
            }
        }
        assert!(
            role_calls.lock().unwrap().is_empty(),
            "configured component is not invoked before approval"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("control.txt"))?,
            "TERMINAL_ROLE_CONTROL"
        );
        assert!(!root.join("result.txt").exists(), "no mutation before approval");
        assert!(!root.join("effects.txt").exists());
        assert!(opens.0.lock().unwrap().is_empty());
        if matches!(decision, Decision::Stale) {
            std::fs::write(
                root.join(if matches!(role, Role::Write) {
                    "result.txt"
                } else {
                    "control.txt"
                }),
                "EXTERNAL_AFTER_PREVIEW",
            )?;
        }
        match decision {
            Decision::Allow | Decision::Stale => keys.press(b"1"),
            Decision::Deny => keys.press(b"3"),
            Decision::Cancel => keys.press(&[3]),
            Decision::AutoRule | Decision::AutoReviewed | Decision::AutoVetoed => {
                unreachable!("an unattended journey returned before any prompt")
            }
        }
        screen
            .wait_for(|text| {
                text.contains(if matches!(decision, Decision::Cancel) {
                    "cancelled"
                } else {
                    "TERMINAL_ROLE_DONE"
                })
            })
            .await?;
        assert_eq!(
            std::fs::read_to_string(root.join("control.txt"))?,
            if matches!(decision, Decision::Stale) && matches!(role, Role::Edit) {
                "EXTERNAL_AFTER_PREVIEW"
            } else if matches!(decision, Decision::Allow) && matches!(role, Role::Edit) {
                "TERMINAL_ROLE_EDITED"
            } else {
                "TERMINAL_ROLE_CONTROL"
            }
        );
        if matches!(role, Role::Write) && matches!(decision, Decision::Allow | Decision::Stale) {
            assert_eq!(
                std::fs::read_to_string(root.join("result.txt"))?,
                if matches!(decision, Decision::Allow) {
                    "TERMINAL_ROLE_WRITTEN"
                } else {
                    "EXTERNAL_AFTER_PREVIEW"
                }
            );
        } else {
            assert!(!root.join("result.txt").exists());
        }
        if role.mutation() {
            assert_eq!(
                *approvals.lock().unwrap(),
                if matches!(decision, Decision::Allow | Decision::Stale) {
                    vec![trogonai_harness_contracts::MutationApprover::PersonOnce]
                } else {
                    vec![]
                },
                "the host is told the person approved, and only when they did"
            );
        }
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (ran, person) =
        tokio::time::timeout(Duration::from_secs(40), async { tokio::join!(run, person) })
            .await
            .map_err(|_| anyhow::anyhow!("terminal role {role:?} timed out: admitted configured dispatches={:?}; result_exists={}; control={:?}; screen={}", *role_calls.lock().unwrap(),root.join("result.txt").exists(),std::fs::read_to_string(root.join("control.txt")),screen.text()))?;
    person.map_err(|error| anyhow::anyhow!("{error}: {}", screen.text()))?;
    ran?;
    assert_eq!(
        requests.lock().unwrap().len(),
        if matches!(decision, Decision::Cancel) { 1 } else { 2 }
    );
    if matches!(role, Role::Process | Role::Pty) {
        assert_eq!(
            std::fs::read_to_string(root.join("effects.txt"))?,
            "one\n",
            "one actual process effect"
        );
    }
    if matches!(role, Role::Desktop) {
        assert_eq!(
            *opens.0.lock().unwrap(),
            [root.join("control.txt").to_string_lossy().into_owned()],
            "one admitted desktop effect"
        );
    }
    assert!(
        listener.accept().now_or_never().is_none(),
        "native HTTPS-only refusal must make zero network connections"
    );
    assert_eq!(
        *role_calls.lock().unwrap(),
        if decision.dispatches() {
            vec![(role.tool().to_owned(), "terminal-role-call".to_owned())]
        } else {
            vec![]
        },
        "actual configured component dispatch count; denied, cancelled, stale calls have no effect"
    );
    Ok(())
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_workspace_read_role() -> anyhow::Result<()> {
    journey(Role::Read).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_grep_role() -> anyhow::Result<()> {
    journey(Role::Grep).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_glob_role() -> anyhow::Result<()> {
    journey(Role::Glob).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_write_role_without_native_file_grant() -> anyhow::Result<()> {
    journey(Role::Write).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_edit_role_without_native_file_grant() -> anyhow::Result<()> {
    journey(Role::Edit).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_process_role_once() -> anyhow::Result<()> {
    journey(Role::Process).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_one_shot_pty_role_once() -> anyhow::Result<()> {
    journey(Role::Pty).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_uses_the_configured_desktop_role_once() -> anyhow::Result<()> {
    journey(Role::Desktop).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_configured_http_role_keeps_the_native_https_only_boundary() -> anyhow::Result<()> {
    journey(Role::HttpDenied).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_configured_write_role_deny_has_zero_invocations_or_effects() -> anyhow::Result<()> {
    journey_with(Role::Write, Decision::Deny).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_configured_mutation_cancel_has_zero_invocations_or_effects() -> anyhow::Result<()> {
    journey_with(Role::Write, Decision::Cancel).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_configured_write_role_refuses_a_target_created_after_its_preview() -> anyhow::Result<()> {
    journey_with(Role::Write, Decision::Stale).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_configured_edit_role_refuses_content_changed_after_its_preview() -> anyhow::Result<()> {
    journey_with(Role::Edit, Decision::Stale).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_auto_mode_writes_inside_the_workspace_without_asking() -> anyhow::Result<()> {
    journey_with(Role::Write, Decision::AutoRule).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_auto_mode_writes_a_sensitive_file_the_reviewer_clears() -> anyhow::Result<()> {
    journey_with(Role::Write, Decision::AutoReviewed).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_reports_a_host_veto_of_an_auto_write_as_denied() -> anyhow::Result<()> {
    journey_with(Role::Write, Decision::AutoVetoed).await
}

/// The names of the role's call that the automatic reviewer was shown.
fn reviewed_role_calls(reviews: &[ProviderRequest]) -> Vec<String> {
    reviews
        .iter()
        .flat_map(support::automatic_review::reviewed_calls)
        .filter(|call| call.id.as_str() == "terminal-role-call")
        .map(|call| call.name.as_str().to_owned())
        .collect()
}
