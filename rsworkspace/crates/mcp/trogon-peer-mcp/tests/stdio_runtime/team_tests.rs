//! Opted-in Team stdio proofs over the shared Peer TLS broker fixture.
//!
//! Boundary: requester publish grants may add
//! [`trogon_team_rpc::channel_publish_subjects`],
//! [`trogon_team_rpc::work_publish_subjects`], and
//! [`trogon_team_rpc::job_publish_subjects`] only. Peer-only
//! [`trogon_peer_nats::PeerPermissions`] defaults stay unchanged. The fixture
//! hosts deterministic protobuf replies for discovery lists and `GetJob`, not
//! the full Team JetStream or WorkApi stack.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_nats::Client;
use buffa::Message as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceFault, ServiceName,
    ServiceNameInput, ServiceVersion, ServiceVersionInput, SubjectPrefix, SubjectPrefixInput, serve_named_admitted,
};
use rmcp::model::CallToolResult;
use serde_json::json;
use trogon_peer_nats::peer::{PeerJetStreamStore, PeerStorageBudget, PeerStoreConfig};
use trogon_peer_nats::test_support::{
    application,
    broker::{Broker, TestResult, observed_barrier},
};
use trogon_peer_nats::{PeerAccount, PeerIngress, PeerReplySubject, PeerTenant, serve_peer_rpc};
use trogon_peer_service::test_support::Fixture;
use trogon_team_rpc::{
    TEAM_CHANNEL_SERVICE_NAME, TEAM_JOB_SERVICE_NAME, TEAM_WORK_SERVICE_NAME, channel_publish_subjects,
    job_publish_subjects, work_publish_subjects,
};
use trogonai_proto::nats::micro::v1alpha1::{ContentType as ServiceContentType, ServiceOptions};
use trogonai_proto::teams::{
    ChannelSummary, EligibleWork, GetJobRequest, GetJobResponse, JobPlan, JobStepView, JobView, ListChannelsRequest,
    ListChannelsResponse, ListEligibleWorkRequest, ListEligibleWorkResponse, ProjectId, TeamId,
};

use super::constants::{
    BROKER_DENIAL_TIMEOUT, CHANNEL_WORK_AND_JOB_TOOL_COUNT, FIXTURE_CHANNEL_ID, FIXTURE_CHANNEL_REVISION,
    FIXTURE_JOB_ID, FIXTURE_JOB_REVISION, FIXTURE_OFFER_BUDGET, FIXTURE_ROLE_ID, FIXTURE_STEP_ID, FIXTURE_TASK_ID,
    GRANT_SILENCE_TIMEOUT, PEER_ONLY_TOOL_COUNT, TEAM_ID, TEAM_LIST_FIXTURE_DESCRIPTION, TEAM_PROJECT_ID,
};
use super::{StdioPeer, TeamOptIn, account, tool_names};

fn channel_list_response() -> ListChannelsResponse {
    ListChannelsResponse {
        channels: vec![ChannelSummary {
            channel_id: Some(FIXTURE_CHANNEL_ID.into()),
            revision: Some(FIXTURE_CHANNEL_REVISION),
            joined: Some(true),
            archived: Some(false),
            unread_posts: Some(0),
        }],
        next_after_channel_id: None,
    }
}

fn work_list_response() -> ListEligibleWorkResponse {
    ListEligibleWorkResponse {
        offers: vec![EligibleWork {
            private_only: None,
            private_request_ready: None,
            task_id: Some(FIXTURE_TASK_ID.into()),
            revision: Some(FIXTURE_CHANNEL_REVISION),
            role_id: Some(FIXTURE_ROLE_ID.into()),
            offer_budget: Some(FIXTURE_OFFER_BUDGET),
        }],
        next_after_task_id: None,
    }
}

