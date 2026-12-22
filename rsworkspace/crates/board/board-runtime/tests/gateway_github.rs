#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Result, anyhow};
use async_nats::jetstream::consumer::{PullConsumer, pull};
use board_domain::board::{
    AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorKey, ConnectorSourceBinding,
    ConnectorSourceChange, ConnectorSyncGrant, ExternalChannel, Grant, Grantee, Permission, Principal,
};
use board_domain::gateway_ingress::{GatewayIntegration, ProviderLocation};
use board_domain::issue::{Issue, IssueStatus};
use board_domain::issue_form::{IssueForm, Submission, TriageRoutingRule, TriageSettings};
use board_domain::workflow::WorkflowIntent;
use board_domain::workflow_step::{WorkflowBaseStatus, WorkflowStepId};
use board_runtime::feed::{EventFilter, Feed, FeedPayload};
use board_runtime::gateway_ingress::github::{
    GitHubChangeAction, GitHubCommand, GitHubCommandExecutor, GitHubTranslator, GitHubVersion,
};
use board_runtime::gateway_ingress::{
    GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor, GatewayDelivery, GatewayDeliveryId,
    GatewayFailure, GatewayIdentityResolver, GatewayIngress, GatewayIngressConfig, GatewayStreamBinding,
    GatewayTranslator, TranslatedCommand,
};
use board_runtime::inbox::{InboxReadOptions, now_ms};
use board_runtime::issue_relationships::BoardCallers;
use board_runtime::issues::triage::AcceptTriage;
use board_runtime::projects::{MembershipRequest, NewProject};
use board_runtime::pull_watchers::SyncRegistration;
use board_runtime::test_support::Server;
use board_runtime::{
    Store,
    access::Caller,
    github_automation::{
        AuditOutcome, AutomationRule, GITHUB_AUTOMATION_RULE_ID, IssueLinkRole, RepositoryId, SaveGitHubAutomationLink,
        WorkflowTarget,
    },
};
use tokio::time::{sleep, timeout};
use trogon_decider_runtime::CommandId;
use uuid::Uuid;

const BOARD: &str = "brd_01jd0000000000000000000000";
const KEY: &str = "github";
const EXTERNAL_CHANNEL: &str = "github:acme:repository:987654321";

fn caller(principal: Principal, permissions: &[Permission]) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: permissions.iter().copied().collect(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
}

impl Fixture {
    async fn start() -> Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(
            Principal::Person("manager".to_owned().try_into()?),
            &[Permission::Read, Permission::Post, Permission::Manage],
        );
        let connector = caller(
            Principal::Workload("connector".to_owned().try_into()?),
            &[Permission::Read, Permission::Post, Permission::Manage],
        );
        let channel: ChannelPath = "github/mirror".parse()?;
        for action in [
            BoardAction::Create {
                name: "GitHub mirror".into(),
            },
            BoardAction::CreateChannel { path: channel.clone() },
            BoardAction::Grant(Grant {
                id: "manager".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(manager.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::Grant(Grant {
                id: "connector".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(connector.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: true,
            }),
        ] {
            store.mutate_board(BOARD, &manager, action).await?;
        }
        let key = ConnectorKey::try_from(KEY.to_owned())?;
        let external = ExternalChannel::new(&key, EXTERNAL_CHANNEL.to_owned())?;
        store
            .mutate_board(
                BOARD,
                &manager,
                BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(ConnectorSourceBinding::new(
                    channel.clone(),
                    "connector".to_owned().try_into()?,
                    external,
                ))),
            )
            .await?;
        store
            .pull_watchers()
            .await?
            .register_with_sync(
                BOARD,
                &connector.access,
                Default::default(),
                0,
                None,
                vec![SyncRegistration {
                    key: KEY.into(),
                    platform: "github".into(),
                }],
            )
            .await?;
        Ok(Self {
            broker,
            store,
            manager,
            connector,
        })
    }

    fn integration(&self) -> GatewayIntegration {
        GatewayIntegration::new("github", "acme").unwrap()
    }

    fn location(&self) -> ProviderLocation {
        ProviderLocation::github_repository(987654321).unwrap()
    }

    async fn bind_gateway(&self) -> Result<()> {
        self.store
            .bind_gateway_location(&self.manager, self.integration(), self.location(), BOARD)
            .await?;
        Ok(())
    }
}

fn delivery(event: &str, delivery_id: &str, payload: Vec<u8>) -> GatewayDelivery {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("X-GitHub-Event", event);
    GatewayDelivery {
        integration: GatewayIntegration::new("github", "acme").unwrap(),
        delivery_id: GatewayDeliveryId::new(delivery_id).unwrap(),
        subject: format!("github-acme.{event}"),
        headers,
        payload,
        stream_sequence: 1,
        delivery_count: 1,
    }
}

async fn translate(event: &str, payload: Vec<u8>) -> Result<Vec<TranslatedCommand<GitHubCommand>>> {
    Ok(GitHubTranslator
        .translate(&delivery(event, "delivery-1", payload))
        .await?)
}

async fn execute(fixture: &Fixture, command: GitHubCommand, id: u128) -> Result<(), GatewayCommandError> {
    let integration = fixture.integration();
    let location = fixture.location();
    let delivery_id = GatewayDeliveryId::new("delivery-1").unwrap();
    let context = GatewayCommandContext {
        store: &fixture.store,
        caller: &fixture.connector,
        integration: &integration,
        delivery_id: &delivery_id,
        board: BOARD,
        location: &location,
        command_index: 0,
        command_id: CommandId::new(Uuid::from_u128(id)),
    };
    GitHubCommandExecutor.execute(command, context).await
}

async fn imported_thread(fixture: &Fixture, id: &str) -> Result<String> {
    fixture
        .store
        .find_connector_post(BOARD, &fixture.connector, id)
        .await?
        .map(|(thread, _)| thread)
        .ok_or_else(|| anyhow!("imported thread not found"))
}

fn payload(name: &str) -> Vec<u8> {
    match name {
        "issues_opened" => include_bytes!("../src/gateway_ingress/github/fixtures/issues_opened.json").to_vec(),
        "issues_edited" => include_bytes!("../src/gateway_ingress/github/fixtures/issues_edited.json").to_vec(),
        "issues_labeled" => include_bytes!("../src/gateway_ingress/github/fixtures/issues_labeled.json").to_vec(),
        "issues_closed" => include_bytes!("../src/gateway_ingress/github/fixtures/issues_closed.json").to_vec(),
        "issues_deleted" => include_bytes!("../src/gateway_ingress/github/fixtures/issues_deleted.json").to_vec(),
        "pull_request_opened" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_opened.json").to_vec()
        }
        "pull_request_synchronize" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_synchronize.json").to_vec()
        }
        "pull_request_closed_merged" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_closed_merged.json").to_vec()
        }
        "issue_comment_created" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/issue_comment_created.json").to_vec()
        }
        "issue_comment_edited" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/issue_comment_edited.json").to_vec()
        }
        "issue_comment_deleted" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/issue_comment_deleted.json").to_vec()
        }
        "pull_request_review_submitted" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_review_submitted.json").to_vec()
        }
        "pull_request_review_comment_created" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_review_comment_created.json").to_vec()
        }
        "pull_request_review_comment_edited" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_review_comment_edited.json").to_vec()
        }
        "pull_request_review_comment_deleted" => {
            include_bytes!("../src/gateway_ingress/github/fixtures/pull_request_review_comment_deleted.json").to_vec()
        }
        _ => panic!("unknown fixture {name}"),
    }
}

