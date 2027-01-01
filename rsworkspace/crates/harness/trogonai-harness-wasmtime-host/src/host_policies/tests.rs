#[path = "../../tests/support/artifacts.rs"]
mod artifacts;

use super::*;
use crate::component_roles::hook::MultiplexerGrant;
use crate::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use crate::{NativeCapabilityOptions, NativeHostPolicy};
use artifacts::{required_component, required_test_component};
use host_contracts::HostWithStore as _;
use host_lifecycle_hooks::HostWithStore as _;
use host_model_call::HostWithStore as _;
use serde_json::{Value, json};
use trogonai_harness_host::model_call_plugin::fixture;
use trogonai_harness_host::{LineSocket, LineSocketError};
use trogonai_harness_host_native::contract_approver::ContractApproverComponent;
use trogonai_harness_host_native::contract_checker::ContractCheckerComponent;
use trogonai_harness_host_native::model_call_component::ModelCallComponent;
use trogonai_harness_tooling::herdr::Endpoint;
use trogonai_harness_types::contract::{CheckReport, PathChange};
use wasmtime::Store;

type Bridge = HasSelf<HostState>;

#[test]
fn a_guest_cannot_change_the_workspace_add_checks_reset_the_baseline_or_reclaim_an_attempt() -> anyhow::Result<()> {
    let check = |name: &str| -> anyhow::Result<AcceptanceCheck> {
        Ok(AcceptanceCheck::new(
            CheckId::new(name)?,
            vec![name.to_owned()],
            Duration::from_secs(1),
        )?)
    };
    let contract = TaskContract::new(
        ContractId::new("bound")?,
        "Check results",
        vec![check("first")?],
        vec![],
        AttemptBudget::new(1)?,
    )?;
    let root = PathBuf::from("/workspace");
    let mut binding = HostContractBinding {
        contract: contract.clone(),
        root: root.clone(),
        baseline: Baseline::default(),
        remaining: 1,
    };
    let appended = contract.with_check(check("second")?)?;
    assert!(appended.tightens(&contract));
    assert!(binding.verify(&appended, &root).is_err());
    assert!(binding.verify(&contract, &root.join("other")).is_err());
    assert!(binding.verify(&contract, &root).is_ok());
    let altered = Baseline::new(vec![("result".to_owned(), ContentHash::of(b"changed"))]);
    assert!(binding.claim(&altered).is_err());
    assert!(binding.claim(&Baseline::default()).is_ok());
    assert!(binding.claim(&Baseline::default()).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn moving_a_workspace_link_cannot_redirect_the_bound_checker() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let link = directory.path().join("workspace");
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    std::fs::create_dir(&first)?;
    std::fs::create_dir(&second)?;
    std::os::unix::fs::symlink(&first, &link)?;
    let pinned = canonical_workspace(&link)?;
    std::fs::remove_file(&link)?;
    assert!(canonical_workspace(&link).is_err());
    std::os::unix::fs::symlink(&second, &link)?;
    assert_ne!(canonical_workspace(&link)?, pinned);
    assert_eq!(pinned, first.canonicalize()?);
    Ok(())
}

#[tokio::test]
async fn the_model_bridge_sends_only_the_outline_and_aborts_on_traps_or_excerpts() -> anyhow::Result<()> {
    let plugin = ModelCallComponent::from_bytes(fixture::component())?;
    let mut store = Store::new(&crate::engine()?, HostState::denied().with_model_call_component(plugin));
    store
        .run_concurrent(async |accessor| {
            assert!(Bridge::available(accessor).await);
            let before = |call| model_call::BeforeCallInput {
                call: model_call::CallIndex {
                    turn: 1,
                    step: 2,
                    call,
                    attempt: 1,
                },
                shape: model_call::ConversationShape {
                    messages: 4,
                    user_messages: 1,
                    assistant_messages: 1,
                    tool_results: 1,
                    tool_calls: 1,
                    text_bytes: 20,
                },
                excerpts: Vec::new(),
            };
            assert!(matches!(
                Bridge::before_call(accessor, before(10)).await,
                model_call::CallDecision::Append(text) if text == "plugin note"
            ));
            assert!(matches!(
                Bridge::before_call(accessor, before(12)).await,
                model_call::CallDecision::Keep
            ));
            let mut excerpt = before(12);
            excerpt.excerpts.push(model_call::Excerpt {
                role: model_call::ExcerptRole::User,
                text: "private".to_owned(),
            });
            for input in [excerpt, before(3), before(5)] {
                assert!(matches!(
                    Bridge::before_call(accessor, input).await,
                    model_call::CallDecision::Abort
                ));
            }
            let after = model_call::AfterCallInput {
                call: before(10).call,
                model: "local/model".to_owned(),
                usage: model_call::Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(3),
                },
                replaced: true,
                reply_tool_calls: 0,
            };
            assert_eq!(
                Bridge::after_call(accessor, after.clone()).await.as_deref(),
                Some("replaced")
            );
            let trapped = model_call::AfterCallInput {
                call: before(5).call,
                ..after
            };
            assert!(Bridge::after_call(accessor, trapped).await.is_none());
            accessor.with(|mut access| access.get().model_call = None);
            assert!(!Bridge::available(accessor).await);
            assert!(matches!(
                Bridge::before_call(accessor, before(10)).await,
                model_call::CallDecision::Abort
            ));
        })
        .await?;
    Ok(())
}

