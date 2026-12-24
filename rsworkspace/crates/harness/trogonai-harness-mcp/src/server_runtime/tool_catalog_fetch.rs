//! Reading a server's whole tool catalog, one page at a time.
//!
//! A listing that paginates is several requests, and every one of them has to
//! have been answered under the same credential: a catalog assembled half from
//! one identity and half from another is a catalog nobody actually has. So the
//! identity the first page came back under is kept, every later page is checked
//! against it, and a page that came back under a different one abandons the
//! whole listing rather than merging into it.
//!
//! Abandoning it is not the same as failing. The credential changing mid-listing
//! is exactly what renewing it looks like from here, so the listing simply
//! starts over, and only a listing that keeps being interrupted that way is
//! given back as the server refusing to settle.
//!
//! Asking a server what it can do changes nothing on it, so the request is
//! always one that may be made again, and that is not the caller's to decide.

use std::time::Duration;

use trogonai_harness_host::Environment;

use crate::auth_effects::{AuthEffectAccess, AuthRetryPolicy};
use crate::contract::{McpTransport, TransportPrecommit};
use crate::credentials::MAX_SCOPE_REAUTHORIZATIONS;
use crate::feature_cache::Digest;
use crate::features::tools;
use crate::legacy_http_sse::{
    Connection as SseConnection, Control as SseControl, HttpSseError, RequestOptions as SseRequestOptions,
};
use crate::legacy_streamable_http::{
    Client as LegacyClient, Control as LegacyControl, LegacyError, RequestOptions as LegacyRequestOptions,
    RequestSinks as LegacyRequestSinks,
};
use crate::operation_control::OperationControl;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::access_guard::{AccessError, ServerAccessPrecommit, reauthorize_operation};
use crate::server_runtime::authenticated_post::{AuthenticatedPostError, PostAuthorization, authenticated_post};
use crate::server_runtime::catalog::FetchedToolCatalog;
use crate::server_runtime::catalog_store::feature_protocol;
use crate::server_runtime::credential_lifecycle::{CredentialError, CredentialLifecycle};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::request_ids::{HttpRequestIds, reserve_http_request_id};
use crate::server_runtime::requests::build_tools_list_request;
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::stdio::{Deadline, RequestError};
use crate::stdio_dispatcher::{DispatcherSeams, RequestControl, RequestOptions as StdioRequestOptions};
use crate::streamable_http::{EventSinks, PostOptions, PostSeams, ResponseLimits, StatusAllowances, now_ms};