fn job_get_response() -> GetJobResponse {
    GetJobResponse {
        job: JobView {
            job_id: Some(FIXTURE_JOB_ID.into()),
            revision: Some(FIXTURE_JOB_REVISION),
            status: Some("open".into()),
            plan: JobPlan {
                request_id: Some("plan-1".into()),
                steps: vec![],
                panels: vec![],
            }
            .into(),
            steps: vec![JobStepView {
                step_id: Some(FIXTURE_STEP_ID.into()),
                assignee_agent_id: Some("alice".into()),
                status: Some("ready".into()),
                result_id: None,
                evidence_ref: None,
            }],
            panels: vec![],
        }
        .into(),
    }
}

fn error_text_contains(result: &CallToolResult, needle: &str) -> bool {
    result.content.iter().any(|block| {
        matches!(
            block,
            rmcp::model::ContentBlock::Text(text) if text.text.contains(needle)
        )
    })
}

fn team_publish_grants(account: &PeerAccount, principal: &trogon_peer_nats::PeerPrincipal) -> TestResult<Vec<String>> {
    let mut publish = channel_publish_subjects(account, principal)?;
    publish.extend(work_publish_subjects(account, principal)?);
    publish.extend(job_publish_subjects(account, principal)?);
    Ok(publish)
}

/// Deterministic typed responders for discovery lists and GetJob only.
async fn serve_deterministic_team_lists(client: &Client) -> TestResult<[async_nats::service::Service; 3]> {
    let account = account()?;
    let project = ProjectId {
        value: TEAM_PROJECT_ID.into(),
    };
    let team = TeamId {
        value: Some(TEAM_ID.into()),
    };
    let channel = serve_list(
        client,
        account.clone(),
        TEAM_CHANNEL_SERVICE_NAME,
        "ListChannels",
        ListChannelsRequest {
            project_id: project.clone().into(),
            team_id: team.clone().into(),
            page_size: None,
            after_channel_id: None,
        }
        .encode_to_vec(),
        channel_list_response().encode_to_vec(),
    )
    .await?;
    let work = serve_list(
        client,
        account.clone(),
        TEAM_WORK_SERVICE_NAME,
        "ListEligibleWork",
        ListEligibleWorkRequest {
            project_id: project.clone().into(),
            team_id: team.clone().into(),
            page_size: None,
            after_task_id: None,
            worker_match: Default::default(),
        }
        .encode_to_vec(),
        work_list_response().encode_to_vec(),
    )
    .await?;
    let job = serve_list(
        client,
        account,
        TEAM_JOB_SERVICE_NAME,
        "GetJob",
        GetJobRequest {
            project_id: project.clone().into(),
            team_id: team.clone().into(),
            job_id: Some(FIXTURE_JOB_ID.into()),
        }
        .encode_to_vec(),
        job_get_response().encode_to_vec(),
    )
    .await?;
    observed_barrier(client).await?;
    Ok([channel, work, job])
}

async fn serve_list(
    client: &Client,
    account: PeerAccount,
    service: &'static str,
    method: &'static str,
    expected: Vec<u8>,
    body: Vec<u8>,
) -> TestResult<async_nats::service::Service> {
    let prefix = match &account {
        PeerAccount::TenantAccount { .. } => "peer.v1".to_owned(),
        PeerAccount::SharedFixture { tenant } => format!("{}.peer.v1", tenant.as_str()),
    };
    let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(prefix.as_str()))?;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(service))?,
        ServiceVersion::from_input(&ServiceVersionInput::new(env!("CARGO_PKG_VERSION")))?,
    )
    .with_description(TEAM_LIST_FIXTURE_DESCRIPTION);
    let endpoints = vec![NamedAdmittedEndpoint {
        method_name: MethodName::from_input(&MethodNameInput::new(method))?,
        metadata: DiscoveryMetadata::default(),
        subject: ServerSubjectPattern::new(&format!("{}.*.{service}.{method}", prefix.as_str()))?,
        admission: Box::new(ListAdmission {
            ingress: PeerIngress::new(account),
            service,
            method,
            expected: Arc::new(expected),
            body: Arc::new(body),
        }),
    }];
    Ok(serve_named_admitted(
        client,
        &descriptor,
        ServiceOptions {
            content_type: ServiceContentType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        },
        endpoints,
    )
    .await?)
}

