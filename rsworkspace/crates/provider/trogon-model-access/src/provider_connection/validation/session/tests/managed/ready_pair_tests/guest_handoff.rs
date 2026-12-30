//! Forward one ACP review through the measured guest and its local TLS provider.

use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use async_nats::Client;
use buffa::Message as _;
use futures_util::StreamExt;
use grpc_nats_micro::{ContentType, status_codec::decode_reply};
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, oneshot},
};
use tokio_rustls::rustls::pki_types::ServerName;
use trogonai_proto::model_access::provider_management::v1alpha1::{RunSessionTurnRequest, RunSessionTurnResponse};
use uuid::Uuid;

use super::{
    super::{Routes, provider_wire::ProviderWire},
    peer,
};
use crate::provider_connection::{
    session_rpc,
    transport::{
        ProviderTransport,
        tests::{custody_tests::SessionCustody, read_request},
    },
    validation::issuer::tests::local_tls_fixture,
};

/// The owner takes the route and identity from Ready admission before receiving the prompt.
#[derive(Clone)]
pub(super) struct PinnedSessionTurn {
    pub(super) expected: super::super::plan::ExpectedTurn,
    pub(super) key: trogon_session_store::SessionKey,
    pub(super) tenant: String,
    pub(super) person: String,
    pub(super) project: String,
    pub(super) connection: String,
    pub(super) revision: u64,
}

/// Use the restricted relay to exercise the actual signed Session endpoint.
pub(super) async fn request_turn(
    client: &Client,
    pinned: &PinnedSessionTurn,
    turn: Uuid,
    prompt: &str,
) -> Result<(RunSessionTurnRequest, async_nats::Message)> {
    let query = RunSessionTurnRequest {
        parent_node_id: pinned.project.clone(),
        connection_id: pinned.connection.clone(),
        expected_revision: pinned.revision,
        turn_id: turn.to_string(),
        prompt: prompt.into(),
    };
    let subject = format!(
        "{}.model_access.v1.{}.ProviderSessionService.RunSessionTurn",
        pinned.tenant, pinned.person
    );
    let inbox = format!(
        "_INBOX.{}.{}.guest-handoff.{}",
        pinned.tenant,
        pinned.person,
        Uuid::new_v4().simple()
    );
    let mut replies = client.subscribe(inbox.clone()).await?;
    client
        .publish_with_reply(subject, inbox, query.encode_to_vec().into())
        .await?;
    let reply = tokio::time::timeout(Duration::from_secs(90), replies.next())
        .await
        .map_err(|_| anyhow!("Session RPC turn timed out"))?
        .ok_or_else(|| anyhow!("missing Session RPC reply"))?;
    Ok((query, reply))
}

async fn run(client: &Client, pinned: &PinnedSessionTurn, turn: Uuid, prompt: &str) -> Result<RunSessionTurnResponse> {
    let (query, reply) = request_turn(client, pinned, turn, prompt).await?;
    let response: RunSessionTurnResponse = decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf)
        .map_err(|_| anyhow!("Session RPC reply failed"))?;
    ensure!(
        session_rpc::matches(&query, &response),
        "sealed Session response did not correlate with the pinned turn"
    );
    ensure!(!response.text.trim().is_empty(), "empty sealed Session text");
    Ok(response)
}

/// Accept one framed prompt from this responder only. Keep the authenticated
/// Session connection out of the ACP handler and bind it to a single turn.
pub(super) async fn serve(
    mut incoming: mpsc::Receiver<(String, oneshot::Sender<String>)>,
    client: Client,
    routes: &Routes,
    row: ProviderWire,
    pinned: PinnedSessionTurn,
    custody: &SessionCustody,
) -> Result<String> {
    let (prompt, reply) = tokio::time::timeout(Duration::from_secs(90), incoming.recv())
        .await?
        .ok_or_else(|| anyhow!("no ACP prompt"))?;
    let text = serve_turn(Endpoint::Rpc(client), routes, row, pinned, custody, prompt).await?;
    reply.send(text.clone()).map_err(|_| anyhow!("ACP handler closed"))?;
    Ok(text)
}

