use crate::acp_prefix::AcpPrefix;
use crate::client_handler::ClientHandler;
use crate::constants::{RESUME_BACKOFF_MAX, RESUME_BACKOFF_MIN, STORE_ATTEMPT_TIMEOUT};
use crate::ext_method_name::ExtMethodName;
use crate::nats::jsonrpc::{JsonRpcRequestError, jsonrpc_request_with_timeout};
use crate::nats::{ClientMethod, FlushClient, PublishClient, RequestClient, headers_with_trace_context};
use crate::session_id::AcpSessionId;
use crate::wire::encode_notification;
use agent_client_protocol::v1::schema::{
    CompleteElicitationNotification, CreateElicitationRequest, CreateElicitationResponse, CreateTerminalRequest,
    CreateTerminalResponse, ExtNotification, ExtRequest, ExtResponse, KillTerminalRequest, KillTerminalResponse,
    ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest, ReleaseTerminalResponse,
    RequestPermissionRequest, RequestPermissionResponse, SessionNotification, TerminalOutputRequest,
    TerminalOutputResponse, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest,
    WriteTextFileResponse,
};
use agent_client_protocol::{Error, ErrorCode, Result};
use async_nats::jetstream::publish::PublishAck;
use async_nats::jetstream::response::Response;
use jsonrpc_nats::merge_jsonrpc_headers;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;
use tracing::debug;

/// The agent side's [`ClientHandler`] for one session: every call becomes a
/// message on that session's client subject for its [`ClientMethod`].
pub struct NatsClientProxy<N> {
    nats: N,
    session_id: AcpSessionId,
    prefix: AcpPrefix,
    timeout: Duration,
}

impl<N> NatsClientProxy<N> {
    pub fn new(nats: N, session_id: AcpSessionId, prefix: AcpPrefix, timeout: Duration) -> Self {
        Self {
            nats,
            session_id,
            prefix,
            timeout,
        }
    }
}

fn to_acp_error(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR, e.to_string())
}

impl<N: RequestClient + PublishClient + FlushClient> NatsClientProxy<N> {
    async fn request<Resp: DeserializeOwned>(&self, method: ClientMethod, args: &impl Serialize) -> Result<Resp> {
        let subject = method.subject(&self.prefix, &self.session_id);
        jsonrpc_request_with_timeout(&self.nats, &subject, method.protocol_method(), args, self.timeout)
            .await
            .map_err(|e| match e {
                JsonRpcRequestError::Agent(err) => err,
                other => to_acp_error(other),
            })
    }

    /// Sends a notification: stored in its method's stream when one captures
    /// it (see [`Self::store`]), published on core NATS otherwise.
    async fn notify(&self, method: ClientMethod, args: &impl Serialize) -> Result<()> {
        let subject = method.subject(&self.prefix, &self.session_id);
        let encoded = encode_notification(method.protocol_method(), args).map_err(to_acp_error)?;
        let headers = merge_jsonrpc_headers(headers_with_trace_context(), encoded.headers);
        if method.stream().is_some() {
            return self.store(&method, subject, headers, encoded.body).await;
        }
        self.nats
            .publish_with_headers(subject, headers, encoded.body)
            .await
            .map_err(to_acp_error)?;
        self.nats.flush().await.map_err(to_acp_error)?;
        Ok(())
    }

