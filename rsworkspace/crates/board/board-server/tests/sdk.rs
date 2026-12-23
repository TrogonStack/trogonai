#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[cfg(unix)]
use board_client::tasks::{RunTarget, create_plan, run};
use buffa::Message;
use futures_util::StreamExt;
use std::time::Duration;
#[path = "sdk/browser_auth.rs"]
mod browser_auth_tests;
#[path = "sdk/browser_session.rs"]
mod browser_session_tests;
#[path = "sdk/browser_sign_in.rs"]
mod browser_sign_in_tests;
#[path = "sdk/browser.rs"]
mod browser_tests;
#[path = "sdk/cli.rs"]
mod cli_tests;
#[path = "sdk/cloning.rs"]
mod cloning_tests;
#[path = "sdk/comments.rs"]
mod comments_tests;
use board_runtime::test_support as common;
#[path = "sdk/configured_identity.rs"]
mod configured_identity_tests;
#[path = "sdk/configured_projects.rs"]
mod configured_projects_tests;
#[path = "sdk/connector_sources.rs"]
mod connector_sources_tests;
#[path = "sdk/connector_sync_access.rs"]
mod connector_sync_access_tests;
#[path = "sdk/discovery.rs"]
mod discovery_tests;
#[path = "sdk/forms_public.rs"]
mod forms_public_tests;
#[path = "sdk/gateway_ingress.rs"]
mod gateway_ingress_tests;
#[path = "sdk/generic_sync_records.rs"]
mod generic_sync_records_tests;
#[path = "sdk/github_automation.rs"]
mod github_automation_tests;
#[path = "sdk/inbox.rs"]
mod inbox_tests;
#[path = "sdk/insights.rs"]
mod insights_tests;
#[path = "sdk/inspector_task_access.rs"]
mod inspector_task_access_tests;
#[path = "sdk/inspector.rs"]
mod inspector_tests;
#[path = "sdk/issues.rs"]
mod issue_api_tests;
#[path = "sdk/list_boards.rs"]
mod list_boards_tests;
#[path = "sdk/live_run_probe.rs"]
mod live_run_probe_tests;
#[path = "sdk/message_reactions.rs"]
mod message_reactions_tests;
#[path = "sdk/multi_select.rs"]
mod multi_select_tests;
#[path = "sdk/projects.rs"]
mod projects_tests;
#[path = "sdk/provider_sources.rs"]
mod provider_sources_tests;
#[path = "sdk/slack_delivery.rs"]
mod slack_delivery_tests;
#[path = "sdk/slack_sdk.rs"]
mod slack_sdk_tests;
#[path = "sdk/source_import.rs"]
mod source_import_tests;
#[path = "sdk/suggestions.rs"]
mod suggestions_tests;
#[path = "sdk/tenant_definitions.rs"]
mod tenant_definitions_tests;
#[path = "sdk/triage.rs"]
mod triage_tests;
#[path = "sdk/trogonai_source_backend.rs"]
mod trogonai_source_backend_tests;
#[path = "sdk/trogonai_sync_backend.rs"]
mod trogonai_sync_backend_tests;
#[path = "sdk/vercel_attachments.rs"]
mod vercel_attachments_tests;
#[path = "sdk/vercel_channels.rs"]
mod vercel_channels_tests;
#[path = "sdk/vercel_conformance.rs"]
mod vercel_conformance_tests;
#[path = "sdk/vercel_events.rs"]
mod vercel_events_tests;
#[path = "sdk/vercel_grants.rs"]
mod vercel_grants_tests;
#[path = "sdk/vercel_lists.rs"]
mod vercel_lists_tests;
#[path = "sdk/vercel_mentions.rs"]
mod vercel_mentions_tests;
#[path = "sdk/vercel_message_metadata.rs"]
mod vercel_message_metadata_tests;
#[path = "sdk/vercel_message_writes.rs"]
mod vercel_message_writes_tests;
#[path = "sdk/vercel_profiles.rs"]
mod vercel_profiles_tests;
#[path = "sdk/vercel_reads.rs"]
mod vercel_reads_tests;
#[path = "sdk/vercel_schedules.rs"]
mod vercel_schedules_tests;
#[path = "sdk/vercel_schemas.rs"]
mod vercel_schemas_tests;
#[path = "sdk/vercel_sync_inbox.rs"]
mod vercel_sync_inbox_tests;
#[path = "sdk/vercel_sync_records.rs"]
mod vercel_sync_records_tests;
#[path = "sdk/vercel_tasks.rs"]
mod vercel_tasks_tests;
#[path = "sdk/vercel_watchers.rs"]
mod vercel_watchers_tests;