#[tokio::test]
async fn stale_and_equal_github_edits_settle_without_changing_the_mirror() -> Result<()> {
    let fixture = Fixture::start().await?;

    let opened = translate("issues", payload("issues_opened")).await?;
    execute(&fixture, opened[0].command.clone(), 1).await?;
    let thread = imported_thread(&fixture, "github:acme:repository:987654321:issue:17").await?;

    let edited = translate("issues", payload("issues_edited")).await?;
    execute(&fixture, edited[0].command.clone(), 2).await?;
    let edited_state = fixture.store.thread_state(BOARD, &thread).await?;
    let edited_root = edited_state.root().unwrap();
    assert!(
        edited_root
            .content
            .as_option()
            .unwrap()
            .markdown
            .contains("GitHub repository events")
    );

    let mut stale: serde_json::Value = serde_json::from_slice(&payload("issues_edited")).unwrap();
    stale["issue"]["title"] = "Stale title must not land".into();
    stale["issue"]["updated_at"] = "2026-12-01T10:03:00Z".into();
    let stale = translate("issues", serde_json::to_vec(&stale).unwrap()).await?;
    assert!(matches!(
        execute(&fixture, stale[0].command.clone(), 3).await,
        Err(GatewayCommandError::AlreadyApplied)
    ));
    let after_stale = fixture.store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        after_stale.root().unwrap().content.as_option(),
        edited_root.content.as_option()
    );

    let replay = translate("issues", payload("issues_edited")).await?;
    assert!(matches!(
        execute(&fixture, replay[0].command.clone(), 4).await,
        Err(GatewayCommandError::AlreadyApplied)
    ));
    assert_eq!(
        fixture
            .store
            .thread_state(BOARD, &thread)
            .await?
            .root()
            .unwrap()
            .revision,
        edited_root.revision
    );
    Ok(())
}