struct ListAdmission {
    ingress: PeerIngress,
    service: &'static str,
    method: &'static str,
    expected: Arc<Vec<u8>>,
    body: Arc<Vec<u8>>,
}

impl EndpointAdmission for ListAdmission {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        let (principal, terminal) = self.ingress.parse_bound(metadata.subject, self.service).ok()?;
        if terminal != self.method {
            return None;
        }
        PeerReplySubject::parse_for(&principal, metadata.reply?).ok()?;
        Some(Box::new(ListHandler {
            expected: Arc::clone(&self.expected),
            body: Arc::clone(&self.body),
        }))
    }
}

struct ListHandler {
    expected: Arc<Vec<u8>>,
    body: Arc<Vec<u8>>,
}

impl EndpointHandler for ListHandler {
    fn handle<'a>(
        &'a self,
        bytes: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            if encoding != ContentType::Protobuf || bytes != self.expected.as_slice() {
                return Err(ServiceFault::invalid_argument("expected a protobuf team list request"));
            }
            Ok(self.body.as_ref().clone())
        })
    }
}

#[tokio::test]
async fn executable_peer_only_default_omits_team_list_tools() -> TestResult {
    let broker = Broker::start().await?;
    let (service, _) = broker.connect("service").await?;
    let fixture = Fixture::new().await?;
    let store = PeerJetStreamStore::open(
        async_nats::jetstream::new(service.clone()),
        &PeerStoreConfig::new(PeerTenant::new("tenant")?, PeerStorageBudget::new(16_777_216)?),
    )
    .await?;
    let registration = serve_peer_rpc(&service, account()?, application::compose(store, &fixture)).await?;
    observed_barrier(&service).await?;
    let peer = StdioPeer::start(&broker, "alice", "one").await?;
    let tools = peer.client.list_all_tools().await?;
    let names = tool_names(&tools);
    assert_eq!(tools.len(), PEER_ONLY_TOOL_COUNT);
    assert!(!names.iter().any(|name| name.starts_with("team_")));
    assert!(names.contains(&"peer_send"));
    peer.finish().await?;
    registration.stop().await?;
    Ok(())
}

#[tokio::test]
async fn executable_opted_in_team_lists_reject_before_binding_and_succeed_after_enrollment() -> TestResult {
    let broker = Broker::start_with_publish_grants(team_publish_grants).await?;
    let (service, mut errors) = broker.connect("service").await?;
    let fixture = Fixture::new().await?;
    let store = PeerJetStreamStore::open(
        async_nats::jetstream::new(service.clone()),
        &PeerStoreConfig::new(PeerTenant::new("tenant")?, PeerStorageBudget::new(16_777_216)?),
    )
    .await?;
    let registration = serve_peer_rpc(&service, account()?, application::compose(store, &fixture)).await?;
    let _lists = serve_deterministic_team_lists(&service).await?;
    let peer = StdioPeer::start_team(
        &broker,
        "alice",
        "one",
        TeamOptIn {
            channel: true,
            work: true,
            job: true,
        },
    )
    .await?;
    let tools = peer.client.list_all_tools().await?;
    let names = tool_names(&tools);
    assert!(names.contains(&"peer_roster"));
    assert!(names.contains(&"team_channel_list"));
    assert!(names.contains(&"team_work_list"));
    assert!(names.contains(&"team_job_get"));
    assert_eq!(tools.len(), CHANNEL_WORK_AND_JOB_TOOL_COUNT);

    let unbound = peer.call_error("team_channel_list", json!({})).await?;
    assert!(error_text_contains(&unbound, "has not enrolled"));
    let unbound_work = peer.call_error("team_work_list", json!({})).await?;
    assert!(error_text_contains(&unbound_work, "has not enrolled"));
    let unbound_job = peer.call_error("team_job_get", json!({"job": FIXTURE_JOB_ID})).await?;
    assert!(error_text_contains(&unbound_job, "has not enrolled"));

    peer.prompt("alice", "bind").await?;
    let channels = peer.call("team_channel_list", json!({})).await?;
    assert_eq!(channels["channels"].as_array().ok_or("channels")?.len(), 1);
    assert_eq!(channels["channels"][0]["channel_id"], FIXTURE_CHANNEL_ID);
    assert_eq!(channels["channels"][0]["revision"], FIXTURE_CHANNEL_REVISION);
    assert_eq!(channels["channels"][0]["unread_posts"], 0);
    let offers = peer.call("team_work_list", json!({})).await?;
    assert_eq!(offers["offers"].as_array().ok_or("offers")?.len(), 1);
    assert_eq!(offers["offers"][0]["task_id"], FIXTURE_TASK_ID);
    assert_eq!(offers["offers"][0]["role_id"], FIXTURE_ROLE_ID);
    assert_eq!(offers["offers"][0]["offer_budget"], FIXTURE_OFFER_BUDGET);
    let job = peer.call("team_job_get", json!({"job": FIXTURE_JOB_ID})).await?;
    assert_eq!(job["job_id"], FIXTURE_JOB_ID);
    assert_eq!(job["revision"], FIXTURE_JOB_REVISION);
    assert_eq!(job["steps"][0]["step_id"], FIXTURE_STEP_ID);

    peer.finish().await?;
    registration.stop().await?;
    assert!(
        tokio::time::timeout(GRANT_SILENCE_TIMEOUT, errors.recv())
            .await
            .is_err(),
        "authenticated team list subjects must stay within requester grants"
    );
    Ok(())
}