use std::collections::BTreeSet;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use board_client::trogonai::board::v1alpha1 as api;
use board_domain::board::{AccessContext, Permission, Principal};
use board_runtime::{Store, access::Caller};
use board_server::{
    Gateway,
    auth::Authority,
    sign_in::{BrowserRoutes, TokenEntry},
};
use connectrpc::{ConnectError, ErrorCode, Protocol};
use sha2::{Digest as _, Sha256};
use ulid::Ulid;

fn dashboard_features() -> trogon_dashboard_auth::features::DashboardFeatures {
    trogon_dashboard_auth::features::DashboardFeatures::from_toml(
        "kind = 'DashboardFeatures'\n[spec]\nenabled = ['board']",
    )
    .unwrap()
}

fn with_dashboard(router: axum::Router) -> axum::Router {
    BrowserRoutes::WithoutSignIn(TokenEntry::Off).mount(router, None, &dashboard_features())
}

#[path = "sdk/thread_search.rs"]
mod thread_search_tests;
#[path = "sdk/workflow.rs"]
mod workflow_tests;

struct TestAuthority {
    owner: String,
    observer: String,
}

impl TestAuthority {
    fn machine_credential(&self) -> String {
        format!("{}.worker", self.observer)
    }

    fn project_credential(&self, environment: &str) -> String {
        format!("{}.project.{environment}", self.observer)
    }
}

#[async_trait::async_trait]
impl Authority for TestAuthority {
    async fn assignment_ids(&self) -> anyhow::Result<BTreeSet<String>, ConnectError> {
        Ok(["owner", "observer", "machine"]
            .into_iter()
            .map(str::to_owned)
            .collect())
    }
    async fn assignment_identity(
        &self,
        store: &Store,
        board: &str,
        id: &str,
    ) -> anyhow::Result<Option<Caller>, ConnectError> {
        match id {
            "owner" => self.caller(store, board, &self.owner, None).await.map(Some),
            "observer" => self.caller(store, board, &self.observer, None).await.map(Some),
            "machine" => {
                let mut caller = self.caller(store, board, &self.observer, None).await?;
                caller.access.principal = Principal::Workload(id.to_string().try_into().unwrap());
                Ok(Some(caller))
            }
            "vercel:project:prj_boardconformance:preview" => self
                .caller(store, board, &self.project_credential("preview"), None)
                .await
                .map(Some),
            "vercel:project:prj_boardconformance:production" => self
                .caller(store, board, &self.project_credential("production"), None)
                .await
                .map(Some),
            id if id
                .strip_prefix("grant-limit-person-")
                .and_then(|index| index.parse::<u8>().ok())
                .is_some_and(|index| index < 32) =>
            {
                let mut caller = self.caller(store, board, &self.observer, None).await?;
                caller.access.principal = Principal::Person(id.to_owned().try_into().unwrap());
                Ok(Some(caller))
            }
            _ => Ok(None),
        }
    }
    async fn recall(
        &self,
        store: &Store,
        board: &str,
        owner: &board_domain::watcher::Owner,
    ) -> anyhow::Result<Option<Caller>> {
        if !matches!(&owner.principal, Principal::Workload(id) if id.as_str() == "machine") {
            return Ok(None);
        }
        let caller = self
            .caller(store, board, &self.machine_credential(), owner.profile.as_deref())
            .await?;
        Ok((caller.owner() == *owner).then_some(caller))
    }
    /// Browser tests sign in by setting the session cookie to the SHA-256 of one of these tokens.
    async fn session_caller(
        &self,
        store: &Store,
        board: &str,
        session: &board_server::sign_in::SessionId,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        let token = [
            self.owner.clone(),
            self.observer.clone(),
            self.machine_credential(),
            self.project_credential("preview"),
            self.project_credential("production"),
        ]
        .into_iter()
        .find(|token| URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes())) == session.as_str())
        .ok_or_else(|| ConnectError::new(ErrorCode::Unauthenticated, "browser session expired or unknown"))?;
        self.caller(store, board, &token, profile).await
    }
    async fn caller(&self, _: &Store, _: &str, token: &str, profile: Option<&str>) -> Result<Caller, ConnectError> {
        let is_owner = token == self.owner;
        let is_machine = token == self.machine_credential();
        let project_environment = ["preview", "production"]
            .into_iter()
            .find(|env| token == self.project_credential(env));
        if (!is_owner && !is_machine && project_environment.is_none() && token != self.observer) || profile.is_some() {
            return Err(ConnectError::new(
                ErrorCode::Unauthenticated,
                "test principal unavailable",
            ));
        }
        let principal = if is_owner { "owner" } else { "observer" };
        let permissions = BTreeSet::from([
            Permission::Read,
            Permission::React,
            Permission::Post,
            Permission::Manage,
            Permission::Label,
        ]);
        Ok(Caller {
            access: AccessContext {
                github: None,
                principal: if let Some(env) = project_environment {
                    Principal::Workload(format!("vercel:project:prj_boardconformance:{env}").try_into().unwrap())
                } else if is_machine {
                    Principal::Workload("machine".to_string().try_into().unwrap())
                } else {
                    Principal::Person(principal.to_owned().try_into().unwrap())
                },
                groups: BTreeSet::new(),
                role_cap: permissions,
                delegated_cap: None,
            },
            profile_details: None,
            credential_until: None,
            can_create_board: is_owner,
            profile: None,
        })
    }
}

