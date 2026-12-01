//! Asking a server to complete a prompt argument or a template variable.
//!
//! Completion is the one feature call that is planned and made in the same
//! breath: the catalog the argument belongs to has to be readable, the entry
//! itself has to still be listed, and the server has to still be running, and
//! any of those may have to be put right before the request can go out. So the
//! whole thing is a loop, and each turn of it re-reads what the last turn was
//! planning against.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::contract::TransportPrecommit;
use crate::elicitation::Capabilities;
use crate::features::completion;
use crate::operation_control::OperationControl;
use crate::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use crate::server_runtime::call_precommit::{CallCommitment, FeaturePrecommit};
use crate::server_runtime::catalog::{CompletionResult, FeatureCatalogKind};
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::{ConnectionControl, operation_deadline_ms};
use crate::server_runtime::feature_catalog_refresh::{
    FeatureLimits, FeatureRefreshError, refresh_prompt_catalog, refresh_resource_catalog,
};
use crate::server_runtime::feature_request::ServerProtocolIdentity;
use crate::server_runtime::feature_send::{FeatureRequest, FeatureRequestError, send_feature_request};
use crate::server_runtime::identity_snapshot::{CatalogIdentity, FeatureIdentityError};
use crate::server_runtime::request_ids::next_feature_request_id;
use crate::server_runtime::requests::modern_request_metadata;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::server_recovery::{RecoverError, ServerRecovery, ensure_feature_server_running};
use crate::stdio::RequestError;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

