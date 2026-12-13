//! Authorizing with a workload authorization grant instead of a person.
//!
//! The grant (draft-carleton-workload-authz-grant) is a short-lived JWT the
//! agent's platform signs for one authorization server. Discovery is the same
//! as for the browser flow; what follows is one RFC 7523 JWT-bearer request
//! with no client authentication, and the access token that comes back is
//! filed like any other. No refresh token is issued: once the token runs out,
//! the next refusal is answered with a fresh grant.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Command, ProcessError, ProcessSpawn};
use trogonai_harness_types::Credential;

use super::constants::{GRANT_COMMAND_TIMEOUT, JWT_BEARER_GRANT, WAG_AUDIENCE_VARIABLE};
use super::{
    AuthorizationError, AuthorizationOptions, Authorizer, Discovered, Discovery, Form, Method, Payload, Redirects,
    TokenGrant, access_token, discover, optional_text_or, read_token_response, still_wanted, token_expires_at,
};
use crate::auth_metadata::requested_scope;
use crate::credentials::AuthorizationResult;
use crate::streamable_http::now_ms;

/// What one grant is asked for.
#[derive(Clone, Copy, Debug)]
pub struct WorkloadGrantRequest<'request> {
    /// The authorization server's issuer identifier, which the grant is aimed at.
    pub audience: &'request str,
    /// The program, with its arguments, that the server's configuration names
    /// to print the grant. A source that does not run programs ignores it.
    pub command: &'request [String],
}

/// Where a grant comes from: a program the platform provides, a broker, a test.
#[async_trait]
pub trait WorkloadGrantSource: Send + Sync {
    /// A fresh grant whose audience is `request.audience`.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::WorkloadGrantUnavailable`] when none can be had.
    async fn grant(
        &self,
        request: &WorkloadGrantRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<Credential, AuthorizationError>;
}

/// Running the grant command is the only process authorization starts, so
/// each way it can fail to run is said in those terms.
impl From<ProcessError> for AuthorizationError {
    fn from(error: ProcessError) -> Self {
        let unavailable = |why: &str| Self::WorkloadGrantUnavailable(why.to_owned());
        match error {
            ProcessError::Cancelled => Self::Cancelled,
            ProcessError::Timeout(_) => unavailable("the grant command timed out"),
            ProcessError::NotFound(_) | ProcessError::SpawnFailed(_) => {
                unavailable("the grant command could not be run")
            }
        }
    }
}

/// A grant printed by the program the server's configuration names, with the
/// audience in `WAG_AUDIENCE`.
///
/// The program is the platform's: it holds whatever signs the grant, so the
/// agent's process never does. Its standard output, trimmed, is the grant.
pub struct CommandGrantSource {
    spawn: Arc<dyn ProcessSpawn>,
}

impl CommandGrantSource {
    /// A source that runs the configured grant command through `spawn`.
    #[must_use]
    pub fn new(spawn: Arc<dyn ProcessSpawn>) -> Self {
        Self { spawn }
    }
}

impl std::fmt::Debug for CommandGrantSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandGrantSource").finish_non_exhaustive()
    }
}

#[async_trait]
impl WorkloadGrantSource for CommandGrantSource {
    async fn grant(
        &self,
        request: &WorkloadGrantRequest<'_>,
        cancel: &CancelToken,
    ) -> Result<Credential, AuthorizationError> {
        let unavailable = |why: &str| AuthorizationError::WorkloadGrantUnavailable(why.to_owned());
        let (program, args) = request
            .command
            .split_first()
            .ok_or_else(|| unavailable("no grant command is configured"))?;
        let mut command = Command::new(program.clone()).timeout(GRANT_COMMAND_TIMEOUT);
        command.args = args.to_vec();
        command
            .env
            .insert(WAG_AUDIENCE_VARIABLE.to_owned(), request.audience.to_owned());
        let output = self.spawn.run_cancellable(command, cancel).await?;
        if !output.status.is_success() {
            return Err(unavailable("the grant command failed"));
        }
        let text = String::from_utf8(output.stdout).map_err(|_| unavailable("the grant command printed no text"))?;
        Credential::new(text.trim()).map_err(|_| unavailable("the grant command printed no grant"))
    }
}

