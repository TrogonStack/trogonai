//! Sandbox binding over NATS request-reply.
//!
//! The sandbox crates bind masked secrets only when a lease is created: a
//! `SecretBinding` in the sandbox spec, resolved by the worker through the
//! credential broker (`trogon-sandbox-credential-broker` issues pull tokens
//! and is keyed by provider and tenant, not by lease). No request attaches a
//! masked environment variable to a lease that is already running. So this
//! adapter asks the sandbox side, on [`SANDBOX_BIND_SUBJECT`], to do it. The
//! contract is `sandbox_binding.proto`. The request carries the `SecretRef`,
//! the variable name, the session id and the idempotency key derived from the
//! attempt, which the sandbox side uses to bind once however often it is asked.
//! It never carries the value.

use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{
    IdempotencyKey, LeaseId, SecretRef, SecretVersion, SessionId, UseFailureReason, UseKind, VariableName,
};
use trogon_nats::RequestClient;
use trogonai_proto::agent_vault::SandboxBindReplyCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use super::{DEFAULT_REPLY_TIMEOUT, request_reply};
use crate::ports::SandboxBindingProcessor;

/// The subject the sandbox side answers binding requests on. Each lease's proxy subscribes without a queue group and
/// only the one serving the request's session replies.
pub const SANDBOX_BIND_SUBJECT: &str = "agent_vault.processor.sandbox_binding.Bind";

/// Asks the sandbox side to bind a secret into a session's lease.
#[derive(Clone)]
pub struct NatsSandboxBinding<C> {
    client: C,
    subject: String,
    timeout: Duration,
}

impl<C: RequestClient> NatsSandboxBinding<C> {
    pub fn new(client: C) -> Self {
        Self {
            client,
            subject: SANDBOX_BIND_SUBJECT.to_owned(),
            timeout: DEFAULT_REPLY_TIMEOUT,
        }
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    async fn run(
        &self,
        secret_ref: &SecretRef,
        secret_version: SecretVersion,
        variable_name: &VariableName,
        session_id: &SessionId,
        key: &IdempotencyKey,
    ) -> Result<LeaseId, UseFailureReason> {
        let unavailable = UseFailureReason::LeaseUnavailable;
        let request = proto::SandboxBindRequest {
            secret_ref: secret_ref.as_str().to_owned(),
            variable_name: variable_name.as_str().to_owned(),
            session_id: session_id.as_str().to_owned(),
            idempotency_key: key.as_str().to_owned(),
            secret_version: secret_version.get(),
        };
        let reply: Option<proto::SandboxBindReply> =
            request_reply(&self.client, &self.subject, self.timeout, &request).await;
        match reply.and_then(|reply| reply.outcome) {
            Some(SandboxBindReplyCase::Bound(bound)) => LeaseId::parse(bound.lease_id.clone()).map_err(|_| unavailable),
            Some(SandboxBindReplyCase::Failed(failed)) => {
                let reason = UseFailureReason::try_from(&failed.reason).unwrap_or(unavailable);
                Err(if reason.applies_to(UseKind::EnvironmentBind) {
                    reason
                } else {
                    unavailable
                })
            }
            None => Err(unavailable),
        }
    }
}

impl<C: RequestClient> SandboxBindingProcessor for NatsSandboxBinding<C> {
    fn bind<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        secret_version: SecretVersion,
        variable_name: &'a VariableName,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<LeaseId, UseFailureReason>> {
        self.run(secret_ref, secret_version, variable_name, session_id, key)
            .boxed()
    }
}
