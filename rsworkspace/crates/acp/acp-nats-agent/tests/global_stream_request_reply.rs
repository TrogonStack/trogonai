//! `acp-nats-server` provisions every ACP stream, GLOBAL included. The bridge
//! sends global methods (`session/new`, `initialize`) as core request/reply
//! on subjects GLOBAL captures, so JetStream's publish ack can answer the
//! request before the agent does.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::time::Duration;

use acp_nats::jetstream::provision::provision_streams;
use acp_nats::{AcpPrefix, AgentHandler, NatsJetStreamClient};
use acp_nats_agent::AgentSideNatsConnection;
use agent_client_protocol::Result;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, InitializeRequest, InitializeResponse,
    NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, StopReason,
};
use trogon_nats::test_support::JetStreamTestServer;

struct Agent;

#[async_trait::async_trait]
impl AgentHandler for Agent {
    async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse> {
        Ok(InitializeResponse::new(args.protocol_version))
    }
    async fn authenticate(&self, _args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        Ok(AuthenticateResponse::new())
    }
    async fn new_session(&self, _args: NewSessionRequest) -> Result<NewSessionResponse> {
        Ok(NewSessionResponse::new("s1"))
    }
    async fn prompt(&self, _args: PromptRequest) -> Result<PromptResponse> {
        Ok(PromptResponse::new(StopReason::EndTurn))
    }
    async fn cancel(&self, _args: CancelNotification) -> Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn session_new_is_answered_by_the_agent_when_every_stream_is_provisioned() {
    let server = JetStreamTestServer::start().await;
    let prefix = AcpPrefix::new("allstreams").unwrap();
    let jetstream = server.jetstream().await;
    provision_streams(&NatsJetStreamClient::new(jetstream.clone()), &prefix)
        .await
        .expect("provision every ACP stream");

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let (_conn, serve) = AgentSideNatsConnection::with_jetstream(
                Agent,
                server.client().await,
                NatsJetStreamClient::new(jetstream.clone()),
                prefix.clone(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );
            tokio::task::spawn_local(serve);
            tokio::time::sleep(Duration::from_millis(200)).await;

            let nats = server.client().await;
            let encoded = acp_nats::wire::encode_request(
                "session/new",
                jsonrpc_nats::RequestId::Number(1),
                &NewSessionRequest::new("/tmp"),
            )
            .unwrap();
            let reply = nats
                .request_with_headers("allstreams.v1.global.agent.session.new", encoded.headers, encoded.body)
                .await
                .expect("a reply");
            let body: serde_json::Value = serde_json::from_slice(&reply.payload).unwrap();
            assert_eq!(
                body["result"]["sessionId"], "s1",
                "the reply came from JetStream, not the agent: {body}"
            );
        })
        .await;
}

#[tokio::test]
async fn provisioning_stops_acks_on_a_global_stream_created_before() {
    let server = JetStreamTestServer::start().await;
    let prefix = AcpPrefix::new("oldglobal").unwrap();
    let jetstream = server.jetstream().await;
    let mut acking = acp_nats::nats::AcpStream::Global.config(&prefix);
    acking.no_ack = false;
    jetstream.create_stream(acking).await.expect("an older GLOBAL stream");

    provision_streams(&NatsJetStreamClient::new(jetstream.clone()), &prefix)
        .await
        .expect("provision over it");

    let mut global = jetstream
        .get_stream(acp_nats::nats::AcpStream::Global.stream_name(&prefix))
        .await
        .unwrap();
    assert!(global.info().await.unwrap().config.no_ack);
}