#[tokio::test]
async fn executable_peer_only_grants_deny_opted_in_team_lists_after_enrollment() -> TestResult {
    let broker = Broker::start().await?;
    let (service, _errors) = broker.connect("service").await?;
    let fixture = Fixture::new().await?;
    let store = PeerJetStreamStore::open(
        async_nats::jetstream::new(service.clone()),
        &PeerStoreConfig::new(PeerTenant::new("tenant")?, PeerStorageBudget::new(16_777_216)?),
    )
    .await?;
    let registration = serve_peer_rpc(&service, account()?, application::compose(store, &fixture)).await?;
    let _lists = serve_deterministic_team_lists(&service).await?;
    let (alice_client, mut alice_errors) = broker.connect("alice").await?;
    observed_barrier(&service).await?;

    alice_client
        .publish("tenant.peer.v1.alice.TeamChannelService.ListChannels", vec![0].into())
        .await?;
    alice_client.flush().await?;
    let denial = tokio::time::timeout(BROKER_DENIAL_TIMEOUT, alice_errors.recv())
        .await?
        .ok_or("no broker denial for TeamChannelService")?;
    assert_eq!(
        denial,
        async_nats::ServerError::Other(
            "Permissions Violation for Publish to \"tenant.peer.v1.alice.TeamChannelService.ListChannels\"".into()
        )
    );

    let peer = StdioPeer::start_team(
        &broker,
        "alice",
        "one",
        TeamOptIn {
            channel: true,
            work: true,
            job: true,
        },
    )
    .await?;
    let tools = peer.client.list_all_tools().await?;
    assert!(tool_names(&tools).contains(&"team_channel_list"));
    assert!(tool_names(&tools).contains(&"team_job_get"));
    assert_eq!(tools.len(), CHANNEL_WORK_AND_JOB_TOOL_COUNT);
    peer.prompt("alice", "bind").await?;
    let failed = peer.call_error("team_channel_list", json!({})).await?;
    assert!(error_text_contains(&failed, "Team channel operation was not confirmed"));
    let failed_work = peer.call_error("team_work_list", json!({})).await?;
    assert!(error_text_contains(
        &failed_work,
        "Team work operation was not confirmed"
    ));
    let failed_job = peer.call_error("team_job_get", json!({"job": FIXTURE_JOB_ID})).await?;
    assert!(error_text_contains(&failed_job, "Team job operation was not confirmed"));

    peer.finish().await?;
    registration.stop().await?;
    Ok(())
}