/// Why a server did not complete the argument it was asked about.
#[derive(Debug, thiserror::Error)]
pub enum CompletionCallError {
    /// Servers are being discovered, so nothing can be planned against them.
    #[error("McpDiscoveryInProgress")]
    DiscoveryInProgress,
    /// The server does not answer completion requests.
    #[error("McpCompletionUnsupported")]
    CompletionUnsupported,
    /// The server publishes no prompts to complete an argument of.
    #[error("McpPromptsUnsupported")]
    PromptsUnsupported,
    /// The server publishes no resources to complete a template variable of.
    #[error("McpResourcesUnsupported")]
    ResourcesUnsupported,
    /// The authority the call was admitted under no longer reaches the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The catalog the argument belongs to could not be brought up to date.
    #[error(transparent)]
    Catalog(#[from] FeatureRefreshError),
    /// The entry the argument belongs to is not one the server publishes.
    #[error(transparent)]
    Identity(#[from] FeatureIdentityError),
    /// The child process could not be started again.
    #[error(transparent)]
    Recover(#[from] RecoverError),
    /// The server has run out of request ids.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// Asking failed.
    #[error(transparent)]
    Send(Box<FeatureRequestError>),
    /// The answer was not one this client could read.
    #[error(transparent)]
    Completion(#[from] completion::Error),
}

impl From<FeatureRequestError> for CompletionCallError {
    fn from(error: FeatureRequestError) -> Self {
        Self::Send(Box::new(error))
    }
}

/// Everything one completion call reaches that is neither the server nor the
/// argument being completed.
#[derive(Clone, Copy)]
pub struct CompletionCall<'call, 'reader> {
    /// How the server is reached, and under whose authority.
    pub connect: ServerConnect<'call>,
    /// Whether the subscription's reader is still going.
    pub reader: &'reader dyn ReaderStatus,
    /// How much of a catalog listing this client will read.
    pub catalog_limits: FeatureLimits<'call>,
    /// How much of a completion answer this client will read.
    pub limits: &'call completion::Limits,
    /// Whether servers are being discovered right now.
    pub discovering: bool,
    /// Set when the whole runtime is being retired.
    pub retiring: Option<&'call AtomicBool>,
    /// Whether the change subscription has seen the catalog go out of date.
    pub catalog_invalidated: bool,
}

impl std::fmt::Debug for CompletionCall<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompletionCall")
            .field("connect", &self.connect)
            .field("discovering", &self.discovering)
            .field("catalog_invalidated", &self.catalog_invalidated)
            .finish_non_exhaustive()
    }
}

/// The capability a completion reference needs the server to have announced.
const fn required_capability(reference: completion::Reference<'_>) -> FeatureCatalogKind {
    match reference {
        completion::Reference::Prompt(_) => FeatureCatalogKind::Prompts,
        completion::Reference::ResourceTemplate(_) => FeatureCatalogKind::ResourceTemplates,
    }
}

/// Asks `server` what could be typed into `argument` next.
///
/// # Errors
///
/// [`CompletionCallError`] for a server that cannot answer, a catalog that
/// could not be read, an entry that is not published, or an answer that did not
/// come back.
pub async fn complete_feature_argument<'reader>(
    server: &mut McpServer,
    reference: completion::Reference<'_>,
    argument: completion::Argument<'_>,
    context_arguments: &[completion::Argument<'_>],
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    call: CompletionCall<'_, 'reader>,
) -> Result<CompletionResult, CompletionCallError> {
    if call.discovering {
        return Err(CompletionCallError::DiscoveryInProgress);
    }
    let name = server.config.name.clone();
    let target = Target::FeatureServer(name.as_str());
    let mut authority =
        OperationAccessGuard::new(call.connect.access.access, call.connect.access.runtime_generation).await?;
    authority.authorize(target)?;

    if !server.connection.capabilities.completion {
        return Err(CompletionCallError::CompletionUnsupported);
    }
    match required_capability(reference) {
        FeatureCatalogKind::Prompts if !server.connection.capabilities.prompts => {
            return Err(CompletionCallError::PromptsUnsupported);
        }
        FeatureCatalogKind::Prompts => {}
        _ if !server.connection.capabilities.resources => {
            return Err(CompletionCallError::ResourcesUnsupported);
        }
        _ => {}
    }

    let deadline_ms = operation_deadline_ms(server, call.connect.seams.clock);
    let connect = ServerConnect {
        control: ConnectionControl {
            deadline_ms: Some(deadline_ms),
            ..call.connect.control
        },
        access: AuthEffectAccess {
            target,
            ..call.connect.access
        },
        ..call.connect
    };
    let control = OperationControl {
        deadline_ms,
        sources: connect.control.cancellation(),
    };

    loop {
        let _pinned = match reference {
            completion::Reference::Prompt(prompt) => {
                refresh_prompt_catalog(server, held, claimed, connect, call.reader, call.catalog_limits).await?;
                server
                    .connection
                    .features
                    .prompt_identity(catalogs_of(server, &name), prompt, None)?
            }
            completion::Reference::ResourceTemplate(uri) => {
                refresh_resource_catalog(server, true, held, claimed, connect, call.reader, call.catalog_limits)
                    .await?;
                server
                    .connection
                    .features
                    .resource_template_identity(catalogs_of(server, &name), uri)?
            }
        };
        authority.refresh_and_authorize(target).await?;

        if let Some(recovery) = ensure_feature_server_running(server, claimed, connect, call.reader).await? {
            if let ServerRecovery::Restarted(subscription) = recovery {
                *held = subscription;
            }
            continue;
        }

        let request_id = next_feature_request_id(server)?;
        let protocol = ServerProtocolIdentity {
            name: name.as_str(),
            negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
            stdio_protocol: server.stdio_protocol,
        }
        .feature_protocol();
        let body = completion::build_request(
            request_id,
            protocol,
            reference,
            argument,
            context_arguments,
            call.limits,
            &modern_request_metadata(connect.app_version, None, Capabilities::default()),
        )?;

        let guard = FeaturePrecommit::new(CallCommitment {
            access: connect.access.access,
            runtime_generation: connect.access.runtime_generation,
            target,
            retiring: call.retiring,
            control,
            clock: connect.seams.clock,
            invalidated: call.catalog_invalidated,
        });
        let mut precommit = TransportPrecommit::new(&guard);
        let response = send_feature_request(
            server,
            FeatureRequest {
                request_id,
                body: &body,
                seams: connect.seams,
                control,
                lifecycle: connect.lifecycle,
                access: connect.access,
                environment: connect.environment,
                elicitation: None,
                host: None,
            },
            Some(&mut precommit),
        )
        .await?;
        let answer = completion::parse_result(&response.body, protocol, call.limits)?;
        drop(response);
        authority.refresh_and_authorize(target).await?;

        return Ok(CompletionResult {
            server_name: name,
            values: answer.values,
            total: answer.total,
            has_more: answer.has_more,
            protocol_diagnostic: None,
        });
    }
}

/// What names the server the catalogs were published by.
fn catalogs_of<'server>(server: &McpServer, name: &'server str) -> CatalogIdentity<'server> {
    CatalogIdentity {
        server_name: name,
        connection_generation: server.connection_generation,
        auth_generation: server.auth_generation,
    }
}

#[cfg(test)]
mod tests;