#[tokio::test]
async fn connect_and_grpc_share_authenticated_jetstream_writes_reads_and_tombstones() {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await.unwrap();
    let handler = Arc::new(Gateway {
        store,
        auth: auth.clone(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let router = handler.router();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None).unwrap();
    let grpc = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.owner), None).unwrap();
    let denied = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.observer), None).unwrap();
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None).unwrap();
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let request = api::GetBoardRequest {
        board_id: board.clone(),
        ..Default::default()
    };
    assert_eq!(
        anonymous.get_board(request.clone()).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    let invalid_create = api::MutateBoardRequest {
        board_id: board.replacen("brd_", "thr_", 1),
        action: Some(api::mutate_board_request::Action::CreateName("Legacy".into())),
        ..Default::default()
    };
    assert_eq!(
        client.mutate_board(invalid_create).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    let created = client
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Coordination".into())),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_rest_schedule_cancel(&client, &endpoint, &auth.owner, &board).await;
    let post = api::WriteMessageRequest {
        board_id: board.clone(),
        idempotency_key: Some("initial".into()),
        action: Some(
            api::Post {
                channel: "dev/check".into(),
                content: buffa::MessageField::some(api::Content {
                    markdown: "text visible to @owner".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    };
    let original = client.write_message(post.clone()).await.unwrap().into_owned();
    let replay = grpc.write_message(post).await.unwrap().into_owned();
    assert_eq!(original, replay);
    let thread = original.thread_id.clone();
    assert!(thread.starts_with("thr_"));
    assert!(!original.cursor.is_empty());
    let nats = broker.jetstream().await.client();
    let _micro = handler.micro(&nats).await.unwrap();
    let retired = nats
        .request("trogonai.board.v1.GetBoard", request.encode_to_vec().into())
        .await;
    assert!(matches!(retired, Err(error) if error.kind() == async_nats::RequestErrorKind::NoResponders));
    check_stream_transports(&nats, &auth.owner, &endpoint, &board, &created.cursor, &original.cursor).await;
    assert_eq!(
        grpc.get_board(request.clone()).await.unwrap().into_owned().channels,
        ["dev/check"]
    );
    assert_eq!(
        denied.get_board(request).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let read = api::GetThreadRequest {
        board_id: board.clone(),
        thread_id: thread.clone(),
        ..Default::default()
    };
    assert_eq!(
        denied.get_thread(read.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let result = grpc.get_thread(read.clone()).await.unwrap().into_owned();
    assert_eq!(
        result.messages[0].content.as_option().unwrap().markdown,
        "text visible to @owner"
    );
    let listen = api::WaitRequest {
        board_id: board.clone(),
        after: Some(created.cursor.clone()),
        timeout_ms: 3000,
        filter: buffa::MessageField::some(api::Filter {
            mention: Some("owner".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        client
            .wait(listen)
            .await
            .unwrap()
            .into_owned()
            .event
            .as_option()
            .unwrap()
            .cursor,
        original.cursor
    );
    let delete = api::WriteMessageRequest {
        board_id: board.clone(),
        thread_id: thread.clone(),
        action: Some(
            api::Delete {
                message_id: thread,
                if_revision: Some(1),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    };
    client.write_message(delete).await.unwrap();
    assert!(
        grpc.get_thread(read).await.unwrap().into_owned().messages[0]
            .content
            .as_option()
            .is_none()
    );
    let log = grpc
        .read_events(api::ReadEventsRequest {
            board_id: board.clone(),
            after: Some(created.cursor),
            limit: 64,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(log.events.iter().any(|event| event.kind == "message.posted"));
    for event in log.events {
        if let Some(message) = event.message.into_option() {
            assert!(message.content.as_option().is_none());
            assert!(message.mentions.is_empty());
        }
    }
    assert_metadata_api(&client, &grpc, &denied, &endpoint, &auth.owner, &board).await;
    assert_schema_and_rest(&client, &grpc, &endpoint, &auth.owner, &board).await;
    forms_public_tests::verify(&client, &grpc, &denied, &endpoint, &auth.owner, &board, &nats).await;
    suggestions_tests::verify(&client, &grpc, &denied, &endpoint, &auth.owner, &board).await;
    #[cfg(unix)]
    assert_task_run(&client, &board).await;
    server.abort();
}

async fn assert_rest_schedule_cancel(client: &board_client::BoardClient, endpoint: &str, bearer: &str, board: &str) {
    let id = format!("sch_{}", Ulid::generate().to_string().to_lowercase());
    let due = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 60_000;
    client
        .create_schedule(api::CreateScheduleRequest {
            board_id: board.into(),
            schedule_id: id.clone(),
            spec: buffa::MessageField::some(api::ScheduleSpec {
                first_at_ms: due,
                target: Some(api::schedule_spec::Target::Channel("dev".into())),
                content: buffa::MessageField::some(api::Content {
                    markdown: "follow up".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let response = reqwest::Client::new()
        .post(format!("{endpoint}/v1alpha1/boards/{board}/schedules/{id}:cancel"))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        http::StatusCode::OK,
        "the cancellation route must select CancelSchedule"
    );
    let canceled: api::Schedule = response.json().await.unwrap();
    assert_eq!(canceled.state.as_known(), Some(api::schedule::State::Canceled));
}

async fn check_stream_transports(
    nats: &async_nats::Client,
    bearer: &str,
    endpoint: &str,
    board: &str,
    after: &str,
    expected: &str,
) {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {bearer}").as_str());
    headers.insert("Content-Type", grpc_nats_micro::ContentType::Protobuf.header_value());
    let request = api::TailRequest {
        board_id: board.into(),
        after: Some(after.into()),
        filter: buffa::MessageField::some(api::Filter {
            mention: Some("owner".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let inbox = nats.new_inbox();
    let mut replies = nats.subscribe(inbox.clone()).await.unwrap();
    nats.publish_with_reply_and_headers(
        "trogonai.board.v1alpha1.Tail",
        inbox,
        headers,
        request.encode_to_vec().into(),
    )
    .await
    .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(10), replies.next())
        .await
        .unwrap()
        .unwrap();
    let received = api::Event::decode_from_slice(&message.payload).unwrap();
    assert_eq!(received.cursor, expected);

    let mut response = reqwest::Client::new()
        .post(format!("{endpoint}/v1alpha1/boards/{board}/events:tail"))
        .bearer_auth(bearer)
        .json(&serde_json::json!({"after":after,"filter":{"mention":"owner"}}))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()[http::header::CONTENT_TYPE], "application/x-ndjson");
    let mut line = Vec::new();
    while !line.contains(&b'\n') {
        line.extend(response.chunk().await.unwrap().unwrap());
    }
    let received: api::Event = serde_json::from_slice(line.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert_eq!(received.cursor, expected);
}

async fn assert_schema_and_rest(
    client: &board_client::BoardClient,
    grpc: &board_client::BoardClient,
    endpoint: &str,
    token: &str,
    board: &str,
) {
    let rest = reqwest::Client::new();
    let board_response = rest
        .get(format!("{endpoint}/v1alpha1/boards/{board}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let board_json: serde_json::Value = board_response.json().await.unwrap();
    assert_eq!(board_json["id"], board);
    let url = format!("{endpoint}/v1alpha1/boards/{board}/messages:write");
    let post = serde_json::json!({"post":{"channel":"rest","content":{"markdown":"REST retry"}}});
    let mut ids = Vec::new();
    for _ in 0..2 {
        let resp = rest
            .post(&url)
            .bearer_auth(token)
            .header("idempotency-key", "rest-create")
            .json(&post)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        ids.push(resp.json::<api::WriteResponse>().await.unwrap());
    }
    assert_eq!(ids[0], ids[1]);
    assert!(ids[0].thread_id.starts_with("thr_"));
    let thread = &ids[0].thread_id;
    let reply = api::WriteMessageRequest {
        board_id: board.into(),
        thread_id: thread.clone(),
        idempotency_key: Some("auto-reply".into()),
        action: Some(
            api::Reply {
                content: buffa::MessageField::some(api::Content {
                    markdown: "reply".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    };
    let created = client.write_message(reply.clone()).await.unwrap().into_owned();
    let repeated = grpc.write_message(reply).await.unwrap().into_owned();
    assert_eq!(created, repeated);
    assert!(created.message_id.starts_with("msg_"));
    let nested = client
        .write_message(api::WriteMessageRequest {
            board_id: board.into(),
            thread_id: created.message_id,
            action: Some(
                api::Reply {
                    content: buffa::MessageField::some(api::Content {
                        markdown: "nested".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(nested.thread_id, *thread);
    let reference = "structured@1";
    let definition = serde_json::json!({"type":"integer"});
    let request = api::RegisterSchemaRequest {
        reference: reference.into(),
        definition: buffa::MessageField::some(serde_json::from_value(definition.clone()).unwrap()),
        ..Default::default()
    };
    client.register_schema(request.clone()).await.unwrap();
    let fetched = grpc
        .get_schema(api::GetSchemaRequest {
            reference: reference.into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(
        serde_json::to_value(fetched.definition.as_option().unwrap()).unwrap(),
        definition
    );
    let mut changed = request;
    changed.definition =
        buffa::MessageField::some(serde_json::from_value(serde_json::json!({"type":"string"})).unwrap());
    assert_eq!(
        client.register_schema(changed).await.unwrap_err().code,
        ErrorCode::AlreadyExists
    );
    assert_eq!(
        client
            .get_schema(api::GetSchemaRequest {
                reference: "missing@1".into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    let actors = grpc
        .list_actors(api::ListActorsRequest {
            board_id: board.into(),
            handle: Some("owner".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(actors.actors.iter().any(|name| name == "owner"));
}

#[cfg(unix)]
async fn assert_task_run(client: &board_client::BoardClient, board: &str) {
    let spec = br#"[{"key":"work","text":"build"},{"text":"check","needs":[{"key":"work"}]}]"#;
    let ids = create_plan(client, board, "worker", "build", spec).await.unwrap();
    assert_eq!(create_plan(client, board, "worker", "build", spec).await.unwrap(), ids);
    let command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "test \"$BOARD_TASK\" = \"$1\" && test -z \"${BOARD_TOKEN+x}\" && sleep 2".into(),
        "work".into(),
        ids[0].clone(),
    ];
    let code = run(
        client,
        board,
        RunTarget::Task(ids[0].clone()),
        1500,
        "build-run",
        Some("built"),
        &command,
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
    let state = client
        .get_thread(api::GetThreadRequest {
            board_id: board.into(),
            thread_id: board_domain::board::task_thread_id(&ids[0]).unwrap(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let task = state.task.as_option().unwrap();
    assert_eq!(task.state, "completed");
    assert_eq!(task.id, ids[0]);
    assert_eq!(task.thread_id, state.thread_id);
    assert!(state.messages.iter().any(|message| {
        message
            .content
            .as_option()
            .is_some_and(|content| content.markdown == "built")
    }));
    let target = RunTarget::Ready {
        channel: "worker".into(),
        labels: Default::default(),
        wait_ms: 2000,
    };
    let fail = vec!["/bin/sh".into(), "-c".into(), "exit 7".into()];
    assert_eq!(
        run(client, board, target, 2500, "review-run", None, &fail)
            .await
            .unwrap(),
        7
    );
    let failed = client
        .get_thread(api::GetThreadRequest {
            board_id: board.into(),
            thread_id: board_domain::board::task_thread_id(&ids[1]).unwrap(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let task = failed.task.as_option().unwrap();
    assert_eq!(task.state, "failed");
    assert_eq!(task.id, ids[1]);
    assert_eq!(task.needs, [ids[0].clone()]);

    let cancel_id = create_plan(client, board, "worker", "cancellable", br#"[{"text":"wait"}]"#)
        .await
        .unwrap()
        .remove(0);
    let temp = tempfile::tempdir().unwrap();
    let marker = temp.path().join("started");
    let wait_command = vec![
        "/bin/sh".into(),
        "-c".into(),
        "touch \"$1\"; sleep 30".into(),
        "cancel-test".into(),
        marker.to_str().unwrap().into(),
    ];
    let runner = run(
        client,
        board,
        RunTarget::Task(cancel_id.clone()),
        1500,
        "cancel-run",
        None,
        &wait_command,
    );
    let cancel = async {
        while !marker.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let request: api::ChangeTaskRequest = serde_json::from_value(serde_json::json!({
            "boardId":board,"taskId":cancel_id,"cancel":{}
        }))
        .unwrap();
        client.change_task(request).await.unwrap();
    };
    let (result, _) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(runner, cancel)
    })
    .await
    .expect("worker terminates soon after losing its lease");
    assert!(result.is_err());
}

async fn assert_metadata_api(
    client: &board_client::BoardClient,
    grpc: &board_client::BoardClient,
    guest: &board_client::BoardClient,
    endpoint: &str,
    credential: &str,
    board: &str,
) {
    let catalog_board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    client
        .mutate_board(api::MutateBoardRequest {
            board_id: catalog_board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName(format!(
                "Metadata for {board}"
            ))),
            ..Default::default()
        })
        .await
        .unwrap();
    let board = catalog_board.as_str();
    let url = format!("{endpoint}/v1alpha1/boards/{board}/metadata/priority");
    let http = reqwest::Client::new();
    let response=http.put(&url).bearer_auth(credential).json(&serde_json::json!({"entry":{"name":"Priority","description":"First response","singleSelectField":{"options":["urgent","normal"]}}})).send().await.unwrap().error_for_status().unwrap();
    let saved = response.json::<api::IssueMetadata>().await.unwrap();
    assert_eq!(saved.revision, 1);
    let request = api::GetIssueMetadataRequest {
        board_id: board.into(),
        id: "priority".into(),
        ..Default::default()
    };
    assert_eq!(
        grpc.get_issue_metadata(request.clone()).await.unwrap().into_owned(),
        saved
    );
    assert_eq!(
        guest.get_issue_metadata(request.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let listed = client
        .list_issue_metadata(api::ListIssueMetadataRequest {
            board_id: board.into(),
            kind: Some(api::MetadataKind::Field.into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(listed.entries, [saved]);
    let deleted = http
        .delete(&url)
        .query(&[("ifRevision", "1")])
        .bearer_auth(credential)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<api::DeletedIssueMetadata>()
        .await
        .unwrap();
    assert_eq!(deleted.revision, 2);
    assert_eq!(
        client.get_issue_metadata(request).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}