fn approved_contract() -> anyhow::Result<TaskContract> {
    contract_with_timeout(Duration::from_millis(2500))
}

fn contract_with_timeout(timeout: Duration) -> anyhow::Result<TaskContract> {
    Ok(TaskContract::new(
        ContractId::new("bound")?,
        "Check results",
        vec![AcceptanceCheck::new(
            CheckId::new("unit")?,
            vec!["cargo".into(), "--version".into()],
            timeout,
        )?],
        vec![ProtectedPattern::new("src/**")?],
        AttemptBudget::new(1)?,
    )?)
}

#[tokio::test]
async fn a_fractional_millisecond_timeout_is_rejected_before_requesting_a_checker() -> anyhow::Result<()> {
    let mut state = HostState::denied();
    let result = state
        .bind_host_contract(contract_with_timeout(Duration::from_micros(1500))?)
        .await;
    assert!(
        matches!(&result, Err(CheckerError::Failed(reason)) if reason.contains("millisecond")),
        "{result:?}"
    );
    assert!(state.contract_binding.is_none());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires the built contract components")]
#[tokio::test]
async fn only_the_approved_command_can_fetch_the_pinned_baseline() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().to_string_lossy().into_owned();
    let capabilities = NativeCapabilityOptions::default().with_workspace_info(WorkspaceInfo {
        root: path.clone(),
        cwd: path,
        home: String::new(),
        git_available: false,
        ephemeral: true,
        permission: CommandPermission::Prompt,
    });
    let checker = ContractCheckerComponent::from_file(&required_component("trogonai-contract-checker.wasm"))?;
    let approver = ContractApproverComponent::from_file(&required_component("trogonai-contract-approver.wasm"))?;
    let mut state = HostState::with_policy(NativeHostPolicy::new(capabilities))
        .with_contract_checker_component(checker)
        .with_contract_approver_component(approver);
    let protected = root.path().join("src/main.rs");
    std::fs::create_dir(root.path().join("src"))?;
    std::fs::write(&protected, "pinned")?;
    let contract = approved_contract()?;
    let baseline = Baseline::new(vec![("src/main.rs".to_owned(), ContentHash::of(b"pinned"))]);
    state.bind_host_contract(contract.clone()).await?;
    std::fs::write(&protected, "modified")?;
    let mut store = Store::new(&crate::engine()?, state);
    store.run_concurrent(async |accessor| {
        let approved = Bridge::active(accessor).await.expect("bound contract");
        assert_eq!(contract_in(approved.clone()).unwrap(), contract);
        let pinned = Bridge::take_baseline(accessor, approved.clone()).await.unwrap();
        assert_eq!(baseline_in(pinned.clone()).unwrap(), baseline);
        let mut altered = approved.clone();
        altered.checks[0].args = vec!["run".into()];
        assert!(matches!(
            Bridge::take_baseline(accessor, altered).await,
            Err(contract::CheckerError::Failed(reason)) if reason.contains("differs")
        ));
        let verdict = Bridge::evaluate(accessor, approved.clone(), pinned.clone()).await.unwrap();
        assert!(matches!(verdict, contract::Verdict::Tampered(changes)
            if changes.len() == 1 && changes[0].path == "src/main.rs" && matches!(changes[0].kind, contract::PathChangeKind::Modified)));
        assert!(matches!(
            Bridge::evaluate(accessor, approved, pinned).await,
            Err(contract::CheckerError::Failed(reason)) if reason.contains("exhausted")
        ));
    }).await?;
    let mut unapproved = contract_out(&contract);
    unapproved.checks[0].program = "unapproved".into();
    assert!(
        matches!(store.data_mut().bind_host_contract(contract_in(unapproved)?).await,
        Err(CheckerError::Failed(reason)) if reason.contains("unapproved"))
    );
    assert!(store.data().contract_binding.is_none());
    store
        .run_concurrent(async |accessor| {
            assert!(Bridge::active(accessor).await.is_none());
            assert!(matches!(
                Bridge::take_baseline(accessor, contract_out(&contract)).await,
                Err(contract::CheckerError::Failed(reason)) if reason.contains("no host-bound contract")
            ));
        })
        .await?;
    let unavailable = ContractApproverComponent::from_bytes(wat::parse_str("(component)")?)?;
    let mut state = store.into_data().with_contract_approver_component(unavailable);
    assert!(matches!(
        state.bind_host_contract(contract).await,
        Err(CheckerError::Failed(reason)) if reason.contains("did not answer")
    ));
    assert!(state.contract_binding.is_none());
    Ok(())
}