    /// Sends a notification into the stream that captures its subject, and
    /// returns once the stream has stored it, so a reader that was away while
    /// NATS restarted still gets it. Each try carries the same `Nats-Msg-Id`,
    /// so a try whose acknowledgement was lost and is sent again is stored
    /// once (ADR#0055). A try whose acknowledgement does not come within
    /// [`STORE_ATTEMPT_TIMEOUT`] is sent again, until the proxy's timeout.
    async fn store(
        &self,
        method: &ClientMethod,
        subject: String,
        mut headers: async_nats::HeaderMap,
        body: bytes::Bytes,
    ) -> Result<()> {
        headers.insert(
            async_nats::header::NATS_MESSAGE_ID,
            uuid::Uuid::new_v4().to_string().as_str(),
        );
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut backoff = RESUME_BACKOFF_MIN;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let attempt = left.min(STORE_ATTEMPT_TIMEOUT);
            let failure = match self
                .nats
                .request_with_headers_and_timeout(subject.clone(), headers.clone(), body.clone(), attempt)
                .await
            {
                Ok(reply) => match serde_json::from_slice::<Response<PublishAck>>(&reply.payload) {
                    Ok(Response::Ok(_)) => return Ok(()),
                    Ok(Response::Err { error }) => format!("the stream refused it: {error}"),
                    Err(e) => format!("unreadable acknowledgement: {e}"),
                },
                Err(e) => e.to_string(),
            };
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                let method = method.protocol_method();
                return Err(to_acp_error(format!("{method} was not stored on {subject}: {failure}")));
            }
            debug!(subject = %subject, error = %failure, "Storing a notification failed; trying again");
            tokio::time::sleep(backoff.min(left)).await;
            backoff = (backoff * 2).min(RESUME_BACKOFF_MAX);
        }
    }
}

/// An extension call's method: its subject and the body's method both come
/// from the one stored name, so they always agree.
fn ext(method: &str) -> Result<ClientMethod> {
    let name = ExtMethodName::new(method).map_err(|e| Error::invalid_params().data(e.to_string()))?;
    Ok(ClientMethod::Ext(name))
}

#[async_trait::async_trait]
impl<N: RequestClient + PublishClient + FlushClient + Sync> ClientHandler for NatsClientProxy<N> {
    async fn request_permission(&self, args: RequestPermissionRequest) -> Result<RequestPermissionResponse> {
        self.request(ClientMethod::SessionRequestPermission, &args).await
    }

    async fn session_notification(&self, args: SessionNotification) -> Result<()> {
        self.notify(ClientMethod::SessionUpdate, &args).await
    }

    async fn read_text_file(&self, args: ReadTextFileRequest) -> Result<ReadTextFileResponse> {
        self.request(ClientMethod::FsReadTextFile, &args).await
    }

    async fn write_text_file(&self, args: WriteTextFileRequest) -> Result<WriteTextFileResponse> {
        self.request(ClientMethod::FsWriteTextFile, &args).await
    }

    async fn create_terminal(&self, args: CreateTerminalRequest) -> Result<CreateTerminalResponse> {
        self.request(ClientMethod::TerminalCreate, &args).await
    }

    async fn terminal_output(&self, args: TerminalOutputRequest) -> Result<TerminalOutputResponse> {
        self.request(ClientMethod::TerminalOutput, &args).await
    }

    async fn release_terminal(&self, args: ReleaseTerminalRequest) -> Result<ReleaseTerminalResponse> {
        self.request(ClientMethod::TerminalRelease, &args).await
    }

    async fn wait_for_terminal_exit(&self, args: WaitForTerminalExitRequest) -> Result<WaitForTerminalExitResponse> {
        self.request(ClientMethod::TerminalWaitForExit, &args).await
    }

    async fn kill_terminal(&self, args: KillTerminalRequest) -> Result<KillTerminalResponse> {
        self.request(ClientMethod::TerminalKill, &args).await
    }

    async fn elicitation_create(&self, args: CreateElicitationRequest) -> Result<CreateElicitationResponse> {
        self.request(ClientMethod::ElicitationCreate, &args).await
    }

    async fn elicitation_complete(&self, args: CompleteElicitationNotification) -> Result<()> {
        self.notify(ClientMethod::ElicitationComplete, &args).await
    }

    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
        let result: serde_json::Value = self.request(ext(&args.method)?, &&*args.params).await?;
        let raw = serde_json::value::to_raw_value(&result).map_err(Error::into_internal_error)?;
        Ok(ExtResponse::new(raw.into()))
    }

    async fn ext_notification(&self, args: ExtNotification) -> Result<()> {
        self.notify(ext(&args.method)?, &&*args.params).await
    }
}

#[cfg(test)]
mod tests;