pub(super) enum Endpoint {
    Rpc(Client),
    Owned(session_rpc::OwnedSessionTurn),
}

pub(super) struct Upstream {
    listener: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    row: ProviderWire,
}

impl Upstream {
    /// Build the local TLS upstream and its one-shot transport without installing it.
    pub(super) async fn prepare(row: ProviderWire) -> Result<(Self, ProviderTransport)> {
        let (listener, connector, acceptor) = local_tls_fixture(row.host()).await;
        let transport = ProviderTransport::for_local_tls_fixture(
            row.uri(),
            listener.local_addr()?,
            ServerName::try_from(row.host())?,
            connector,
            Duration::from_secs(60),
        );
        Ok((
            Self {
                listener,
                acceptor,
                row,
            },
            transport,
        ))
    }

    pub(super) async fn install(routes: &Routes, row: ProviderWire) -> Result<Self> {
        let (upstream, transport) = Self::prepare(row).await?;
        routes.set_turn_transport(transport);
        Ok(upstream)
    }

    pub(super) async fn answer(
        self,
        turn: Uuid,
        pinned: &PinnedSessionTurn,
        custody: &SessionCustody,
        prompt: &str,
    ) -> Result<String> {
        self.answer_as(turn, pinned, custody, prompt, "session-remy").await
    }

    pub(super) async fn answer_as(
        self,
        turn: Uuid,
        pinned: &PinnedSessionTurn,
        custody: &SessionCustody,
        prompt: &str,
        role: &str,
    ) -> Result<String> {
        let Self {
            listener,
            acceptor,
            row,
        } = self;
        let (socket, _) = listener.accept().await?;
        let mut tls = acceptor.accept(socket).await?;
        let (headers, body) = read_request(&mut tls, row.body(prompt).len()).await;
        row.assert_request(&headers, &body, prompt, custody);
        let text = peer::session_model(role, prompt).await?;
        ensure!(!text.trim().is_empty(), "empty model output");
        // The Session journal scopes the caller's RPC UUID to the owner
        // and Session. Pin that identity separately from the wire reply.
        let scope = format!(
            "trogonai.session.primary-turn.v1\0{}\0{}\0{}",
            pinned.tenant, pinned.person, pinned.key
        );
        let journal_id = trogon_decider_runtime::CommandId::derive(&turn, scope.as_bytes()).as_uuid();
        ensure!(
            pinned.expected.set((journal_id, text.clone())).is_ok(),
            "duplicate provider turn"
        );
        tls.write_all(&row.reply_with_text(&text, "", 1)).await?;
        tls.shutdown().await?;
        Ok::<_, anyhow::Error>(text)
    }
}

/// Install the local TLS upstream before either path can execute the guest.
pub(super) async fn serve_turn(
    endpoint: Endpoint,
    routes: &Routes,
    row: ProviderWire,
    pinned: PinnedSessionTurn,
    custody: &SessionCustody,
    prompt: String,
) -> Result<String> {
    let provider = Upstream::install(routes, row).await?;
    let turn = Uuid::new_v4();
    let upstream = provider.answer(turn, &pinned, custody, &prompt);
    let dispatch = async {
        match endpoint {
            Endpoint::Rpc(client) => {
                let response = run(&client, &pinned, turn, &prompt).await?;
                Ok::<_, anyhow::Error>((response.text, response.model))
            }
            Endpoint::Owned(owned) => {
                let revision = trogon_decider_runtime::StreamPosition::try_new(pinned.revision).unwrap();
                let response = owned
                    .run(revision, turn, prompt.clone())
                    .await
                    .map_err(|_| anyhow!("owned Session turn failed"))?;
                Ok((response.text, response.model))
            }
        }
    };
    let ((sealed, model), text) = tokio::try_join!(dispatch, upstream)?;
    ensure!(
        sealed == text && model == row.model_name(),
        "unexpected sealed provider response"
    );
    Ok(sealed)
}