/// Why a catalog did not come back.
#[derive(Debug, thiserror::Error)]
pub enum ToolCatalogError {
    /// One page's request did not get an answer.
    #[error(transparent)]
    Post(#[from] AuthenticatedPostError),
    /// The authority the listing was started under no longer reaches the
    /// server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// A page over a child process's pipe did not get an answer, or there were
    /// no request ids left to send one under.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// A page was not a tool listing, or did not agree with the ones before it.
    #[error(transparent)]
    Page(#[from] tools::Error),
    /// The credential changed between two pages of one listing.
    #[error("the credential changed while the catalog was being paged")]
    AuthIdentityChangedDuringPagination,
    /// A page over the 2025 transport did not get an answer.
    #[error(transparent)]
    LegacyTransport(#[from] LegacyError),
    /// A page over the 2024 event-stream transport did not get an answer.
    #[error(transparent)]
    Sse(#[from] HttpSseError),
}

/// Everything a catalog fetch needs that is not the server itself.
#[derive(Clone, Copy)]
pub struct ToolCatalogFetch<'call> {
    /// Sends each page's request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When the whole listing runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// What renews the credential when the server asks for one.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the listing is being read under.
    pub access: AuthEffectAccess<'call>,
    /// Where the unattended-authorization switch is read from.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// How much of a catalog this client is willing to read.
    pub limits: &'call tools::Limits,
}

impl std::fmt::Debug for ToolCatalogFetch<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolCatalogFetch")
            .field("control", &self.control)
            .field("access", &self.access)
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

/// The whole catalog, starting the listing over when the credential changes
/// under it.
///
/// # Errors
///
/// Returns [`AuthenticatedPostError::AuthenticationRetryLimit`] when the
/// credential keeps changing mid-listing, and otherwise whatever one attempt
/// failed with.
pub async fn fetch_modern_http_tool_catalog(
    server: &mut McpServer,
    request_ids: &mut HttpRequestIds<'_>,
    fetch: ToolCatalogFetch<'_>,
) -> Result<FetchedToolCatalog, ToolCatalogError> {
    let mut identity_restarts = 0_u8;
    loop {
        match fetch_modern_http_tool_catalog_attempt(server, request_ids, fetch).await {
            Err(ToolCatalogError::AuthIdentityChangedDuringPagination) => {
                if identity_restarts >= MAX_SCOPE_REAUTHORIZATIONS {
                    return Err(AuthenticatedPostError::AuthenticationRetryLimit.into());
                }
                identity_restarts = identity_restarts.saturating_add(1);
            }
            other => return other,
        }
    }
}

/// One run through every page of the listing.
///
/// # Errors
///
/// Returns [`ToolCatalogError::AuthIdentityChangedDuringPagination`] when a
/// page comes back under a different credential than the first one did, and
/// otherwise whatever asking for or reading a page failed with.
pub async fn fetch_modern_http_tool_catalog_attempt(
    server: &mut McpServer,
    request_ids: &mut HttpRequestIds<'_>,
    fetch: ToolCatalogFetch<'_>,
) -> Result<FetchedToolCatalog, ToolCatalogError> {
    let url = server
        .config
        .remote_url()
        .map_err(|_| AuthenticatedPostError::Credential(CredentialError::NotRemote))?
        .to_owned();
    let mut builder = tools::CatalogBuilder::new(tools::Protocol::Modern);
    let mut cursor: Option<String> = None;
    let mut producing_identity: Option<Digest> = None;
    loop {
        reauthorize_operation(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
        )
        .await?;
        let request_id = request_ids.reserve(server)?;
        let request = build_tools_list_request(request_id, StdioProtocol::Modern, cursor.as_deref(), fetch.app_version);
        let guard = ServerAccessPrecommit::new(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
            None,
        );
        let mut precommit = TransportPrecommit::new(&guard);
        let page_answer = authenticated_post(
            server,
            fetch.seams,
            PostOptions {
                url: &url,
                static_headers: &[],
                request_body: &request,
                input_schema_json: None,
                limits: ResponseLimits {
                    max_response_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
                    max_event_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
                },
                allowances: StatusAllowances::default(),
                sinks: EventSinks {
                    progress: None,
                    notifications: None,
                },
                long_lived: false,
                control: fetch.control,
            },
            PostAuthorization {
                lifecycle: fetch.lifecycle,
                access: fetch.access,
                retry_policy: AuthRetryPolicy::Safe,
                environment: fetch.environment,
            },
            Some(&mut precommit),
        )
        .await?;
        let received_at_ms = now_ms(fetch.seams.clock).max(0).cast_unsigned();
        match producing_identity {
            Some(identity) if identity != page_answer.identity => {
                return Err(ToolCatalogError::AuthIdentityChangedDuringPagination);
            }
            Some(_) => {}
            None => producing_identity = Some(page_answer.identity),
        }
        let page = tools::parse_list_page(&page_answer.response.body, tools::Protocol::Modern, fetch.limits)?;
        cursor = page.next_cursor.clone();
        builder.append_page(page, received_at_ms, fetch.limits)?;
        if cursor.is_none() {
            return Ok(FetchedToolCatalog {
                catalog: builder.finish()?,
                auth_identity: producing_identity,
            });
        }
    }
}

/// Everything a catalog fetch over one of the superseded transports needs that
/// is not the server or the connection itself.
///
/// Neither of the older transports renews a credential mid-listing, so there is
/// nothing here about who may renew one: a server that wants credentials
/// refuses the page and the listing stops.
#[derive(Clone, Copy, Debug)]
pub struct LegacyToolCatalogFetch<'call> {
    /// Sends each page's request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When the whole listing runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// The authority the listing is being read under.
    pub access: AuthEffectAccess<'call>,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// How much of a catalog this client is willing to read.
    pub limits: &'call tools::Limits,
}

/// The whole catalog, read over the 2025 transport.
///
/// # Errors
///
/// Returns whatever asking for or reading a page failed with.
pub async fn fetch_legacy_http_tool_catalog(
    server: &mut McpServer,
    client: &LegacyClient,
    fetch: LegacyToolCatalogFetch<'_>,
) -> Result<tools::Catalog, ToolCatalogError> {
    let mut builder = tools::CatalogBuilder::new(tools::Protocol::Legacy);
    let mut cursor: Option<String> = None;
    loop {
        reauthorize_operation(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
        )
        .await?;
        let request_id = reserve_http_request_id(server)?;
        let request = build_tools_list_request(request_id, StdioProtocol::Legacy, cursor.as_deref(), fetch.app_version);
        let guard = ServerAccessPrecommit::new(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
            None,
        );
        let mut precommit = TransportPrecommit::new(&guard);
        let response = client
            .request(
                fetch.seams,
                LegacyRequestOptions {
                    request_id: request_id.cast_signed(),
                    request_body: &request,
                    limits: ResponseLimits {
                        max_response_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
                        max_event_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
                    },
                    sinks: LegacyRequestSinks::default(),
                    control: LegacyControl {
                        deadline_ms: fetch.control.deadline_ms,
                        deadline_gate: None,
                        cancellation: fetch.control.sources,
                    },
                    committed: None,
                    precommit: Some(&mut precommit),
                },
            )
            .await?;
        let received_at_ms = now_ms(fetch.seams.clock).max(0).cast_unsigned();
        let page = tools::parse_list_page(&response, tools::Protocol::Legacy, fetch.limits)?;
        cursor = page.next_cursor.clone();
        builder.append_page(page, received_at_ms, fetch.limits)?;
        if cursor.is_none() {
            return Ok(builder.finish()?);
        }
    }
}

/// The whole catalog, read over the 2024 event-stream transport.
///
/// # Errors
///
/// Returns whatever asking for or reading a page failed with.
pub async fn fetch_legacy_sse_tool_catalog(
    server: &mut McpServer,
    connection: &mut SseConnection,
    fetch: LegacyToolCatalogFetch<'_>,
) -> Result<tools::Catalog, ToolCatalogError> {
    let mut builder = tools::CatalogBuilder::new(tools::Protocol::Legacy);
    let mut cursor: Option<String> = None;
    loop {
        reauthorize_operation(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
        )
        .await?;
        let request_id = reserve_http_request_id(server)?;
        let request = build_tools_list_request(request_id, StdioProtocol::Legacy, cursor.as_deref(), fetch.app_version);
        let guard = ServerAccessPrecommit::new(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
            None,
        );
        let mut precommit = TransportPrecommit::new(&guard);
        let response = connection
            .request(
                fetch.seams,
                SseRequestOptions {
                    request_id,
                    body: &request,
                    max_frame_bytes: MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES,
                    control: SseControl {
                        deadline_ms: fetch.control.deadline_ms,
                        cancel_flag: fetch.control.sources.caller,
                        lifecycle_cancel_flag: fetch.control.sources.runtime,
                    },
                    notifications: None,
                    precommit: Some(&mut precommit),
                },
            )
            .await?;
        let received_at_ms = now_ms(fetch.seams.clock).max(0).cast_unsigned();
        let page = tools::parse_list_page(&response, tools::Protocol::Legacy, fetch.limits)?;
        cursor = page.next_cursor.clone();
        builder.append_page(page, received_at_ms, fetch.limits)?;
        if cursor.is_none() {
            return Ok(builder.finish()?);
        }
    }
}

/// Everything a catalog fetch over a child process needs that is not the
/// server itself.
///
/// A child process is not authenticated, so nothing here is about credentials:
/// the pages simply go down the pipe the handshake opened.
#[derive(Clone, Copy)]
pub struct StdioToolCatalogFetch<'call> {
    /// Reads the clock every deadline is measured against.
    pub seams: DispatcherSeams<'call>,
    /// When the listing runs out of time, and who may give up on it.
    pub control: RequestControl<'call>,
    /// The authority the listing is being read under.
    pub access: AuthEffectAccess<'call>,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// How much of a catalog this client is willing to read.
    pub limits: &'call tools::Limits,
}

impl std::fmt::Debug for StdioToolCatalogFetch<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StdioToolCatalogFetch")
            .field("access", &self.access)
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

/// The whole catalog, read from the child process the runtime started.
///
/// # Errors
///
/// Returns [`RequestError::ConnectionClosed`] when the child is gone, and
/// otherwise whatever asking for or reading a page failed with.
pub async fn fetch_stdio_tool_catalog(
    server: &mut McpServer,
    fetch: StdioToolCatalogFetch<'_>,
) -> Result<tools::Catalog, ToolCatalogError> {
    let protocol = feature_protocol(server.stdio_protocol);
    let wire_protocol = server.stdio_protocol;
    let timeout = Duration::from_millis(server.config.operation_timeout_ms.into());
    let mut builder = tools::CatalogBuilder::new(protocol);
    let mut cursor: Option<String> = None;
    loop {
        reauthorize_operation(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
        )
        .await?;
        let dispatcher = server
            .connection
            .transport
            .stdio_mut()
            .ok_or(RequestError::ConnectionClosed)?;
        let request_id = dispatcher.reserve_request_id()?;
        let request = build_tools_list_request(request_id, wire_protocol, cursor.as_deref(), fetch.app_version);
        let guard = ServerAccessPrecommit::new(
            fetch.access.access,
            fetch.access.runtime_generation,
            fetch.access.target,
            None,
        );
        let mut precommit = TransportPrecommit::new(&guard);
        let response = dispatcher
            .request(
                fetch.seams,
                StdioRequestOptions {
                    control: fetch.control,
                    precommit: Some(&mut precommit),
                    ..StdioRequestOptions::new(request_id, &request, MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES)
                        .within(timeout)
                },
            )
            .await?;
        let received_at_ms = now_ms(fetch.seams.clock).max(0).cast_unsigned();
        let page = tools::parse_list_page(&response, protocol, fetch.limits)?;
        cursor = page.next_cursor.clone();
        builder.append_page(page, received_at_ms, fetch.limits)?;
        if cursor.is_none() {
            return Ok(builder.finish()?);
        }
    }
}

/// Everything reading whichever catalog a server has needs.
///
/// The three transports want different pieces, and a caller reaching for a
/// catalog does not know which one it will get, so it hands over all of them
/// once and the dispatch takes what the transport it finds asks for.
#[derive(Clone, Copy)]
pub struct CurrentToolCatalogFetch<'call> {
    /// Sends each page's request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When the whole listing runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// What renews the credential when a remote server asks for one.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the listing is being read under.
    pub access: AuthEffectAccess<'call>,
    /// Where the unattended-authorization switch is read from.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in the request.
    pub app_version: &'call str,
    /// How much of a catalog this client is willing to read.
    pub limits: &'call tools::Limits,
}

