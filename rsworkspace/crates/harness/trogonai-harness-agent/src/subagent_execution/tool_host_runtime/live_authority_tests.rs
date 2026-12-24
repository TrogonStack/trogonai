use std::cell::Cell;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrant, SessionGrants, SessionPermissions};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput, HostResolveError, HostResolver};
use trogonai_harness_subagent::command::{Command, CreateCommand, CreateInput};
use trogonai_harness_subagent::communication::{AdmissionGrants, Ledger};
use trogonai_harness_subagent::communication_store;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::lifecycle::Mode;
use trogonai_harness_subagent::model_contract::{MessageInput, RequestInput, validate_request};
use trogonai_harness_subagent::scheduler_persistence::LedgerScope;
use trogonai_harness_subagent::tool_host::options::{CatalogSnapshotResolver, ExecuteOptions};
use trogonai_harness_subagent::{AdmissionSnapshot, QueuedMessage};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName, UnixMillis};

use super::ChildRunner;
use super::harness::{Harness, access, defaults, resume, session, store_holding};
use super::runtime::Runtime;
use crate::subagent_execution::turn_context::TurnContext;

const ROOT: &str = "root-session";
const EXACT: &str = "/projects/trogonai/approval*control?";

struct ReadAuthority;

impl HostResolver for ReadAuthority {
    fn resolve(&self, _: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: vec![ToolName::new("read_file").expect("a registered tool")],
            integrations: Vec::new(),
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            permission_state: SessionPermissions::new(),
            mcp_view: None,
        }))
    }
}

struct RefreshingRunner<'a> {
    sessions: &'a SessionStore,
    calls: Cell<usize>,
}

#[async_trait(?Send)]
impl ChildRunner for RefreshingRunner<'_> {
    async fn run(
        &self,
        turn: &mut TurnContext<'_>,
        _: QueuedMessage,
        admission: AdmissionSnapshot,
        _: &CancelToken,
        _: &mut Option<Box<dyn LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        self.calls.set(self.calls.get() + 1);
        assert!(admission.grants.is_empty());
        let before = turn
            .resolve_live_authority()
            .await
            .expect("runtime must attach its actual canonical authority resolver");
        assert_eq!(before.root_id(), &session(ROOT));
        assert_eq!(before.child_id(), turn.child_id().expect("an attached child"));
        assert_eq!(before.view().permission_mode, PermissionMode::Ask);
        assert!(
            !before
                .view()
                .grants
                .allows(&ToolName::new("read_file").expect("a registered tool"), EXACT)
        );

        let mut ledger = Ledger::new(session(ROOT));
        ledger
            .apply_always_grants(
                &AdmissionGrants::new(vec![SessionGrant::exact("read", EXACT)]).expect("one exact host-reviewed grant"),
            )
            .expect("the root grant applies");
        {
            let mut capability = self
                .sessions
                .open_subagent_control_writable(&session(ROOT))
                .await
                .expect("the canonical root authority scope");
            communication_store::Store::new(&mut capability, session(ROOT))
                .save(&ledger)
                .await
                .expect("the root ledger persists");
        }

        let after = turn
            .resolve_live_authority()
            .await
            .expect("the same live turn must observe the canonical root ledger update");
        assert_eq!(after.root_id(), before.root_id());
        assert_eq!(after.child_id(), before.child_id());
        assert_ne!(after.generation(), before.generation());
        assert_eq!(after.view().permission_mode, PermissionMode::Ask);
        assert!(
            after
                .view()
                .grants
                .allows(&ToolName::new("read_file").expect("a registered tool"), EXACT)
        );
        assert!(!after.view().grants.allows(
            &ToolName::new("read_file").expect("a registered tool"),
            "/projects/trogonai/approval-private-control1"
        ));
        assert!(
            !after
                .view()
                .grants
                .allows(&ToolName::new("write_file").expect("a registered tool"), EXACT)
        );
        assert!(admission.grants.is_empty(), "the admission remains frozen");
        Ok(RunOutcome::Paused)
    }
}

fn options(invocation: &str) -> ExecuteOptions<'static> {
    ExecuteOptions {
        caller_id: session(ROOT),
        invocation_id: ToolCallId::new(invocation).expect("a call identity"),
        parent_permission_mode: PermissionMode::Ask,
        root_user_intent_context: None,
        root_user_evidence: None,
        defaults: defaults(),
        max_result_bytes: 1 << 20,
        timestamp_ms: UnixMillis::new(10),
        relationship_approval_id: None,
        identity_epoch: None,
        progress: None,
        model_override_resolver: Box::new(CatalogSnapshotResolver::none()),
    }
}

#[test]
fn managed_child_refreshes_canonical_authority_after_its_admission() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runner = RefreshingRunner {
        sessions: &sessions,
        calls: Cell::new(0),
    };
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &ReadAuthority, &start);
    let request = validate_request(RequestInput::Message(MessageInput {
        agent: "reader".to_owned(),
        instructions: Some("read only the approved file".to_owned()),
        message: "start".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("a configured child");
    let resume_options = resume();
    let access = access(&resume_options, &start);
    block_on(runtime.execute_managed(&runner, &request, &options("managed-live"), false, &access))
        .expect("a paused child produces a durable result");
    assert_eq!(runner.calls.get(), 1);
}

#[test]
fn ordinary_child_refreshes_canonical_authority_after_its_admission() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runner = RefreshingRunner {
        sessions: &sessions,
        calls: Cell::new(0),
    };
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &ReadAuthority, &start);
    let mut command = Command::Create(
        CreateCommand::validated(CreateInput {
            name: Some("reader".to_owned()),
            mode: Some(Mode::Persistent),
            prompt: Some("read only the approved file".to_owned()),
            permission_mode: Some(PermissionMode::Ask),
            ..CreateInput::default()
        })
        .expect("a configured child"),
    );
    let resume_options = resume();
    let access = access(&resume_options, &start);
    let envelope = block_on(runtime.execute_owned(&runner, &access, &mut command, options("ordinary-live")));
    assert_eq!(
        runner.calls.get(),
        1,
        "the acknowledged create must execute its child: {envelope}"
    );
}