#[tokio::test]
async fn issue_labels_state_and_delete_are_mirrored_idempotently() -> Result<()> {
    let fixture = Fixture::start().await?;
    let opened = translate("issues", payload("issues_opened")).await?;
    execute(&fixture, opened[0].command.clone(), 10).await?;
    let thread = imported_thread(&fixture, "github:acme:repository:987654321:issue:17").await?;

    let labeled = translate("issues", payload("issues_labeled")).await?;
    execute(&fixture, labeled[0].command.clone(), 11).await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state.root().unwrap().labels.get("enhancement").map(String::as_str),
        Some("enhancement")
    );

    let mut stale: serde_json::Value = serde_json::from_slice(&payload("issues_labeled")).unwrap();
    stale["issue"]["updated_at"] = "2026-12-01T10:05:00Z".into();
    stale["issue"]["labels"] = serde_json::json!([]);
    let stale = translate("issues", serde_json::to_vec(&stale).unwrap()).await?;
    assert!(matches!(
        execute(&fixture, stale[0].command.clone(), 12).await,
        Err(GatewayCommandError::AlreadyApplied)
    ));
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state.root().unwrap().labels.get("enhancement").map(String::as_str),
        Some("enhancement")
    );

    let closed = translate("issues", payload("issues_closed")).await?;
    execute(&fixture, closed[0].command.clone(), 13).await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state
            .root()
            .unwrap()
            .labels
            .get("github.mirror.state")
            .map(String::as_str),
        Some("closed")
    );

    let deleted = translate("issues", payload("issues_deleted")).await?;
    execute(&fixture, deleted[0].command.clone(), 14).await?;
    assert!(
        fixture
            .store
            .thread_state(BOARD, &thread)
            .await?
            .root()
            .unwrap()
            .is_deleted()
    );
    assert!(matches!(
        execute(&fixture, deleted[0].command.clone(), 15).await,
        Err(GatewayCommandError::AlreadyApplied)
    ));
    Ok(())
}

#[tokio::test]
async fn review_and_review_comment_replies_are_mirrored() -> Result<()> {
    let fixture = Fixture::start().await?;
    let opened = translate("pull_request", payload("pull_request_opened")).await?;
    execute(&fixture, opened[0].command.clone(), 20).await?;

    let review = translate("pull_request_review", payload("pull_request_review_submitted")).await?;
    execute(&fixture, review[0].command.clone(), 21).await?;
    let (thread, _) = fixture
        .store
        .find_connector_post(BOARD, &fixture.connector, "github:acme:review:987654321:777001")
        .await?
        .unwrap();
    assert_eq!(
        thread,
        imported_thread(&fixture, "github:acme:repository:987654321:pull:23").await?
    );

    let created = translate(
        "pull_request_review_comment",
        payload("pull_request_review_comment_created"),
    )
    .await?;
    execute(&fixture, created[0].command.clone(), 22).await?;
    let (_, comment) = fixture
        .store
        .find_connector_post(BOARD, &fixture.connector, "github:acme:review-comment:987654321:888001")
        .await?
        .unwrap();

    let edited = translate(
        "pull_request_review_comment",
        payload("pull_request_review_comment_edited"),
    )
    .await?;
    execute(&fixture, edited[0].command.clone(), 23).await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert!(
        state
            .message(&comment)
            .unwrap()
            .content
            .as_option()
            .unwrap()
            .markdown
            .contains("gateway delivery id")
    );

    let deleted = translate(
        "pull_request_review_comment",
        payload("pull_request_review_comment_deleted"),
    )
    .await?;
    execute(&fixture, deleted[0].command.clone(), 24).await?;
    assert!(
        fixture
            .store
            .thread_state(BOARD, &thread)
            .await?
            .message(&comment)
            .unwrap()
            .is_deleted()
    );
    Ok(())
}

#[tokio::test]
async fn issue_comment_replies_follow_the_thread_selected_by_the_payload() -> Result<()> {
    let fixture = Fixture::start().await?;
    let mut root: serde_json::Value = serde_json::from_slice(&payload("pull_request_opened")).unwrap();
    root["pull_request"]["number"] = 17.into();
    let root = translate("pull_request", serde_json::to_vec(&root).unwrap()).await?;
    execute(&fixture, root[0].command.clone(), 30).await?;

    let created = translate("issue_comment", payload("issue_comment_created")).await?;
    execute(&fixture, created[0].command.clone(), 31).await?;
    let (thread, comment) = fixture
        .store
        .find_connector_post(BOARD, &fixture.connector, "github:acme:comment:987654321:555001")
        .await?
        .unwrap();
    assert_eq!(
        thread,
        imported_thread(&fixture, "github:acme:repository:987654321:pull:17").await?
    );

    let edited = translate("issue_comment", payload("issue_comment_edited")).await?;
    execute(&fixture, edited[0].command.clone(), 32).await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert!(
        state
            .message(&comment)
            .unwrap()
            .content
            .as_option()
            .unwrap()
            .markdown
            .contains("JetStream duplicate window")
    );

    let deleted = translate("issue_comment", payload("issue_comment_deleted")).await?;
    execute(&fixture, deleted[0].command.clone(), 33).await?;
    assert!(
        fixture
            .store
            .thread_state(BOARD, &thread)
            .await?
            .message(&comment)
            .unwrap()
            .is_deleted()
    );
    Ok(())
}

