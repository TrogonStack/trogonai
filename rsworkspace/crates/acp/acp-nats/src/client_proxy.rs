use crate::acp_prefix::AcpPrefix;
use crate::client_handler::ClientHandler;
use crate::constants::{RESUME_BACKOFF_MAX, RESUME_BACKOFF_MIN, STORE_ATTEMPT_TIMEOUT};
use crate::ext_method_name::ExtMethodName;
use crate::nats::StreamAssignment;
use crate::nats::client_ops;
use crate::nats::{FlushClient, PublishClient, RequestClient, headers_with_trace_context};
use crate::session_id::AcpSessionId;
use crate::wire::{encode_notification, merge_jsonrpc_headers};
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
use std::time::Duration;
use tracing::debug;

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
    fn prefix(&self) -> &AcpPrefix {
        &self.prefix
    }

    fn session_id(&self) -> &AcpSessionId {
        &self.session_id
    }

    async fn request<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        subject: &impl crate::nats::markers::ClientRequestable,
        method: &str,
        args: &Req,
    ) -> Result<Resp> {
        crate::nats::jsonrpc::jsonrpc_request_with_timeout(&self.nats, subject, method, args, self.timeout)
            .await
            .map_err(|e| match e {
                crate::nats::jsonrpc::JsonRpcRequestError::Agent(err) => err,
                other => to_acp_error(other),
            })
    }

    /// Sends a notification: stored in its subject's stream when one captures
    /// it (see [`Self::store`]), published on core NATS otherwise.
    async fn notify<S, Req>(&self, subject: &S, method: &str, args: &Req) -> Result<()>
    where
        S: crate::nats::markers::ClientPublishable + StreamAssignment,
        Req: serde::Serialize,
    {
        if S::STREAM.is_some() {
            return self.store(subject, method, args).await;
        }
        let encoded = encode_notification(method, args).map_err(to_acp_error)?;
        let headers = merge_jsonrpc_headers(headers_with_trace_context(), encoded.headers);
        self.nats
            .publish_with_headers(subject.to_string(), headers, encoded.body)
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
    async fn store<Req: serde::Serialize>(
        &self,
        subject: &impl crate::nats::markers::ClientPublishable,
        method: &str,
        args: &Req,
    ) -> Result<()> {
        let encoded = encode_notification(method, args).map_err(to_acp_error)?;
        let mut headers = merge_jsonrpc_headers(headers_with_trace_context(), encoded.headers);
        headers.insert(
            async_nats::header::NATS_MESSAGE_ID,
            uuid::Uuid::new_v4().to_string().as_str(),
        );
        let subject = subject.to_string();
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut backoff = RESUME_BACKOFF_MIN;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let failure = match self
                .nats
                .request_with_headers_and_timeout(
                    subject.clone(),
                    headers.clone(),
                    encoded.body.clone(),
                    left.min(STORE_ATTEMPT_TIMEOUT),
                )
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
                return Err(to_acp_error(format!("{method} was not stored on {subject}: {failure}")));
            }
            debug!(subject = %subject, error = %failure, "Storing a notification failed; trying again");
            tokio::time::sleep(backoff.min(left)).await;
            backoff = (backoff * 2).min(RESUME_BACKOFF_MAX);
        }
    }

    /// The subject an extension call goes out on, and the name whose
    /// [`ExtMethodName::protocol_method`] its body carries. Both come from the one
    /// stored name, so they always agree.
    fn ext_route(&self, method: &str) -> Result<(client_ops::ExtSubject, ExtMethodName)> {
        let name = ExtMethodName::new(method).map_err(|e| Error::invalid_params().data(e.to_string()))?;
        let subject = client_ops::ExtSubject::new(self.prefix(), self.session_id(), &name);
        Ok((subject, name))
    }
}

#[async_trait::async_trait]
impl<N: RequestClient + PublishClient + FlushClient + Sync> ClientHandler for NatsClientProxy<N> {
    async fn request_permission(&self, args: RequestPermissionRequest) -> Result<RequestPermissionResponse> {
        let s = client_ops::SessionRequestPermissionSubject::new(self.prefix(), self.session_id());
        self.request(&s, "session/request_permission", &args).await
    }

    async fn session_notification(&self, args: SessionNotification) -> Result<()> {
        let s = client_ops::SessionUpdateSubject::new(self.prefix(), self.session_id());
        self.notify(&s, "session/update", &args).await
    }

    async fn read_text_file(&self, args: ReadTextFileRequest) -> Result<ReadTextFileResponse> {
        let s = client_ops::FsReadTextFileSubject::new(self.prefix(), self.session_id());
        self.request(&s, "fs/read_text_file", &args).await
    }

    async fn write_text_file(&self, args: WriteTextFileRequest) -> Result<WriteTextFileResponse> {
        let s = client_ops::FsWriteTextFileSubject::new(self.prefix(), self.session_id());
        self.request(&s, "fs/write_text_file", &args).await
    }

    async fn create_terminal(&self, args: CreateTerminalRequest) -> Result<CreateTerminalResponse> {
        let s = client_ops::TerminalCreateSubject::new(self.prefix(), self.session_id());
        self.request(&s, "terminal/create", &args).await
    }

    async fn terminal_output(&self, args: TerminalOutputRequest) -> Result<TerminalOutputResponse> {
        let s = client_ops::TerminalOutputSubject::new(self.prefix(), self.session_id());
        self.request(&s, "terminal/output", &args).await
    }

    async fn release_terminal(&self, args: ReleaseTerminalRequest) -> Result<ReleaseTerminalResponse> {
        let s = client_ops::TerminalReleaseSubject::new(self.prefix(), self.session_id());
        self.request(&s, "terminal/release", &args).await
    }

    async fn wait_for_terminal_exit(&self, args: WaitForTerminalExitRequest) -> Result<WaitForTerminalExitResponse> {
        let s = client_ops::TerminalWaitForExitSubject::new(self.prefix(), self.session_id());
        self.request(&s, "terminal/wait_for_exit", &args).await
    }

    async fn kill_terminal(&self, args: KillTerminalRequest) -> Result<KillTerminalResponse> {
        let s = client_ops::TerminalKillSubject::new(self.prefix(), self.session_id());
        self.request(&s, "terminal/kill", &args).await
    }

    async fn elicitation_create(&self, args: CreateElicitationRequest) -> Result<CreateElicitationResponse> {
        let s = client_ops::ElicitationCreateSubject::new(self.prefix(), self.session_id());
        self.request(&s, "elicitation/create", &args).await
    }

    async fn elicitation_complete(&self, args: CompleteElicitationNotification) -> Result<()> {
        let s = client_ops::ElicitationCompleteSubject::new(self.prefix(), self.session_id());
        self.notify(&s, "elicitation/complete", &args).await
    }

    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
        let (s, name) = self.ext_route(&args.method)?;
        let result: serde_json::Value = self.request(&s, name.protocol_method(), &&*args.params).await?;
        let raw = serde_json::value::to_raw_value(&result).map_err(Error::into_internal_error)?;
        Ok(ExtResponse::new(raw.into()))
    }

    async fn ext_notification(&self, args: ExtNotification) -> Result<()> {
        let (s, name) = self.ext_route(&args.method)?;
        self.notify(&s, name.protocol_method(), &&*args.params).await
    }
}

#[cfg(test)]
mod tests;
