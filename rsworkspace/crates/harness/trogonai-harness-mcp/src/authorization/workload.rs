//! Authorizing with a workload authorization grant instead of a person.
//!
//! The grant (draft-carleton-workload-authz-grant) is a short-lived JWT the
//! agent's platform signs for one authorization server. Discovery is the same
//! as for the browser flow; what follows is one RFC 7523 JWT-bearer request
//! with no client authentication, and the access token that comes back is
//! filed like any other. No refresh token is issued: once the token runs out,
//! the next refusal is answered with a fresh grant.

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Command, ProcessError, ProcessSpawn};
use trogonai_harness_types::Credential;

use super::constants::{GRANT_COMMAND_TIMEOUT, JWT_BEARER_GRANT, WAG_AUDIENCE_VARIABLE};
use super::{
    AuthorizationError, AuthorizationOptions, Authorizer, Discovered, Discovery, Form, Method, Payload, Redirects,
    access_token, discover, optional_text_or, read_token_response, still_wanted, token_expires_at,
};
use crate::auth_metadata::requested_scope;
use crate::credentials::{AuthorizationResult, Credentials};
use crate::streamable_http::now_ms;

/// Where a grant comes from: a program the platform provides, a broker, a test.
#[async_trait]
pub trait WorkloadGrantSource: Send + Sync {
    /// A fresh grant whose audience is `audience`, the authorization server's
    /// issuer identifier.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::WorkloadGrantUnavailable`] when none can be had.
    async fn grant(&self, audience: &str, cancel: &CancelToken) -> Result<Credential, AuthorizationError>;
}

/// A grant printed by a program, with the audience in `WAG_AUDIENCE`.
///
/// The program is the platform's: it holds whatever signs the grant, so the
/// agent's process never does. Its standard output, trimmed, is the grant.
struct CommandGrantSource<'run> {
    spawn: &'run dyn ProcessSpawn,
    command: &'run [String],
}

#[async_trait]
impl WorkloadGrantSource for CommandGrantSource<'_> {
    async fn grant(&self, audience: &str, cancel: &CancelToken) -> Result<Credential, AuthorizationError> {
        let unavailable = |why: &str| AuthorizationError::WorkloadGrantUnavailable(why.to_owned());
        let (program, args) = self
            .command
            .split_first()
            .ok_or_else(|| unavailable("no grant command is configured"))?;
        let mut command = Command::new(program.clone()).timeout(GRANT_COMMAND_TIMEOUT);
        command.args = args.to_vec();
        command
            .env
            .insert(WAG_AUDIENCE_VARIABLE.to_owned(), audience.to_owned());
        let output = self
            .spawn
            .run_cancellable(command, cancel)
            .await
            .map_err(|error| match error {
                ProcessError::Cancelled => AuthorizationError::Cancelled,
                ProcessError::Timeout(_) => unavailable("the grant command timed out"),
                ProcessError::NotFound(_) | ProcessError::SpawnFailed(_) => {
                    unavailable("the grant command could not be run")
                }
            })?;
        if !output.status.is_success() {
            return Err(unavailable("the grant command failed"));
        }
        let text = String::from_utf8(output.stdout).map_err(|_| unavailable("the grant command printed no text"))?;
        Credential::new(text.trim()).map_err(|_| unavailable("the grant command printed no grant"))
    }
}

impl Authorizer {
    /// Authorizes with a grant printed by `command`, run through the spawner
    /// this authorizer was given with [`Authorizer::with_process_spawn`].
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::WorkloadGrantUnavailable`] when this authorizer
    /// cannot run programs, and otherwise as [`Authorizer::authorize_workload`].
    pub async fn authorize_workload_command(
        &self,
        options: &AuthorizationOptions<'_>,
        command: &[String],
        cancel: &CancelToken,
    ) -> Result<AuthorizationResult, AuthorizationError> {
        let spawn = self.spawn.as_deref().ok_or_else(|| {
            AuthorizationError::WorkloadGrantUnavailable("this host cannot run a grant command".to_owned())
        })?;
        self.authorize_workload(options, &CommandGrantSource { spawn, command }, cancel)
            .await
    }

    /// Authorizes against `endpoint` with a workload authorization grant.
    ///
    /// # Errors
    ///
    /// [`AuthorizationError::JwtBearerUnsupported`] when the issuer does not
    /// list the JWT-bearer grant, [`AuthorizationError::WorkloadGrantUnavailable`]
    /// when no grant could be had, [`AuthorizationError::TokenExchangeRefused`]
    /// when the issuer refused it, and otherwise whatever discovery refused.
    pub async fn authorize_workload(
        &self,
        options: &AuthorizationOptions<'_>,
        source: &dyn WorkloadGrantSource,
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

        let assertion = source.grant(&metadata.issuer, cancel).await?;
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
        Ok(AuthorizationResult::Credentials(Box::new(Credentials {
            endpoint,
            resource,
            client_id: None,
            client_secret: None,
            access_token: access_token(&object)?,
            refresh_token: None,
            scope: optional_text_or(&object, "scope", scope.as_deref().unwrap_or(""))?,
            token_type,
            token_endpoint_auth_method: "none".to_owned(),
            expires_at_ms: token_expires_at(&object, now_ms(self.clock.as_ref()))?,
            issuer: metadata.issuer,
            authorization_endpoint: metadata.authorization_endpoint,
            token_endpoint: metadata.token_endpoint,
            revocation_endpoint: metadata.revocation_endpoint,
        })))
    }
}