#[tokio::test]
async fn pull_request_head_changes_reject_stale_heads() -> Result<()> {
    let fixture = Fixture::start().await?;
    let opened = translate("pull_request", payload("pull_request_opened")).await?;
    execute(&fixture, opened[0].command.clone(), 40).await?;
    let thread = imported_thread(&fixture, "github:acme:repository:987654321:pull:23").await?;

    let synchronized = translate("pull_request", payload("pull_request_synchronize")).await?;
    execute(&fixture, synchronized[0].command.clone(), 41).await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state
            .root()
            .unwrap()
            .labels
            .get("github.mirror.head")
            .map(String::as_str),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );

    let mut stale: serde_json::Value = serde_json::from_slice(&payload("pull_request_synchronize")).unwrap();
    stale["pull_request"]["updated_at"] = "2026-12-02T09:06:30Z".into();
    stale["pull_request"]["head"]["sha"] = "cccccccccccccccccccccccccccccccccccccccc".into();
    let stale = translate("pull_request", serde_json::to_vec(&stale).unwrap()).await?;
    assert!(matches!(
        execute(&fixture, stale[0].command.clone(), 42).await,
        Err(GatewayCommandError::AlreadyApplied)
    ));
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    assert_eq!(
        state
            .root()
            .unwrap()
            .labels
            .get("github.mirror.head")
            .map(String::as_str),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    Ok(())
}

#[derive(Clone)]
struct Identity {
    caller: Caller,
}

#[async_trait::async_trait]
impl GatewayIdentityResolver for Identity {
    async fn resolve(&self, _binding: &GatewayStreamBinding, _board: &str) -> Result<Option<Caller>, GatewayFailure> {
        Ok(Some(self.caller.clone()))
    }
}

async fn start_ingress(
    fixture: &Fixture,
    max_deliver: i64,
) -> Result<board_runtime::gateway_ingress::GatewayIngressHandle> {
    fixture.bind_gateway().await?;
    let js = fixture.broker.jetstream().await;
    js.get_or_create_stream(async_nats::jetstream::stream::Config {
        name: "GITHUB_acme".into(),
        subjects: vec!["github-acme.>".into()],
        duplicate_window: Duration::from_secs(1),
        ..Default::default()
    })
    .await?;
    GatewayIngress::new(
        fixture.store.clone(),
        GatewayIngressConfig {
            bindings: vec![GatewayStreamBinding {
                integration: fixture.integration(),
                stream_name: "GITHUB_acme".into(),
                subject_prefix: "github-acme".into(),
                consumer_name: "board-github-acme".into(),
                connector_workload_id: "connector".to_owned().try_into()?,
                ack_wait: Duration::from_secs(5),
                max_deliver,
                nak_delay: Duration::from_millis(100),
                delivery_id_header: Some("X-GitHub-Delivery".into()),
                poison_retention: board_runtime::gateway_ingress::DEFAULT_GATEWAY_POISON_RETENTION,
            }],
        },
        GitHubTranslator,
        GitHubCommandExecutor,
        Identity {
            caller: fixture.connector.clone(),
        },
    )
    .start()
    .await
}

async fn publish(fixture: &Fixture, event: &str, delivery_id: &str, payload: Vec<u8>) -> Result<()> {
    let js = fixture.broker.jetstream().await;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, delivery_id);
    headers.insert("X-GitHub-Event", event);
    js.publish_with_headers(format!("github-acme.{event}"), headers, payload.into())
        .await?
        .await?;
    Ok(())
}

async fn publish_without_delivery_id(fixture: &Fixture, event: &str, payload: Vec<u8>) -> Result<()> {
    let js = fixture.broker.jetstream().await;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("X-GitHub-Event", event);
    js.publish_with_headers(format!("github-acme.{event}"), headers, payload.into())
        .await?
        .await?;
    Ok(())
}