impl std::fmt::Debug for CurrentToolCatalogFetch<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CurrentToolCatalogFetch")
            .field("control", &self.control)
            .field("access", &self.access)
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

impl<'call> CurrentToolCatalogFetch<'call> {
    const fn modern(self) -> ToolCatalogFetch<'call> {
        ToolCatalogFetch {
            seams: self.seams,
            control: self.control,
            lifecycle: self.lifecycle,
            access: self.access,
            environment: self.environment,
            app_version: self.app_version,
            limits: self.limits,
        }
    }

    const fn legacy(self) -> LegacyToolCatalogFetch<'call> {
        LegacyToolCatalogFetch {
            seams: self.seams,
            control: self.control,
            access: self.access,
            app_version: self.app_version,
            limits: self.limits,
        }
    }

    fn stdio(self) -> StdioToolCatalogFetch<'call> {
        StdioToolCatalogFetch {
            seams: DispatcherSeams {
                clock: self.seams.clock,
                timer: self.seams.timer,
            },
            control: RequestControl {
                deadline: Some(Deadline::at(Duration::from_millis(
                    u64::try_from(self.control.deadline_ms).unwrap_or(0),
                ))),
                cancel_flag: self.control.sources.caller,
                lifecycle_cancel_flag: self.control.sources.runtime,
                ..RequestControl::default()
            },
            access: self.access,
            app_version: self.app_version,
            limits: self.limits,
        }
    }
}