impl Authorizer {
    /// Authorizes with a grant from the source this authorizer was given with
    /// [`Authorizer::with_workload_grant_source`], asked to run `command`.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::WorkloadGrantUnavailable`] when this authorizer
    /// was given no grant source, and otherwise as
    /// [`Authorizer::authorize_workload_from`].
    pub async fn authorize_workload(
        &self,
        options: &AuthorizationOptions<'_>,
        command: &[String],
        cancel: &CancelToken,
    ) -> Result<AuthorizationResult, AuthorizationError> {
        let source = self.workload_grants.as_deref().ok_or_else(|| {
            AuthorizationError::WorkloadGrantUnavailable("this host cannot get a workload grant".to_owned())
        })?;
        self.authorize_workload_from(options, source, command, cancel).await
    }

    /// Authorizes against `endpoint` with a workload authorization grant from
    /// `source`, asked to run `command`.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::JwtBearerUnsupported`] when the issuer does not
    /// list the JWT-bearer grant, [`AuthorizationError::WorkloadGrantUnavailable`]
    /// when no grant could be had, [`AuthorizationError::TokenExchangeRefused`]
    /// when the issuer refused it, and otherwise whatever discovery refused.
    pub async fn authorize_workload_from(
        &self,
        options: &AuthorizationOptions<'_>,
        source: &dyn WorkloadGrantSource,
        command: &[String],
        cancel: &CancelToken,
    ) -> Result<AuthorizationResult, AuthorizationError> {
        let wire = self.wire(cancel);
        let Discovered {
            endpoint,
            resource,
            metadata,
            ..
        } = match discover(wire, options, cancel).await? {
            Discovery::Found(found) => *found,
            Discovery::IssuerMismatch(mismatch) => return Ok(AuthorizationResult::IssuerMismatch(mismatch)),
        };
        if !metadata
            .grant_types_supported
            .iter()
            .any(|grant| grant == JWT_BEARER_GRANT)
        {
            return Err(AuthorizationError::JwtBearerUnsupported);
        }

        let assertion = source
            .grant(
                &WorkloadGrantRequest {
                    audience: &metadata.issuer,
                    command,
                },
                cancel,
            )
            .await?;
        still_wanted(cancel)?;
        // Keep what was held and widen it by what was demanded or configured,
        // as the browser flow does. The server's advertised scopes are not
        // added: a platform that asserts scopes, or a server with a default,
        // settles the rest. No refresh token is wanted.
        let scope = requested_scope(
            &options.config.scopes,
            options.challenge.scope.as_deref(),
            &[],
            options.previous_scope,
            false,
        )?;
        let mut form = Form::new();
        form.append_text("grant_type", JWT_BEARER_GRANT);
        form.append("assertion", assertion.expose().as_bytes());
        form.append_text("resource", &resource);
        if let Some(scope) = scope.as_deref() {
            form.append_text("scope", scope);
        }
        let response = wire
            .send(
                Method::Post,
                &metadata.token_endpoint,
                &Payload::Form {
                    body: form.body(),
                    authorization: None,
                },
                Redirects::Returned,
            )
            .await?;
        still_wanted(cancel)?;
        let (object, token_type) = read_token_response(&response)?;
        let grant = TokenGrant {
            client_id: None,
            client_secret: None,
            access_token: access_token(&object)?,
            refresh_token: None,
            scope: optional_text_or(&object, "scope", scope.as_deref().unwrap_or(""))?,
            token_type,
            token_endpoint_auth_method: "none".to_owned(),
            expires_at_ms: token_expires_at(&object, now_ms(self.clock.as_ref()))?,
        };
        Ok(AuthorizationResult::Credentials(Box::new(
            grant.into_credentials(endpoint, resource, *metadata),
        )))
    }
}
