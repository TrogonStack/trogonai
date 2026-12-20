use anyhow::ensure;
use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{PathRejection, QueryRejection},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use board_domain::thread::Message;
use board_runtime::{
    access::Caller,
    board_schemas::BlockReader,
    gateway_ingress::{
        GatewayIngressConfig,
        slack::{SlackSourceConfig, SourceRevisions},
    },
    thread_history::ThreadHistory,
};
use connectrpc::{ErrorCode, RequestContext};
use http::{HeaderMap, HeaderValue, StatusCode};
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use trogonai_proto::board::threads::v1::{
    Attachment, ConnectorLink, ConnectorLinkFile, ConnectorLinkSnapshot, ConnectorOrigin,
};
use url::Url;

use crate::{
    Gateway,
    wire_error::{ErrorEnvelope, WireError},
};

mod attachments;
pub(crate) use attachments::native_attachment_routes;
mod connector_records;
mod events;
mod grant_writes;
mod grants;
mod identity;
mod inbox;
mod links;
mod lists;
mod mentions;
mod metadata;
mod profile;
mod provider_sources;
mod provider_threads;
mod schedules;
mod schemas;
mod scope;
mod slack_delivery;
mod synced;
mod task_state;
mod tasks;
#[cfg(test)]
mod tests;
mod validation;
mod watchers;
mod writes;