#[test]
fn contracts_and_baselines_are_revalidated_on_the_way_back_from_the_guest() -> anyhow::Result<()> {
    let request = contract_out(&approved_contract()?);
    let invalid: [fn(&mut contract::Contract); 6] = [
        |input| input.id.clear(),
        |input| input.checks[0].id.clear(),
        |input| input.checks[0].timeout_millis = 0,
        |input| input.protected[0].clear(),
        |input| input.max_attempts = 0,
        |input| input.goal.clear(),
    ];
    for change in invalid {
        let mut malformed = request.clone();
        change(&mut malformed);
        assert!(matches!(contract_in(malformed), Err(CheckerError::Failed(_))));
    }
    let baseline = contract::Baseline {
        files: vec![contract::ProtectedFile {
            path: "src/main.rs".into(),
            sha256: "invalid".into(),
        }],
    };
    assert!(matches!(baseline_in(baseline), Err(CheckerError::Failed(reason)) if reason.contains("digest")));
    Ok(())
}

#[test]
fn check_verdicts_keep_the_identifiers_diagnostics_and_protected_path_changes() -> anyhow::Result<()> {
    let check = CheckId::new("unit")?;
    assert!(matches!(
        verdict_out(ContractVerdict::Met { passed: vec![check.clone()] }),
        contract::Verdict::Met(ids) if ids == ["unit"]
    ));
    let reports = vec![
        CheckReport::new(check, CheckOutcome::Passed),
        CheckReport::new(
            CheckId::new("lint")?,
            CheckOutcome::Failed {
                code: Some(1),
                tail: "warning".into(),
            },
        ),
        CheckReport::new(
            CheckId::new("build")?,
            CheckOutcome::TimedOut {
                tail: "building".into(),
            },
        ),
        CheckReport::new(
            CheckId::new("missing")?,
            CheckOutcome::Unavailable {
                reason: "not found".into(),
            },
        ),
    ];
    let contract::Verdict::Unmet(reports) = verdict_out(ContractVerdict::Unmet { reports }) else {
        anyhow::bail!("expected check reports")
    };
    assert_eq!(
        reports.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["unit", "lint", "build", "missing"]
    );
    assert!(matches!(reports[0].outcome, contract::CheckOutcome::Passed));
    assert!(
        matches!(&reports[1].outcome, contract::CheckOutcome::Failed(failure) if failure.code == Some(1) && failure.tail == "warning")
    );
    assert!(matches!(&reports[2].outcome, contract::CheckOutcome::TimedOut(tail) if tail == "building"));
    assert!(matches!(&reports[3].outcome, contract::CheckOutcome::Unavailable(reason) if reason == "not found"));
    let changes = vec![
        PathChange::new("added", PathChangeKind::Added),
        PathChange::new("modified", PathChangeKind::Modified),
        PathChange::new("removed", PathChangeKind::Removed),
    ];
    let contract::Verdict::Tampered(changes) = verdict_out(ContractVerdict::Tampered { changes }) else {
        anyhow::bail!("expected tampering")
    };
    assert_eq!(
        changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
        ["added", "modified", "removed"]
    );
    assert!(matches!(changes[0].kind, contract::PathChangeKind::Added));
    assert!(matches!(changes[1].kind, contract::PathChangeKind::Modified));
    assert!(matches!(changes[2].kind, contract::PathChangeKind::Removed));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires the built reference hook")]
#[tokio::test]
async fn the_lifecycle_bridge_only_dispatches_registered_events() -> anyhow::Result<()> {
    let engine = crate::engine()?;
    let hook = HookComponent::load(
        &engine,
        required_component("trogonai-reference-hook.wasm"),
        Default::default(),
        CancelToken::new(),
        None,
    )
    .await?;
    let state = HostState::denied().with_lifecycle_hooks(HostLifecycleHooks::new(vec![hook])?);
    let mut store = Store::new(&engine, state);
    store.run_concurrent(async |accessor| {
        let registrations = Bridge::registrations(accessor).await;
        assert_eq!(registrations.len(), 1);
        assert_eq!(registrations[0].name, "reference-first");
        let invocation = hook::Invocation {
            scope: hook::Scope {
                kind: hook::ScopeKind::Ask, workspace_root: "/workspace".into(), session: None,
            },
            turn: Some(1),
        };
        let start = hook::TurnStartInput { invocation: invocation.clone() };
        assert!(Bridge::turn_start(accessor, 0, start).await.is_err());
        let request = hook::PrepareRequestInput {
            invocation: invocation.clone(), model: "local/model".into(), system_prompt: "system".into(), turn_guidance: "guide".into(),
        };
        assert!(Bridge::prepare_request(accessor, 1, request.clone()).await.is_err());
        let rejected = hook::PrepareRequestInput { turn_guidance: "fail".into(), ..request.clone() };
        assert!(matches!(Bridge::prepare_request(accessor, 0, rejected).await,
            Err(hook::HandlerError::Failed(reason)) if reason == "host lifecycle hook failed"));
        assert!(matches!(Bridge::prepare_request(accessor, 0, request).await,
            Ok(hook::PrepareRequestAction::Replace(instructions)) if instructions.system_prompt.as_deref() == Some("system +first")));
        let tool = hook::PreToolUseInput {
            invocation: invocation.clone(), step: 1, call_id: "id".into(), tool: "block".into(), arguments_json: "{}".into(),
        };
        let rejected = hook::PreToolUseInput { tool: "fail".into(), ..tool.clone() };
        assert!(matches!(Bridge::pre_tool_use(accessor, 0, rejected).await,
            Err(hook::HandlerError::Failed(reason)) if reason == "host lifecycle hook failed"));
        assert!(matches!(Bridge::pre_tool_use(accessor, 0, tool).await,
            Ok(hook::PreToolUseAction::Block(reason)) if reason == "reference block"));
        let stop = hook::StopInput {
            invocation: invocation.clone(), step: 1, assistant_text: "continue".into(),
            provider_disposition: hook::Disposition::Completed, can_continue: true,
        };
        let rejected = hook::StopInput { assistant_text: "fail".into(), ..stop.clone() };
        assert!(matches!(Bridge::stop(accessor, 0, rejected).await,
            Err(hook::HandlerError::Failed(reason)) if reason == "host lifecycle hook failed"));
        assert!(matches!(Bridge::stop(accessor, 0, stop).await,
            Ok(hook::StopAction::ContinueOnce(context)) if context == "first context"));
        let question = hook::AttentionRequiredInput { invocation: invocation.clone(), kind: hook::AttentionKind::Question };
        assert!(matches!(Bridge::attention_required(accessor, 0, question).await,
            Err(hook::HandlerError::Failed(reason)) if reason == "host lifecycle hook failed"));
        let attention = hook::AttentionRequiredInput { invocation: invocation.clone(), kind: hook::AttentionKind::Permission };
        assert!(Bridge::attention_required(accessor, 0, attention).await.is_ok());
        let end = hook::PostTurnEndInput {
            invocation, outcome: hook::TurnPresentationOutcome::Failed, provider_disposition: None,
        };
        assert!(matches!(Bridge::post_turn_end(accessor, 0, end).await,
            Err(hook::HandlerError::Failed(reason)) if reason == "host lifecycle hook failed"));
    }).await?;
    Ok(())
}

#[derive(Default)]
struct StatusReports {
    lines: std::sync::Mutex<Vec<Value>>,
}

#[async_trait::async_trait]
impl LineSocket for StatusReports {
    async fn exchange(&self, path: &std::path::Path, line: &str, _: Duration) -> Result<(), LineSocketError> {
        assert_eq!(path, std::path::Path::new("/status.sock"));
        self.lines.lock().unwrap().push(serde_json::from_str(line).unwrap());
        Ok(())
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires the built status hook")]
#[tokio::test]
async fn a_status_hook_reports_session_and_turn_boundaries_only_with_a_grant() -> anyhow::Result<()> {
    let engine = crate::engine()?;
    let path = required_test_component("trogonai-reference-hook-status.wasm");
    let reports = Arc::new(StatusReports::default());
    let endpoint = Endpoint::new(None, Some("/status.sock"), Some("w1:p1")).unwrap();
    let grant = MultiplexerGrant::new(endpoint, Arc::clone(&reports) as Arc<dyn LineSocket>);
    for selected in [None, Some(grant)] {
        let granted = selected.is_some();
        let hook = HookComponent::load(&engine, &path, Default::default(), CancelToken::new(), selected).await?;
        let state = HostState::denied().with_lifecycle_hooks(HostLifecycleHooks::new(vec![hook])?);
        let mut store = Store::new(&engine, state);
        store.run_concurrent(async |accessor| {
            let registrations = Bridge::registrations(accessor).await;
            assert_eq!(registrations[0].name, "reference-status");
            let invocation = |turn| hook::Invocation {
                scope: hook::Scope {
                    kind: hook::ScopeKind::Interactive,
                    workspace_root: "/workspace".into(),
                    session: Some("held".into()),
                },
                turn,
            };
            let start = hook::SessionStartInput { invocation: invocation(None), resumable: true };
            let turn = hook::TurnStartInput { invocation: invocation(Some(7)) };
            let end = hook::SessionEndInput { invocation: invocation(None) };
            assert!(Bridge::session_start(accessor, 1, start.clone()).await.is_err());
            let answers = [
                Bridge::session_start(accessor, 0, start).await,
                Bridge::turn_start(accessor, 0, turn).await,
                Bridge::session_end(accessor, 0, end).await,
            ];
            for answer in answers {
                if granted {
                    answer.expect("the status observer was granted the recording socket");
                } else {
                    assert!(matches!(answer, Err(hook::HandlerError::Failed(reason)) if reason == "host lifecycle hook failed"));
                }
            }
        }).await?;
        if !granted {
            assert!(reports.lines.lock().unwrap().is_empty());
        }
    }
    assert_eq!(
        *reports.lines.lock().unwrap(),
        [
            json!({"event":"session-start", "session":"held", "turn":null, "resumable":true}),
            json!({"event":"turn-start", "session":"held", "turn":7, "resumable":null}),
            json!({"event":"session-end", "session":"held", "turn":null, "resumable":null}),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn no_checker_or_workspace_means_no_contract_or_baseline() -> anyhow::Result<()> {
    let contract = approved_contract()?;
    let mut state = HostState::denied();
    assert!(matches!(
        state.bind_host_contract(contract.clone()).await,
        Err(CheckerError::Failed(reason)) if reason.contains("no contract checker")
    ));
    let mut store = Store::new(&crate::engine()?, state);
    store
        .run_concurrent(async |accessor| {
            let request = contract_out(&contract);
            assert!(matches!(
                Bridge::evaluate(accessor, request.clone(), baseline_out(Baseline::default())).await,
                Err(contract::CheckerError::Failed(reason)) if reason.contains("no contract checker")
            ));
            assert!(matches!(
                Bridge::take_baseline(accessor, request).await,
                Err(contract::CheckerError::Failed(reason)) if reason.contains("no workspace")
            ));
        })
        .await?;
    let checker = ContractCheckerComponent::from_bytes(wat::parse_str("(component)")?)?;
    let mut state = store.into_data().with_contract_checker_component(checker);
    assert!(matches!(
        state.bind_host_contract(contract).await,
        Err(CheckerError::Failed(reason)) if reason.contains("no workspace")
    ));
    assert!(state.contract_binding.is_none());
    Ok(())
}