/// The catalog a server has right now, read over whatever it is connected by.
///
/// A remote server that was reached on the 2025 or 2024 transport keeps its
/// connection open, so the listing is read over the one already there rather
/// than by posting afresh, and the catalog it produces is tied to the identity
/// those static headers carry. A modern remote holds nothing open, so the
/// listing is posted, and which identity answered is settled page by page.
///
/// # Errors
///
/// Returns [`RequestError::ConnectionClosed`] when the transport a server was
/// configured for is not the one it has, and otherwise whatever reading the
/// listing failed with.
pub async fn fetch_current_tool_catalog(
    server: &mut McpServer,
    request_ids: &mut HttpRequestIds<'_>,
    fetch: CurrentToolCatalogFetch<'_>,
) -> Result<FetchedToolCatalog, ToolCatalogError> {
    match server.config.transport {
        McpTransport::Stdio => Ok(FetchedToolCatalog {
            catalog: fetch_stdio_tool_catalog(server, fetch.stdio()).await?,
            auth_identity: None,
        }),
        McpTransport::Http => match std::mem::take(&mut server.connection.transport) {
            ServerTransport::LegacyHttp(client) => {
                let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
                let catalog = fetch_legacy_http_tool_catalog(server, &client, fetch.legacy()).await;
                server.connection.transport = ServerTransport::LegacyHttp(client);
                Ok(FetchedToolCatalog {
                    catalog: catalog?,
                    auth_identity: Some(auth_identity),
                })
            }
            modern => {
                server.connection.transport = modern;
                fetch_modern_http_tool_catalog(server, request_ids, fetch.modern()).await
            }
        },
        McpTransport::Sse => match std::mem::take(&mut server.connection.transport) {
            ServerTransport::LegacySse(mut connection) => {
                let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
                let catalog = fetch_legacy_sse_tool_catalog(server, &mut connection, fetch.legacy()).await;
                server.connection.transport = ServerTransport::LegacySse(connection);
                Ok(FetchedToolCatalog {
                    catalog: catalog?,
                    auth_identity: Some(auth_identity),
                })
            }
            other => {
                server.connection.transport = other;
                Err(RequestError::ConnectionClosed.into())
            }
        },
    }
}

#[cfg(test)]
mod tests;