async fn wait_for_issue_status(fixture: &Fixture, issue_id: &str, expected: IssueStatus) -> Result<()> {
    timeout(Duration::from_secs(10), async {
        loop {
            let issue = fixture.store.get_issue(BOARD, &fixture.manager, issue_id).await?;
            if issue.data.status == expected {
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

fn automation_rule() -> AutomationRule {
    AutomationRule {
        id: GITHUB_AUTOMATION_RULE_ID.into(),
        enabled: true,
        integration_id: "acme".into(),
        repository_id: RepositoryId::new(987654321).unwrap(),
        allowed_base_branch: "main".into(),
        required_approvals: 0,
        draft_target: WorkflowTarget::new(IssueStatus::InProgress, Some("wfs_implementing".into())),
        review_target: WorkflowTarget::new(IssueStatus::InReview, Some("wfs_review".into())),
        merge_target: WorkflowTarget::new(IssueStatus::Done, Some("wfs_done-step".into())),
        revision: 0,
    }
}

struct ProjectReader<'a>(&'a Caller);

impl BoardCallers for ProjectReader<'_> {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok((board == BOARD).then(|| self.0.clone()))
    }
}

async fn track_report(fixture: &Fixture, issue_id: &str) -> Result<String> {
    let manager = &fixture.manager;
    let callers = ProjectReader(manager);
    let project = fixture
        .store
        .create_project(
            &callers,
            manager,
            NewProject {
                id: None,
                home_board_id: BOARD.into(),
                name: "Release".into(),
                outcome: "Resolve approved reports".into(),
                lead_id: manager.actor(),
                start_date: None,
                target_date: None,
            },
        )
        .await?
        .project;
    let linked = fixture
        .store
        .link_project_issues(
            &callers,
            manager,
            &project.id,
            project.revision,
            vec![MembershipRequest {
                board_id: BOARD.into(),
                issue_id: issue_id.into(),
                planned_start_date: None,
                planned_target_date: None,
            }],
        )
        .await?;
    assert_eq!(linked.progress.percent_completed, Some(0));
    Ok(project.id)
}

async fn accept_private_report(fixture: &Fixture) -> Result<Issue> {
    let reviewer = caller(
        Principal::Person("billing".to_owned().try_into()?),
        &[Permission::Read, Permission::Post, Permission::Label],
    );
    let channel: ChannelPath = "github/mirror".parse()?;
    let store = &fixture.store;
    store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::Grant(Grant {
                id: "billing".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(reviewer.access.principal.clone()),
                permissions: reviewer.access.role_cap.clone(),
            }),
        )
        .await?;
    store
        .save_issue_form(
            BOARD,
            &fixture.manager,
            0,
            IssueForm {
                id: "billing".into(),
                revision: 0,
                name: "Billing".into(),
                description: String::new(),
                channel,
                default_title: "Duplicate invoice".into(),
                body: String::new(),
                labels: ["Billing".to_owned()].into(),
                assignees: Default::default(),
                issue_type: None,
                milestone: None,
                elements: Vec::new(),
                triage: TriageSettings {
                    enabled: true,
                    rules: vec![TriageRoutingRule {
                        id: "billing".into(),
                        label: "Billing".into(),
                        reviewer: "billing".into(),
                    }],
                },
            },
        )
        .await?;
    let submitted = store
        .submit_issue_form_with_triage(
            BOARD,
            &fixture.manager,
            Submission {
                form_id: "billing".into(),
                revision: 1,
                title: None,
                answers: Default::default(),
            },
            Some("invoice-report"),
            |_, _| async { Ok(BTreeSet::new()) },
            |_, id| std::future::ready(Ok((id == "billing").then(|| reviewer.clone()))),
        )
        .await?;
    let entry = submitted.triage_entry.expect("routed report");
    let inbox = store
        .read_inbox(BOARD, &reviewer, InboxReadOptions::default(), now_ms()?)
        .await?;
    assert_eq!(inbox.unread_count, 1);
    assert_eq!(inbox.items[0].issue_id, submitted.issue.id);
    store
        .accept_triage_entry(
            BOARD,
            &reviewer,
            AcceptTriage {
                entry_id: entry.id,
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "worker".into(),
                key: Some("accept-report".into()),
            },
            |_, id| async move { Ok(Some(Principal::Workload(id.try_into()?))) },
        )
        .await?;
    let inbox = store
        .read_inbox(BOARD, &reviewer, InboxReadOptions::default(), now_ms()?)
        .await?;
    assert_eq!(inbox.unread_count, 0);
    let issue = store.get_issue(BOARD, &fixture.manager, &submitted.issue.id).await?;
    assert_eq!(issue.data.status, IssueStatus::InProgress);
    assert!(issue.started_at_ms.is_some());
    Ok(issue)
}

#[tokio::test]
async fn verified_ingress_drives_ready_draft_and_deduplicates_merge_delivery() -> Result<()> {
    let fixture = Fixture::start().await?;
    let ingress = start_ingress(&fixture, 5).await?;
    let issue = accept_private_report(&fixture).await?;
    let project_id = track_report(&fixture, &issue.id).await?;
    let mut workflow_revision = 0;
    for (id, name, base_status, position) in [
        ("wfs_implementing", "Implementing", WorkflowBaseStatus::InProgress, 3),
        ("wfs_review", "Review", WorkflowBaseStatus::InReview, 4),
        ("wfs_done-step", "Done custom", WorkflowBaseStatus::Done, 5),
    ] {
        let workflow = fixture
            .store
            .change_workflow(
                BOARD,
                &fixture.manager,
                workflow_revision,
                WorkflowIntent::CreateStep {
                    step_id: WorkflowStepId::parse(id).unwrap(),
                    name: name.into(),
                    base_status,
                    position: Some(position),
                    make_default: false,
                },
            )
            .await?;
        workflow_revision = workflow.revision;
    }
    fixture
        .store
        .save_github_automation_rule(BOARD, &fixture.manager, 0, automation_rule())
        .await?;
    fixture
        .store
        .save_github_automation_link(
            BOARD,
            &fixture.manager,
            SaveGitHubAutomationLink {
                expected_revision: 0,
                issue_id: issue.id.clone(),
                repository_id: 987654321,
                pull_number: 23,
                role: IssueLinkRole::Closing.as_str().into(),
                confirmed: true,
            },
        )
        .await?;
    let started_at = fixture
        .store
        .get_issue(BOARD, &fixture.manager, &issue.id)
        .await?
        .started_at_ms;

    publish(
        &fixture,
        "pull_request",
        "delivery-pr-opened",
        payload("pull_request_opened"),
    )
    .await?;
    wait_for_issue_status(&fixture, &issue.id, IssueStatus::InReview).await?;
    let reviewed = fixture.store.get_issue(BOARD, &fixture.manager, &issue.id).await?;
    assert_eq!(reviewed.workflow_step_id.as_ref().unwrap().as_str(), "wfs_review");
    assert_eq!(reviewed.started_at_ms, started_at);

    let mut draft: serde_json::Value = serde_json::from_slice(&payload("pull_request_opened")).unwrap();
    draft["action"] = "converted_to_draft".into();
    draft["pull_request"]["draft"] = true.into();
    draft["pull_request"]["updated_at"] = "2026-12-02T09:01:00Z".into();
    publish(
        &fixture,
        "pull_request",
        "delivery-pr-draft",
        serde_json::to_vec(&draft).unwrap(),
    )
    .await?;
    wait_for_issue_status(&fixture, &issue.id, IssueStatus::InProgress).await?;
    let drafted = fixture.store.get_issue(BOARD, &fixture.manager, &issue.id).await?;
    assert_eq!(drafted.workflow_step_id.as_ref().unwrap().as_str(), "wfs_implementing");
    assert_eq!(drafted.started_at_ms, started_at);

    let mut ready: serde_json::Value = serde_json::from_slice(&payload("pull_request_opened")).unwrap();
    ready["action"] = "ready_for_review".into();
    ready["pull_request"]["updated_at"] = "2026-12-02T09:02:00Z".into();
    publish(
        &fixture,
        "pull_request",
        "delivery-pr-ready",
        serde_json::to_vec(&ready).unwrap(),
    )
    .await?;
    wait_for_issue_status(&fixture, &issue.id, IssueStatus::InReview).await?;
    let reviewed_again = fixture.store.get_issue(BOARD, &fixture.manager, &issue.id).await?;
    assert_eq!(reviewed_again.workflow_step_id.as_ref().unwrap().as_str(), "wfs_review");
    assert_eq!(reviewed_again.started_at_ms, started_at);

    let merged = payload("pull_request_closed_merged");
    publish(&fixture, "pull_request", "delivery-pr-merged", merged.clone()).await?;
    wait_for_issue_status(&fixture, &issue.id, IssueStatus::Done).await?;
    let merged_issue = fixture.store.get_issue(BOARD, &fixture.manager, &issue.id).await?;
    assert_eq!(
        merged_issue.workflow_step_id.as_ref().unwrap().as_str(),
        "wfs_done-step"
    );
    let merged_revision = merged_issue.revision;
    let audits_before_replay = fixture
        .store
        .github_automation_snapshot(BOARD, &fixture.manager)
        .await?
        .audits
        .len();

    sleep(Duration::from_millis(1200)).await;
    publish(&fixture, "pull_request", "delivery-pr-merged", merged).await?;
    timeout(Duration::from_secs(10), async {
        loop {
            let audits = fixture
                .store
                .github_automation_snapshot(BOARD, &fixture.manager)
                .await?
                .audits
                .len();
            if audits > audits_before_replay {
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;

    let after = fixture.store.get_issue(BOARD, &fixture.manager, &issue.id).await?;
    assert_eq!(after.data.status, IssueStatus::Done);
    assert_eq!(after.revision, merged_revision);
    let snapshot = fixture
        .store
        .github_automation_snapshot(BOARD, &fixture.manager)
        .await?;
    assert_eq!(
        snapshot
            .audits
            .iter()
            .filter(|audit| {
                audit.outcome == AuditOutcome::Applied
                    && audit.trigger == board_runtime::github_automation::AutomationTransition::Merged
            })
            .count(),
        1
    );
    let merge_audit = snapshot
        .audits
        .iter()
        .find(|audit| {
            audit.outcome == AuditOutcome::Applied
                && audit.trigger == board_runtime::github_automation::AutomationTransition::Merged
        })
        .unwrap();
    assert_eq!(merge_audit.previous_step_id.as_deref(), Some("wfs_review"));
    assert_eq!(merge_audit.resulting_step_id.as_deref(), Some("wfs_done-step"));
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let events = Feed::new(&reopened)
        .read(BOARD, &fixture.manager.access, None, &EventFilter::default(), 128)
        .await?;
    let steps: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.event {
            FeedPayload::Issue {
                id,
                status_change: Some(change),
                ..
            } if id == &issue.id => change.to_step.as_ref().map(|step| step.id.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        steps.ends_with(&[
            "wfs_in-progress",
            "wfs_review",
            "wfs_implementing",
            "wfs_review",
            "wfs_done-step"
        ]),
        "{steps:?}"
    );
    assert_eq!(steps.iter().filter(|step| **step == "wfs_done-step").count(), 1);
    let outsider = caller(
        Principal::Person("outsider".to_owned().try_into()?),
        &[Permission::Read],
    );
    assert!(reopened.get_issue(BOARD, &outsider, &issue.id).await.is_err());
    let private = reopened
        .read_inbox(BOARD, &outsider, InboxReadOptions::default(), now_ms()?)
        .await?;
    assert!(private.items.is_empty());
    assert_eq!(private.unread_count, 0);

    let range = board_domain::insights::UtcDateRange::parse("2020-01-01", "2999-01-01")?;
    let insights = reopened.board_insights(BOARD, &fixture.manager, range).await?;
    assert!(insights.complete);
    assert_eq!(insights.report.throughput, 1);
    assert_eq!(insights.report.eligible_sample_size, 1);
    assert_eq!(insights.report.issues[0].id, issue.id);
    assert_eq!(insights.report.issues[0].started_at_ms, started_at);
    let hidden = reopened.board_insights(BOARD, &outsider, range).await?;
    assert_eq!(hidden.report.throughput, 0);
    assert_eq!(hidden.report.eligible_sample_size, 0);
    assert_eq!(hidden.report.excluded.total(), 0);
    assert!(hidden.report.issues.is_empty());
    assert!(hidden.report.excluded_completions.is_empty());
    assert_eq!(hidden.last_processed_event_at_ms, None);

    let manager = &fixture.manager;
    let project = reopened
        .get_project(&ProjectReader(manager), manager, &project_id)
        .await?;
    assert_eq!(project.members.len(), 1);
    assert_eq!(project.members[0].issue_id, issue.id);
    assert_eq!(project.progress.eligible_members, 1);
    assert_eq!(project.progress.completed_members, 1);
    assert_eq!(project.progress.percent_completed, Some(100));
    let visible = reopened.list_projects(&ProjectReader(&outsider), &outsider).await?;
    for report in visible {
        assert!(report.members.is_empty());
        assert_eq!(report.progress.visible_members, 0);
        assert_eq!(report.progress.eligible_members, 0);
        assert_eq!(report.progress.completed_members, 0);
        assert_eq!(report.progress.percent_completed, None);
    }
    ingress.shutdown().await?;
    Ok(())
}

async fn wait_for_thread(fixture: &Fixture, id: &str) -> Result<String> {
    timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(Some((thread, _))) = fixture.store.find_connector_post(BOARD, &fixture.connector, id).await {
                return Ok(thread);
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn redelivery_after_the_duplicate_window_does_not_append_twice() -> Result<()> {
    let fixture = Fixture::start().await?;
    let ingress = start_ingress(&fixture, 5).await?;
    let payload = payload("issues_opened");

    publish(&fixture, "issues", "delivery-1", payload.clone()).await?;
    let thread = wait_for_thread(&fixture, "github:acme:repository:987654321:issue:17").await?;
    let before = fixture
        .store
        .thread_state(BOARD, &thread)
        .await?
        .root()
        .unwrap()
        .revision;

    sleep(Duration::from_millis(1200)).await;
    publish(&fixture, "issues", "delivery-1", payload).await?;
    sleep(Duration::from_millis(500)).await;

    let after = fixture
        .store
        .thread_state(BOARD, &thread)
        .await?
        .root()
        .unwrap()
        .revision;
    assert_eq!(after, before);
    let stream = fixture.broker.jetstream().await.get_stream("GITHUB_acme").await?;
    let consumer: PullConsumer = stream
        .get_consumer::<pull::Config>("board-github-acme")
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    assert_eq!(consumer.get_info().await?.num_ack_pending, 0);
    ingress.shutdown().await?;
    Ok(())
}

async fn wait_for_poison(fixture: &Fixture) -> Result<Vec<String>> {
    let integration = fixture.integration();
    timeout(Duration::from_secs(10), async {
        loop {
            let records = fixture.store.gateway_poison_records(&integration).await?;
            if !records.is_empty() {
                return Ok(records.into_iter().map(|record| record.reason).collect::<Vec<_>>());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn unknown_delivery_ids_are_poisoned_without_executing() -> Result<()> {
    let fixture = Fixture::start().await?;
    let ingress = start_ingress(&fixture, 5).await?;

    publish(&fixture, "issues", "unknown", payload("issues_opened")).await?;
    let reasons = wait_for_poison(&fixture).await?;

    assert!(reasons.iter().any(|reason| reason.contains("unknown")));
    assert!(
        fixture
            .store
            .find_connector_post(BOARD, &fixture.connector, "github:acme:repository:987654321:issue:17",)
            .await
            .ok()
            .flatten()
            .is_none()
    );
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn missing_delivery_ids_are_poisoned_without_executing() -> Result<()> {
    let fixture = Fixture::start().await?;
    let ingress = start_ingress(&fixture, 5).await?;

    publish_without_delivery_id(&fixture, "issues", payload("issues_opened")).await?;
    let reasons = wait_for_poison(&fixture).await?;

    assert!(reasons.iter().any(|reason| reason.contains("missing")));
    assert!(
        fixture
            .store
            .find_connector_post(BOARD, &fixture.connector, "github:acme:repository:987654321:issue:17")
            .await
            .ok()
            .flatten()
            .is_none()
    );
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn replies_for_missing_roots_retry_then_poison_at_max_deliver() -> Result<()> {
    let fixture = Fixture::start().await?;
    let ingress = start_ingress(&fixture, 2).await?;

    publish(
        &fixture,
        "issue_comment",
        "delivery-missing-root",
        payload("issue_comment_created"),
    )
    .await?;
    let reasons = wait_for_poison(&fixture).await?;

    assert!(reasons.iter().any(|reason| reason.contains("retry exhausted")));
    ingress.shutdown().await?;
    Ok(())
}

fn with_body(name: &str, pointer: &str, body: &str) -> Vec<u8> {
    let mut payload: serde_json::Value = serde_json::from_slice(&payload(name)).unwrap();
    *payload.pointer_mut(pointer).unwrap() = serde_json::Value::from(body);
    serde_json::to_vec(&payload).unwrap()
}

#[tokio::test]
async fn links_resolve_to_imported_messages_and_release_asset_urls_stay_text() -> Result<()> {
    let fixture = Fixture::start().await?;
    let opened = translate("pull_request", payload("pull_request_opened")).await?;
    execute(&fixture, opened[0].command.clone(), 60).await?;
    let review = translate("pull_request_review", payload("pull_request_review_submitted")).await?;
    execute(&fixture, review[0].command.clone(), 61).await?;
    let pull = imported_thread(&fixture, "github:acme:repository:987654321:pull:23").await?;
    let pull_root = fixture
        .store
        .thread_state(BOARD, &pull)
        .await?
        .root()
        .unwrap()
        .id
        .clone();
    let (_, review) = fixture
        .store
        .find_connector_post(BOARD, &fixture.connector, "github:acme:review:987654321:777001")
        .await?
        .unwrap();

    let body = "Blocked by https://github.com/acme/platform/issues/23, see \
https://github.com/acme/platform/pull/23#pullrequestreview-777001, \
https://github.com/acme/platform/issues/99 and https://github.com/other/repo/issues/1.\n\
[trace.log](https://api.github.com/repos/acme/platform/releases/assets/4401)";
    let issue = translate("issues", with_body("issues_opened", "/issue/body", body)).await?;
    execute(&fixture, issue[0].command.clone(), 62).await?;
    let thread = imported_thread(&fixture, "github:acme:repository:987654321:issue:17").await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    let root = state.root().unwrap();
    let links: Vec<(&str, Option<&str>)> = root
        .connector_links()
        .iter()
        .map(|link| (link.url.as_str(), link.message.as_deref()))
        .collect();
    assert_eq!(
        links,
        vec![
            ("https://github.com/acme/platform/issues/23", Some(pull_root.as_str())),
            (
                "https://github.com/acme/platform/pull/23#pullrequestreview-777001",
                Some(review.as_str())
            ),
            ("https://github.com/acme/platform/issues/99", None),
            ("https://github.com/other/repo/issues/1", None),
        ]
    );
    assert!(
        root.content.as_option().unwrap().attachments.is_empty(),
        "a release asset URL in the body is text, not a file reference"
    );

    let edited = translate(
        "issues",
        with_body(
            "issues_edited",
            "/issue/body",
            "Only https://github.com/acme/platform/pull/23 now",
        ),
    )
    .await?;
    assert_eq!(edited.len(), 2);
    execute(&fixture, edited[0].command.clone(), 63).await?;
    execute(&fixture, edited[1].command.clone(), 64).await?;
    let state = fixture.store.thread_state(BOARD, &thread).await?;
    let links = state.root().unwrap().connector_links();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].message.as_deref(), Some(pull_root.as_str()));

    let again = execute(&fixture, edited[1].command.clone(), 65).await;
    assert!(matches!(again, Err(GatewayCommandError::AlreadyApplied)), "{again:?}");
    Ok(())
}

#[tokio::test]
async fn a_link_change_persists_the_new_source_version() -> Result<()> {
    let fixture = Fixture::start().await?;
    let opened = translate("issues", payload("issues_opened")).await?;
    execute(&fixture, opened[0].command.clone(), 1).await?;
    let thread = imported_thread(&fixture, "github:acme:repository:987654321:issue:17").await?;

    let edited = translate(
        "issues",
        with_body(
            "issues_edited",
            "/issue/body",
            "See https://github.com/acme/platform/issues/18",
        ),
    )
    .await?;
    let links = edited
        .into_iter()
        .map(|translated| translated.command)
        .find(|command| {
            matches!(command, GitHubCommand::Change(change) if matches!(change.action, GitHubChangeAction::Links { .. }))
        })
        .expect("links command");
    execute(&fixture, links, 2).await?;

    let state = fixture.store.thread_state(BOARD, &thread).await?;
    let root = state.root().unwrap();
    assert_eq!(root.connector_links().len(), 1);
    assert_eq!(
        root.connector_links()[0].url,
        "https://github.com/acme/platform/issues/18"
    );
    let context = root
        .sync_import
        .as_option()
        .and_then(|metadata| metadata.origin.as_option())
        .and_then(|origin| origin.context.as_deref())
        .expect("source context");
    let version = GitHubVersion::from_context(Some(context)).expect("version context");
    assert_eq!(version.updated_at.to_rfc3339(), "2026-12-01T10:05:00+00:00");
    Ok(())
}