mod constants;
mod wire;
use constants::MOUNT;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Compatibility views preserve the pre-migration wire shape."
    )
)]
fn attachment_view(attachment: &Attachment) -> Value {
    json!({
        "id": attachment.id,
        "name": attachment.name,
        "type": attachment.content_type,
        "size": attachment.size,
    })
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Compatibility views preserve the pre-migration wire shape."
    )
)]
fn connector_link_file_view(file: &ConnectorLinkFile) -> Value {
    json!({"name": file.name, "url": file.url})
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Compatibility views preserve the pre-migration wire shape."
    )
)]
fn connector_link_snapshot_view(snapshot: &ConnectorLinkSnapshot) -> Value {
    json!({
        "author": snapshot.author,
        "text": snapshot.text,
        "createdAt": snapshot.created_at,
        "files": snapshot.files.iter().map(connector_link_file_view).collect::<Vec<_>>(),
    })
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Compatibility views preserve the pre-migration wire shape."
    )
)]
fn connector_link_view(link: &ConnectorLink) -> Value {
    json!({
        "url": link.url,
        "message": link.message,
        "snapshot": link.snapshot.as_option().map(connector_link_snapshot_view),
        "unavailable": link.unavailable,
    })
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VercelAppBinding {
    pub client_id: String,
    pub slug: Option<String>,
    pub workload_id: String,
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VercelProjectBinding {
    pub project_id: String,
    pub name: Option<String>,
    pub environment: String,
    pub workload_id: String,
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VercelUserBinding {
    pub user_id: String,
    pub email: Option<String>,
    pub principal_id: String,
}

#[derive(Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VercelRepositoryBinding {
    pub repository: String,
    pub workload_id: String,
    pub repository_id: Option<String>,
}

#[derive(Default)]
pub struct VercelBindings {
    pub apps: Vec<VercelAppBinding>,
    pub projects: Vec<VercelProjectBinding>,
    pub users: Vec<VercelUserBinding>,
    pub repositories: Vec<VercelRepositoryBinding>,
    pub slack_sources: VercelSlackSources,
}

#[derive(Default)]
pub struct VercelSlackSources {
    ingress: GatewayIngressConfig,
    teams: SlackSourceConfig,
}

impl VercelSlackSources {
    pub fn from_ingress(ingress: &GatewayIngressConfig, teams: &SlackSourceConfig) -> Self {
        Self {
            ingress: crate::gateway_ingress::slack_ingress_config(ingress),
            teams: teams.clone(),
        }
    }

    fn matches(&self, author: &str, key: Option<&str>, channel: Option<&str>) -> bool {
        let Some(key) = key else { return false };
        let Some((team, _)) = channel.and_then(|channel| channel.strip_prefix(key)?.strip_prefix(':')?.split_once(':'))
        else {
            return false;
        };
        let (workload, _) = author_parts(author);
        self.ingress.bindings.iter().any(|binding| {
            binding.connector_workload_id.as_str() == workload
                && self
                    .teams
                    .team(&binding.integration, team)
                    .is_some_and(|team| team.connector_key() == key)
        })
    }
}

pub use board_runtime::pull_watchers::VercelWakeTarget;

#[async_trait::async_trait]
pub trait VercelWakeDelivery: Send + Sync {
    fn supports(&self, _target: &VercelWakeTarget) -> bool {
        true
    }

    async fn wake(&self, target: &VercelWakeTarget, hash: &str) -> anyhow::Result<()>;
}

pub struct VercelWatcherWakes {
    reads: Arc<Reads>,
    delivery: Arc<dyn VercelWakeDelivery>,
}

impl VercelWatcherWakes {
    pub async fn tick(&self) -> anyhow::Result<()> {
        Box::pin(watchers::wake(&self.reads, self.delivery.as_ref())).await
    }
}

fn valid_user_email(email: &str) -> bool {
    email.split_once('@').is_some_and(|(local, domain)| {
        local.len() <= 64
            && local.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && local
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
            && domain.len() <= 128
            && domain.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && domain
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    })
}

fn valid_app_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

struct Reads {
    gateway: Gateway,
    board: String,
    discovery: Value,
    wake_delivery: Option<Arc<dyn VercelWakeDelivery>>,
    team: Option<String>,
    apps: Vec<VercelAppBinding>,
    projects: Vec<VercelProjectBinding>,
    users: Vec<VercelUserBinding>,
    repositories: Vec<VercelRepositoryBinding>,
    slack_sources: VercelSlackSources,
}

impl Reads {
    fn repository(&self, repository: &str) -> Option<&VercelRepositoryBinding> {
        self.repositories
            .iter()
            .find(|binding| binding.repository.eq_ignore_ascii_case(repository))
    }

    fn repository_workload_id(&self, repository: &str) -> Option<String> {
        self.repository(repository)
            .map(|binding| binding.workload_id.clone())
            .or_else(|| grants::repository_workload_id(repository))
    }

    fn repository_by_workload(&self, workload_id: &str) -> Option<&VercelRepositoryBinding> {
        self.repositories
            .iter()
            .find(|binding| binding.workload_id == workload_id)
    }

    fn user(&self, selector: &str) -> Option<&VercelUserBinding> {
        self.users.iter().find(|binding| {
            binding.user_id == selector
                || binding
                    .email
                    .as_deref()
                    .is_some_and(|email| email.eq_ignore_ascii_case(selector))
        })
    }

    fn user_by_principal(&self, principal: &str) -> Option<&VercelUserBinding> {
        self.users.iter().find(|binding| binding.principal_id == principal)
    }

    fn app(&self, name: &str) -> Option<&VercelAppBinding> {
        self.apps
            .iter()
            .find(|binding| binding.client_id == name || binding.slug.as_deref() == Some(name))
    }

    fn project_id(&self, selector: &str) -> Option<&str> {
        self.projects
            .iter()
            .find(|binding| binding.project_id == selector || binding.name.as_deref() == Some(selector))
            .map(|binding| binding.project_id.as_str())
    }

    fn project_for_workload(&self, workload: &str) -> Option<&VercelProjectBinding> {
        self.projects.iter().find(|project| project.workload_id == workload)
    }

    fn project(&self, id: &str, environment: &str) -> Option<&VercelProjectBinding> {
        self.projects
            .iter()
            .find(|binding| binding.project_id == id && binding.environment == environment)
    }
}

impl Gateway {
    /// Enable the Vercel Board compatibility routes for one board.
    pub fn router_with_vercel_reads(&self, board: &str, mount_url: Url, audience: &str) -> anyhow::Result<Router> {
        self.router_with_vercel_team(board, mount_url, audience, None)
    }

    pub fn router_with_vercel_team(
        &self,
        board: &str,
        mount_url: Url,
        audience: &str,
        team: Option<&str>,
    ) -> anyhow::Result<Router> {
        self.router_with_vercel_apps(board, mount_url, audience, team, Vec::new())
    }

    pub fn router_with_vercel_apps(
        &self,
        board: &str,
        mount_url: Url,
        audience: &str,
        team: Option<&str>,
        apps: Vec<VercelAppBinding>,
    ) -> anyhow::Result<Router> {
        self.router_with_vercel_bindings(board, mount_url, audience, team, apps, Vec::new())
    }

    pub fn router_with_vercel_bindings(
        &self,
        board: &str,
        mount_url: Url,
        audience: &str,
        team: Option<&str>,
        apps: Vec<VercelAppBinding>,
        projects: Vec<VercelProjectBinding>,
    ) -> anyhow::Result<Router> {
        self.router_with_vercel_config(
            board,
            mount_url,
            audience,
            team,
            VercelBindings {
                apps,
                projects,
                ..Default::default()
            },
        )
    }

    pub fn router_with_vercel_wakes(
        &self,
        board: &str,
        mount_url: Url,
        audience: &str,
        team: &str,
        bindings: VercelBindings,
        delivery: Arc<dyn VercelWakeDelivery>,
    ) -> anyhow::Result<(Router, VercelWatcherWakes)> {
        let (router, reads) =
            self.configure_vercel_router(board, mount_url, audience, Some(team), bindings, Some(delivery.clone()))?;
        Ok((router, VercelWatcherWakes { reads, delivery }))
    }

    pub fn router_with_vercel_config(
        &self,
        board: &str,
        mount_url: Url,
        audience: &str,
        team: Option<&str>,
        bindings: VercelBindings,
    ) -> anyhow::Result<Router> {
        let (router, _) = self.configure_vercel_router(board, mount_url, audience, team, bindings, None)?;
        Ok(router)
    }

    fn configure_vercel_router(
        &self,
        board: &str,
        mount_url: Url,
        audience: &str,
        team: Option<&str>,
        bindings: VercelBindings,
        wake_delivery: Option<Arc<dyn VercelWakeDelivery>>,
    ) -> anyhow::Result<(Router, Arc<Reads>)> {
        let VercelBindings {
            apps,
            projects,
            mut users,
            repositories,
            slack_sources,
        } = bindings;
        let mut user_ids = std::collections::BTreeSet::new();
        let mut emails = std::collections::BTreeSet::new();
        let mut people = std::collections::BTreeSet::new();
        for binding in &mut users {
            if let Some(email) = &mut binding.email {
                email.make_ascii_lowercase();
                ensure!(
                    valid_user_email(email) && emails.insert(email.as_str()),
                    "invalid or duplicate Vercel user email"
                );
            }
            ensure!(
                valid_app_name(&binding.user_id)
                    && user_ids.insert(binding.user_id.as_str())
                    && !binding.principal_id.is_empty()
                    && binding.principal_id.len() <= 200
                    && !binding.principal_id.chars().any(char::is_whitespace)
                    && people.insert(binding.principal_id.as_str()),
                "invalid or ambiguous Vercel user binding"
            );
        }
        ensure!(
            projects.is_empty() || team.is_some(),
            "Vercel project bindings require a configured team"
        );
        ensure!(
            apps.is_empty() || team.is_some(),
            "Vercel apps require a configured team"
        );
        let mut aliases = std::collections::BTreeSet::new();
        let mut workloads = std::collections::BTreeSet::new();
        for app in &apps {
            ensure!(
                valid_app_name(&app.client_id)
                    && aliases.insert(app.client_id.as_str())
                    && app.slug.as_ref().is_none_or(
                        |slug| valid_app_name(slug) && (slug == &app.client_id || aliases.insert(slug.as_str()))
                    )
                    && !app.workload_id.is_empty()
                    && !app.workload_id.chars().any(char::is_whitespace)
                    && workloads.insert(app.workload_id.as_str()),
                "invalid or ambiguous Vercel app binding"
            );
        }
        let mut project_aliases = std::collections::BTreeMap::new();
        let mut environments = std::collections::BTreeSet::new();
        for project in &projects {
            let id = project.project_id.as_str();
            ensure!(
                board_domain::board::project_workload_id(id, &project.environment).is_some()
                    && environments.insert((id, project.environment.as_str()))
                    && !project.workload_id.is_empty()
                    && !project.workload_id.chars().any(char::is_whitespace)
                    && workloads.insert(project.workload_id.as_str()),
                "invalid or ambiguous Vercel project binding"
            );
            for alias in std::iter::once(id).chain(project.name.as_deref()) {
                ensure!(
                    valid_app_name(alias) && *project_aliases.entry(alias).or_insert(id) == id,
                    "invalid or ambiguous Vercel project name"
                );
            }
        }
        let mut repository_names = std::collections::BTreeSet::new();
        let mut repository_ids = std::collections::BTreeSet::new();
        for binding in &repositories {
            ensure!(
                grants::valid_repository(&binding.repository)
                    && repository_names.insert(binding.repository.to_ascii_lowercase())
                    && binding.repository_id.as_deref().is_none_or(|id| {
                        id.parse::<u64>()
                            .is_ok_and(|number| number > 0 && number.to_string() == id)
                            && repository_ids.insert(id)
                    })
                    && !binding.workload_id.is_empty()
                    && binding.workload_id.len() <= 200
                    && !binding.workload_id.chars().any(char::is_whitespace)
                    && !binding.workload_id.starts_with(grants::REPOSITORY_WORKLOAD_PREFIX)
                    && board_domain::board::project_workload(&binding.workload_id).is_none()
                    && workloads.insert(binding.workload_id.as_str()),
                "invalid or ambiguous Vercel repository binding"
            );
        }
        ensure!(
            team.is_none_or(|team| {
                team.len() <= 200
                    && team.strip_prefix("team_").is_some_and(|suffix| {
                        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
            }),
            "invalid Vercel team ID"
        );
        board_runtime::board_id(board)?;
        ensure!(
            matches!(mount_url.scheme(), "https" | "http")
                && mount_url.has_host()
                && mount_url.username().is_empty()
                && mount_url.password().is_none()
                && mount_url.query().is_none()
                && mount_url.fragment().is_none()
                && mount_url.path().trim_end_matches('/') == MOUNT,
            "Vercel compatibility URL must end in {MOUNT}"
        );
        ensure!(!audience.trim().is_empty(), "OIDC audience is required");
        let discovery = serde_json::to_value(wire::Discovery {
            version: env!("CARGO_PKG_VERSION"),
            url: mount_url.as_str().trim_end_matches('/'),
            audience,
            team_id: team,
            project_id: None,
            sync: [],
            wake_by_path: wake_delivery.is_some().then_some(true),
        })?;
        let reads = Arc::new(Reads {
            gateway: self.clone(),
            board: board.to_owned(),
            team: team.map(str::to_owned),
            apps,
            projects,
            users,
            repositories,
            slack_sources,
            wake_delivery,
            discovery,
        });
        let routes = Router::new()
            .route("/", get(discover))
            .route("/messages/{id}", get(thread))
            .route("/messages", get(lists::channel_messages).post(writes::create))
            .route("/messages/{id}/edit", post(writes::edit))
            .route("/messages/{id}/delete", post(writes::delete))
            .route("/messages/{id}/reactions", post(metadata::react))
            .route("/messages/{id}/labels", post(metadata::label))
            .route("/messages/{id}/sync", get(synced::synced))
            .route("/links", get(links::linked))
            .route("/posts/{id}", get(metadata::posted))
            .route("/me", get(identity::me))
            .route("/actors", get(identity::actors))
            .route("/channels", get(lists::channels).post(lists::create_channel))
            .route("/threads", get(lists::threads))
            .route("/events", get(events::events))
            .route("/schedules", get(schedules::list).post(schedules::create))
            .route("/schedules/{id}/cancel", post(schedules::cancel))
            .route("/tasks", get(tasks::list).post(tasks::create))
            .route("/tasks/batch", post(tasks::batch::create))
            .route("/tasks/batch/{id}", get(tasks::batch::read))
            .route("/tasks/claim", post(tasks::ready::claim))
            .route("/tasks/{id}/{operation}", post(tasks::leases::write))
            .route("/grants", get(grants::list).post(grant_writes::create))
            .route("/grants/batch", post(grant_writes::batch))
            .route("/grants/{id}/update", post(grant_writes::update))
            .route("/grants/{id}/revoke", post(grant_writes::revoke))
            .route("/grants/explain", get(grants::explain))
            .route("/schemas", get(schemas::list).post(schemas::register))
            .route("/schemas/{id}", get(schemas::detail))
            .route("/watchers", get(watchers::list).post(watchers::register))
            .route("/inbox/{key}", get(inbox::history).post(inbox::push))
            .route("/inbox/{key}/next", get(inbox::next))
            .route("/inbox/{key}/{id}/ack", post(inbox::ack))
            .route("/sync/imports", post(connector_records::handle))
            .route("/sources/{key}/access", post(provider_sources::access))
            .route("/helpers/thread", post(provider_threads::thread))
            .route("/helpers/linked", post(provider_threads::linked))
            .route("/sync/find", get(connector_records::find))
            .route("/sync/threads/{thread}", get(slack_delivery::thread))
            .route("/sync/copies", get(slack_delivery::copies))
            .route("/sync/receipts", post(slack_delivery::receipt))
            .route("/watchers/matches", get(watchers::matches))
            .route("/watchers/matches/{id}/ack", axum::routing::post(watchers::ack))
            .route("/attachments", axum::routing::post(attachments::upload))
            .route("/attachments/{id}", get(attachments::download))
            .route("/attachments/uploads", axum::routing::post(attachments::direct::start))
            .route(
                "/attachments/uploads/{id}",
                axum::routing::post(attachments::direct::finish),
            )
            .route(
                "/attachment-payloads/{id}",
                axum::routing::put(attachments::direct::put_payload),
            )
            .with_state(reads.clone());
        let router = self
            .router()
            .route(&format!("{MOUNT}/"), get(discover).with_state(reads.clone()))
            .nest(MOUNT, routes);
        Ok((router, reads))
    }
}

async fn discover(State(reads): State<Arc<Reads>>) -> Json<Value> {
    Json(reads.discovery.clone())
}

struct ReadError(StatusCode, &'static str, &'static str);

impl ReadError {
    const UNAUTHORIZED: Self = Self(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "bearer credential required or invalid",
    );
    const MISSING: Self = Self(StatusCode::NOT_FOUND, "message_not_found", "message not found");
    const INVALID_QUERY: Self = Self(StatusCode::BAD_REQUEST, "invalid_request", "invalid read parameters");
    const INVALID_ANCHOR: Self = Self(
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "after isn't a message of this thread",
    );
    const UNAVAILABLE: Self = Self(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "thread is unavailable");
}

impl IntoResponse for ReadError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(ErrorEnvelope {
                error: WireError {
                    code: self.1,
                    message: Some(self.2),
                },
            }),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadQuery {
    after: Option<String>,
    limit: Option<usize>,
}

async fn thread(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    query: Result<Query<ThreadQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Path(id) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    if id.is_empty()
        || id.len() > 128
        || query
            .after
            .as_ref()
            .is_some_and(|after| after.is_empty() || after.len() > 128)
        || query.limit.is_some_and(|limit| !(1..=500).contains(&limit))
    {
        return Err(ReadError::INVALID_QUERY);
    }
    let thread = Box::pin(reads.gateway.store.resolve_thread_id(&reads.board, &caller.access, &id))
        .await
        .map_err(lookup_error)?;
    let authorized = match &scope {
        Some(scope) => {
            let state = reads
                .gateway
                .store
                .read_thread(&reads.board, &caller, &thread)
                .await
                .map_err(lookup_error)?;
            let channel = scope::channel_of(&state)?;
            let limited = scope.for_read(&caller, &channel)?;
            Some((limited, channel))
        }
        None => None,
    };
    let reader = authorized.as_ref().map_or(&caller, |(caller, _)| caller);
    let history = reads
        .gateway
        .store
        .read_thread_history(&reads.board, reader, &thread)
        .await
        .map_err(lookup_error)?;
    if let Some((_, channel)) = &authorized
        && history.state.channel.as_deref() != Some(channel.as_str())
    {
        return Err(ReadError::MISSING);
    }
    if history.state.message(&id).is_none() {
        return Err(ReadError::MISSING);
    }
    let order = &history.state.message_order;
    let from = match query.after.as_ref() {
        Some(after) => {
            order
                .iter()
                .position(|id| id == after)
                .ok_or(ReadError::INVALID_ANCHOR)?
                + 1
        }
        None => query.limit.map_or(1, |limit| order.len().saturating_sub(limit).max(1)),
    };
    let limit = query.limit.unwrap_or(order.len());
    let root_message = history.state.message(&thread).ok_or(ReadError::MISSING)?;
    let replies = order[from..]
        .iter()
        .take(limit)
        .filter_map(|reply| history.state.message(reply));
    let mut blocks = None;
    load_block_reader(
        &reads,
        &mut blocks,
        std::iter::once(root_message).chain(replies.clone()),
    )
    .await?;
    let mut replies: Vec<_> = replies
        .map(|reply| message_view(&reads, &history, &thread, reply, blocks.as_ref()))
        .collect();
    let mut root = message_view(&reads, &history, &thread, root_message, blocks.as_ref());
    Box::pin(identity::refresh_message_authors(
        &reads,
        &caller,
        scope.as_ref(),
        std::iter::once(&mut root).chain(replies.iter_mut()),
    ))
    .await?;
    let schedules = schedules::pending_for_thread(
        &reads,
        reader,
        &thread,
        history.state.channel.as_deref().ok_or(ReadError::MISSING)?,
    )
    .await?;
    Ok(Json(wire::encode(wire::ThreadResponse {
        message: root,
        replies,
        cursor: history.cursor.0,
        schedules,
    })?))
}

async fn authenticate_scoped(
    reads: &Reads,
    mut headers: HeaderMap,
) -> Result<(Caller, Option<scope::Scope>), ReadError> {
    if headers.contains_key("board-profile") {
        return Err(profile::INVALID);
    }
    let details = profile::parse(&headers)?;
    let selected = details.as_ref().map(|profile| profile.name.to_ascii_lowercase());
    if let Some(selected) = &selected {
        headers.insert(
            "board-profile",
            HeaderValue::from_str(selected).map_err(|_| profile::INVALID)?,
        );
    }
    let scope = scope::parse(&headers)?;
    let mut caller = reads
        .gateway
        .caller(&RequestContext::new(headers), &reads.board)
        .await
        .map_err(|err| match err.code {
            ErrorCode::Unauthenticated => ReadError::UNAUTHORIZED,
            ErrorCode::Aborted => ReadError(StatusCode::CONFLICT, "aborted", "browser session changed"),
            ErrorCode::PermissionDenied if selected.is_some() => {
                ReadError(StatusCode::FORBIDDEN, "forbidden", "requested profile is forbidden")
            }
            ErrorCode::PermissionDenied => ReadError::MISSING,
            ErrorCode::InvalidArgument => ReadError::INVALID_QUERY,
            _ => ReadError::UNAVAILABLE,
        })?;
    if selected.is_some() && caller.profile != selected {
        return Err(ReadError(
            StatusCode::FORBIDDEN,
            "forbidden",
            "requested profile is forbidden",
        ));
    }
    caller.profile_details = details;
    Ok((caller, scope))
}

fn lookup_error(error: anyhow::Error) -> ReadError {
    match crate::rpc::service_error(error).code {
        ErrorCode::Unauthenticated => ReadError::UNAUTHORIZED,
        ErrorCode::NotFound | ErrorCode::PermissionDenied | ErrorCode::InvalidArgument => ReadError::MISSING,
        _ => ReadError::UNAVAILABLE,
    }
}

async fn load_block_reader<'a>(
    reads: &Reads,
    reader: &mut Option<BlockReader>,
    messages: impl IntoIterator<Item = &'a Message> + Send,
) -> Result<(), ReadError> {
    if reader.is_none()
        && messages.into_iter().any(|message| {
            message
                .content
                .as_option()
                .is_some_and(|content| content.blocks.is_empty() && content.markdown.contains("json#"))
        })
    {
        *reader = Some(
            reads
                .gateway
                .store
                .board_schemas
                .block_reader(&reads.board)
                .await
                .map_err(|_| ReadError::UNAVAILABLE)?,
        );
    }
    Ok(())
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(serde_json_macro, reason = "Structured blocks carry user-defined JSON schema data.")
)]
fn block_views(message: &Message, reader: Option<&BlockReader>) -> Vec<Value> {
    let Some(content) = message.content.as_option() else {
        return Vec::new();
    };
    let derived;
    let blocks = if let Some(reader) = reader.filter(|_| content.blocks.is_empty()) {
        derived = reader.read(&content.markdown);
        &derived
    } else {
        &content.blocks
    };
    blocks
        .iter()
        .filter_map(|block| {
            let (schema, version) = block.schema.rsplit_once('@')?;
            let version = version.parse::<u64>().ok()?;
            let data: Value = serde_json::from_str(&block.data_json).ok()?;
            data.is_object()
                .then(|| json!({"schema": schema, "version": version, "data": data}))
        })
        .collect()
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Messages combine task, schedule, connector, and schema-defined payloads into the compatibility view."
    )
)]
fn message_view(
    reads: &Reads,
    history: &ThreadHistory,
    root: &str,
    message: &Message,
    reader: Option<&BlockReader>,
) -> Value {
    let metadata = &history.messages[&message.id];
    let projected = ((!message.slack_origin.is_set() && !message.sync_import.is_set())
        || metadata.author_is_workload == Some(true))
    .then(|| {
        identity::configured_actor(
            reads,
            &message.author,
            metadata.author_is_workload,
            metadata.author_profile.as_ref(),
        )
    })
    .flatten();
    let (author, author_view) = match &projected {
        Some((actor, view)) => (actor.as_str(), Some(view.clone())),
        None => (
            message.author.as_str(),
            identity::actor_view(
                &message.author,
                metadata.author_is_workload,
                metadata.author_profile.as_ref(),
            ),
        ),
    };
    let blocks = block_views(message, reader);
    let label_view = if message.is_deleted() {
        json!({})
    } else {
        labels_json(message.labels.as_option())
    };
    let reactions: BTreeMap<_, BTreeSet<_>> = history
        .state
        .conversation()
        .reactions
        .iter()
        .find(|saved| saved.message_id == message.id)
        .into_iter()
        .flat_map(|saved| saved.reactions.iter())
        .filter_map(|reaction| Some((&reaction.content, reaction.actors.as_option()?)))
        .map(|(emoji, actors)| {
            let actors = actors
                .values
                .iter()
                .map(|actor| {
                    identity::bound_actor_ref(
                        reads,
                        actor,
                        history.reaction_actor_is_workload(&message.id, emoji, actor),
                        history.reaction_profile(&message.id, emoji, actor),
                    )
                })
                .collect();
            (emoji, actors)
        })
        .collect();
    let mut view = json!({
        "id": message.id,
        "channel": history.state.channel,
        "text": mentions::imported_text(reads, message, metadata.author_is_workload),
        "re": (message.id != root).then_some(root),
        "replyTo": message.reply_to,
        "thread": root,
        "labels": label_view,
        "reactions": reactions,
        "by": identity::author_ref(author, metadata.author_profile.as_ref()),
        "noSync": message.no_sync.unwrap_or_else(|| metadata.schedule.as_ref().is_none_or(|schedule| schedule.no_sync)),
        "origin": null,
        "from": null,
        "createdAt": metadata.created_at.to_rfc3339(),
        "editedAt": metadata.edited_at.map(|time| time.to_rfc3339()),
        "deleted": message.is_deleted(),
        "undelivered": {},
        "attachments": message
            .content
            .as_option()
            .map_or_else(Vec::new, |content| content.attachments.iter().map(attachment_view).collect()),
        "links": if message.is_deleted() {
            Vec::new()
        } else {
            message.connector_links().iter().map(connector_link_view).collect::<Vec<_>>()
        },
        "version": metadata.version,
        "revision": metadata.revision,
        "author": author_view,
        "blocks": blocks,
    });
    if !message.is_deleted()
        && let Some(import) = message.slack_origin.as_option()
    {
        view["from"] = json!(import.key);
        if let Some(origin) = import.origin.as_option() {
            view["origin"] = json!({
                "channel": origin.channel,
                "thread": origin.thread,
                "message": origin.message,
                "subthread": null,
                "context": null,
            });
        }
        view["author"]["kind"] = json!("external");
    }
    if !message.is_deleted()
        && let Some(import) = message.sync_import.as_option()
    {
        view["from"] = import
            .from
            .as_option()
            .map_or(Value::Null, |key| Value::String(key.value.clone()));
        let source_key = import
            .key
            .as_option()
            .filter(|_| metadata.author_is_workload == Some(true))
            .map(|key| key.value.as_str());
        view["origin"] = import.origin.as_option().map_or(Value::Null, |origin| {
            connector_origin_json(origin, &reads.slack_sources, &message.author, source_key)
        });
        if let Some(author) = import.author.as_option() {
            identity::connector_actor_view(&mut view["author"], author, &message.author);
        }
    }
    if let Some(schedule) = &metadata.schedule {
        view["schedule"] = json!({ "id": schedules::wire_id(&schedule.id), "n": schedule.n });
    }
    if message.id == root
        && !message.is_deleted()
        && let Some(task) = tasks::view(reads, history)
    {
        view["labels"]["board.task"] = task["state"].clone();
        view["task"] = task;
    }
    view
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Compatibility views preserve the pre-migration wire shape."
    )
)]
fn labels_json(labels: Option<&trogonai_proto::board::threads::v1::Labels>) -> Value {
    labels.map_or_else(
        || json!({}),
        |labels| {
            Value::Object(
                labels
                    .entries
                    .iter()
                    .map(|entry| (entry.key.clone(), Value::String(entry.value.clone())))
                    .collect(),
            )
        },
    )
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Compatibility views preserve the pre-migration wire shape."
    )
)]
fn connector_origin_json(
    origin: &ConnectorOrigin,
    slack_sources: &VercelSlackSources,
    author: &str,
    source_key: Option<&str>,
) -> Value {
    let context = origin.context.as_deref().map(|context| {
        if !slack_sources.matches(author, source_key, origin.channel.as_deref()) {
            return context;
        }
        SourceRevisions::edit_revision(context).unwrap_or(context)
    });
    json!({
        "channel": origin.channel,
        "thread": origin.thread,
        "message": origin.message,
        "subthread": origin.subthread,
        "context": context,
    })
}

fn author_parts(author: &str) -> (std::borrow::Cow<'_, str>, Option<&str>) {
    let (principal, profile) = author
        .split_once('+')
        .map_or((author, None), |(principal, profile)| (principal, Some(profile)));
    (percent_decode_str(principal).decode_utf8_lossy(), profile)
}
