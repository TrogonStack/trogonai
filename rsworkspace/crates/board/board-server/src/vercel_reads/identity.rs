use axum::{
    Json,
    extract::{RawQuery, State},
    response::IntoResponse,
};
use board_domain::{
    board::{Board, Grantee, Principal, project_workload_id},
    thread::{ActorProfile, ConnectorActor},
};
use board_runtime::{
    Store,
    access::{Caller, actor_id},
    lookup::Lookups,
};
use http::{
    HeaderMap, StatusCode,
    header::{CACHE_CONTROL, VARY},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    sync::Arc,
};

use super::{ReadError, Reads, VercelProjectBinding, authenticate_scoped, author_parts, scope::Scope};

mod imported_handle;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IdentityResponse<Can> {
    actor: String,
    principal: String,
    kind: Value,
    handle: Value,
    name: Value,
    avatar: Value,
    profile: Option<String>,
    expires_at: Option<String>,
    can: Can,
    #[serde(skip_serializing_if = "Option::is_none")]
    via: Option<Value>,
}

pub(super) async fn me(State(reads): State<Arc<Reads>>, headers: HeaderMap) -> Result<impl IntoResponse, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let state = reads
        .gateway
        .store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    if state.name().is_none() {
        return Err(ReadError(StatusCode::NOT_FOUND, "board_not_found", "board not found"));
    }
    let details = caller.actor_profile();
    let (actor, principal, view) = if let Some(project) = caller_project(&reads, &caller) {
        let principal = project_workload_id(&project.project_id, &project.environment).ok_or(ReadError::UNAVAILABLE)?;
        let profile = caller.profile.as_deref();
        let workload = Principal::Workload(principal.clone().try_into().map_err(|_| ReadError::UNAVAILABLE)?);
        let actor = actor_id(&workload, profile);
        let view = project_view(project, profile, details.as_ref());
        (actor, principal, view)
    } else {
        let actor = caller.actor();
        let workload = matches!(caller.access.principal, Principal::Workload(_));
        let (actor, view) = match configured_user_actor(&reads, &actor, Some(workload), details.as_ref()) {
            Some(projected) => projected,
            None => (
                actor_ref(&actor, details.as_ref()).into_owned(),
                actor_view(&actor, Some(workload), details.as_ref()).ok_or(ReadError::UNAVAILABLE)?,
            ),
        };
        let (principal, _) = author_parts(&actor);
        let principal = principal.into_owned();
        (actor, principal, view)
    };
    let can = state.access_summary(&caller.access);
    let can = match scope {
        Some(scope) => scope.summary(can)?,
        None => can
            .into_iter()
            .map(|(pattern, permissions)| (pattern, permissions.into_iter().collect()))
            .collect(),
    };
    let response = IdentityResponse {
        actor,
        principal,
        kind: view["kind"].clone(),
        handle: view["handle"].clone(),
        name: view["name"].clone(),
        avatar: view["avatar"].clone(),
        expires_at: caller.credential_expires_at().map(|time| time.to_rfc3339()),
        profile: caller.profile,
        can,
        via: view.get("via").cloned(),
    };
    // The answer depends on the credential, which may be a session cookie, so no cache may keep or share it.
    Ok((
        [(CACHE_CONTROL, "private, no-store"), (VARY, "Cookie")],
        Json(super::wire::encode(response)?),
    ))
}

pub(super) fn caller_project<'a>(reads: &'a Reads, caller: &Caller) -> Option<&'a VercelProjectBinding> {
    let Principal::Workload(workload) = &caller.access.principal else {
        return None;
    };
    if caller.workflow_repository_id().is_some() {
        return None;
    }
    reads.project_for_workload(workload.as_str())
}

pub(super) fn caller_wire_principal(reads: &Reads, caller: &Caller) -> String {
    if matches!(caller.access.principal, Principal::Person(_))
        && let Some((actor, _)) = configured_user_actor(reads, &caller.actor(), Some(false), None)
    {
        return author_parts(&actor).0.into_owned();
    }
    if let Some(project) = caller_project(reads, caller)
        && let Some(id) = project_workload_id(&project.project_id, &project.environment)
    {
        return id;
    }
    if let Some(id) = caller.workflow_repository_id() {
        return format!("github:repo:{id}");
    }
    author_parts(&caller.actor()).0.into_owned()
}

pub(super) fn bound_actor_ref<'a>(
    reads: &Reads,
    actor: &'a str,
    workload: Option<bool>,
    details: Option<&ActorProfile>,
) -> Cow<'a, str> {
    configured_actor(reads, actor, workload, details)
        .map_or_else(|| actor_ref(actor, details), |(actor, _)| Cow::Owned(actor))
}

pub(super) fn configured_actor(
    reads: &Reads,
    native_actor: &str,
    workload: Option<bool>,
    details: Option<&ActorProfile>,
) -> Option<(String, Value)> {
    match workload {
        Some(false) => configured_user_actor(reads, native_actor, workload, details),
        Some(true) => configured_project_actor(reads, native_actor, details),
        None => None,
    }
}

pub(super) fn configured_user_actor(
    reads: &Reads,
    native_actor: &str,
    workload: Option<bool>,
    details: Option<&ActorProfile>,
) -> Option<(String, Value)> {
    if workload != Some(false) || details.is_some_and(|profile| profile.workflow_repository_id.is_some()) {
        return None;
    }
    let (native, profile) = author_parts(native_actor);
    let binding = reads.user_by_principal(&native)?;
    let mut actor = format!("vercel:user:{}", binding.user_id);
    if let Some(profile) = profile {
        actor.push('+');
        actor.push_str(profile);
    }
    let view = actor_view(&actor, Some(false), details)?;
    Some((actor, view))
}

pub(super) fn configured_project_actor(
    reads: &Reads,
    native_actor: &str,
    details: Option<&ActorProfile>,
) -> Option<(String, Value)> {
    if details.is_some_and(|profile| profile.workflow_repository_id.is_some()) {
        return None;
    }
    let (workload, profile) = author_parts(native_actor);
    let project = reads.project_for_workload(&workload)?;
    let principal = project_workload_id(&project.project_id, &project.environment)?;
    let workload = Principal::Workload(principal.try_into().ok()?);
    let id = actor_id(&workload, profile);
    Some((id, project_view(project, profile, details)))
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Project identity fields vary with verified provider bindings."
    )
)]
fn project_view(project: &VercelProjectBinding, profile: Option<&str>, details: Option<&ActorProfile>) -> Value {
    let project_name = project.name.as_deref().unwrap_or(&project.project_id);
    let environment = project.environment.as_str();
    if let Some(profile) = profile {
        let name = details.map_or(profile, |details| details.name.as_str());
        return json!({
            "kind": "agent",
            "handle": name,
            "name": name,
            "avatar": details.and_then(|details| details.avatar.as_deref()),
            "via": {"name": project_name, "environment": environment},
        });
    }
    let (handle, name) = match (project.name.as_deref(), environment) {
        (_, "production") => (Cow::Borrowed(project_name), Cow::Borrowed(project_name)),
        (Some(name), _) => (Cow::Borrowed(name), Cow::Owned(format!("{name} ({environment})"))),
        (None, _) => {
            let id = format!("{}@{environment}", project.project_id);
            (Cow::Owned(id.clone()), Cow::Owned(id))
        }
    };
    json!({"kind": "deployment", "handle": handle, "name": name, "avatar": null})
}

pub(super) async fn actors(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let mut wanted = BTreeSet::new();
    for (count, (key, id)) in url::form_urlencoded::parse(raw.as_deref().unwrap_or_default().as_bytes()).enumerate() {
        if key != "id" || id.is_empty() || id.len() > 300 || count >= 100 {
            return Err(ReadError::INVALID_QUERY);
        }
        wanted.insert(id.into_owned());
    }
    let store = &reads.gateway.store;
    let (actors, head) = tokio::try_join!(actor_directory(&reads, &caller, scope.as_ref()), async {
        store.thread_read_head().await.map_err(|_| ReadError::UNAVAILABLE)
    },)?;
    let actors = actors.into_selected(&wanted);
    Ok(Json(super::wire::encode(super::wire::ActorListResponse {
        actors,
        cursor: Store::thread_read_cursor(&reads.board, head).0,
    })?))
}

#[derive(Default)]
pub(super) struct ActorDirectory(BTreeMap<String, DirectoryActor>);

struct DirectoryActor {
    position: Option<u64>,
    aliases: BTreeSet<String>,
    view: Value,
}

impl ActorDirectory {
    fn insert(&mut self, id: String, alias: String, position: Option<u64>, mut view: Value) {
        view["id"] = Value::String(id.clone());
        match self.0.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(DirectoryActor {
                    position,
                    aliases: BTreeSet::from([alias]),
                    view,
                });
            }
            Entry::Occupied(mut slot) => {
                let existing = slot.get_mut();
                existing.aliases.insert(alias);
                if position > existing.position {
                    existing.position = position;
                    existing.view = view;
                }
            }
        }
    }

    fn into_selected(self, wanted: &BTreeSet<String>) -> Vec<Value> {
        self.0
            .into_iter()
            .filter(|(id, actor)| wanted.is_empty() || wanted.contains(id) || !actor.aliases.is_disjoint(wanted))
            .map(|(_, actor)| actor.view)
            .collect()
    }

    pub(super) fn into_values(self) -> impl Iterator<Item = Value> {
        self.0.into_values().map(|actor| actor.view)
    }
}

pub(super) async fn actor_directory(
    reads: &Reads,
    caller: &board_runtime::access::Caller,
    scope: Option<&Scope>,
) -> Result<ActorDirectory, ReadError> {
    Box::pin(actor_directory_for(reads, caller, scope, &[])).await
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The actor directory merges dynamically bound users, workloads and profiles."
    )
)]
async fn actor_directory_for(
    reads: &Reads,
    caller: &board_runtime::access::Caller,
    scope: Option<&Scope>,
    native_ids: &[&str],
) -> Result<ActorDirectory, ReadError> {
    let store = &reads.gateway.store;
    let board = &reads.board;
    let index = Lookups::open(store).await.map_err(|_| ReadError::UNAVAILABLE)?;
    let (observations, state) = tokio::try_join!(
        index.actor_observations_for_in(board, &caller.access, native_ids, usize::MAX, |channel| {
            scope.is_none_or(|scope| scope.allows_read(channel))
        }),
        store.board_state(board),
    )
    .map_err(|_| ReadError::UNAVAILABLE)?;
    let own = caller.actor();
    let own_workflow = caller.workflow_repository_id().is_some();
    let own_workload = matches!(caller.access.principal, Principal::Workload(_));
    let mut observed_own = false;
    let mut directory = ActorDirectory::default();
    for found in observations {
        let details = found.profile.as_ref();
        let is_own = found.id == own && found.is_workload.is_none_or(|workload| workload == own_workload);
        if is_own
            && own_workflow
            && details
                .and_then(|details| details.workflow_repository_id.as_ref())
                .is_none()
        {
            continue;
        }
        let workload = if is_own {
            Some(own_workload)
        } else {
            found.is_workload.or_else(|| granted_workload_kind(&state, &found.id))
        };
        let projected = (found.connector.is_none() || workload == Some(true))
            .then(|| configured_actor(reads, &found.id, workload, details))
            .flatten();
        let (id, view) = match projected {
            Some((id, view)) => (id, Some(view)),
            None => (
                actor_ref(&found.id, details).into_owned(),
                actor_view(&found.id, workload, details),
            ),
        };
        if let Some(mut view) = view {
            if let Some(connector) = &found.connector {
                connector_actor_view(&mut view, connector, &found.id);
            }
            if is_own {
                observed_own = true;
                view["verified"] = json!(true);
            }
            directory.insert(id, found.id, Some(found.position), view);
        }
    }
    if !observed_own && (native_ids.is_empty() || native_ids.contains(&own.as_str())) {
        let details = caller.actor_profile();
        let projected = configured_actor(reads, &own, Some(own_workload), details.as_ref());
        let (id, view) = match projected {
            Some((id, view)) => (id, Some(view)),
            None => (
                actor_ref(&own, details.as_ref()).into_owned(),
                actor_view(&own, Some(own_workload), details.as_ref()),
            ),
        };
        if let Some(mut view) = view {
            view["verified"] = json!(true);
            directory.insert(id, own, None, view);
        }
    }
    Ok(directory)
}

pub(super) async fn refresh_message_authors<'a>(
    reads: &Reads,
    caller: &board_runtime::access::Caller,
    scope: Option<&Scope>,
    messages: impl IntoIterator<Item = &'a mut Value> + Send,
) -> Result<(), ReadError> {
    let messages: Vec<_> = messages
        .into_iter()
        .filter(|message| {
            message["origin"].is_null()
                && message["by"]["actor"]
                    .as_str()
                    .is_some_and(|actor| actor.starts_with("github:repo:") || actor.contains('+'))
        })
        .collect();
    if messages.is_empty() {
        return Ok(());
    }
    let directory = {
        let ids: BTreeSet<_> = messages
            .iter()
            .filter_map(|message| message["by"]["actor"].as_str())
            .collect();
        let native_ids = if ids.iter().any(|id| id.starts_with("github:repo:")) {
            Vec::new()
        } else {
            ids.into_iter()
                .map(|id| {
                    let (principal, profile) = author_parts(id);
                    let native = principal
                        .strip_prefix("vercel:user:")
                        .and_then(|user| reads.users.iter().find(|binding| binding.user_id == user))
                        .and_then(|binding| binding.principal_id.clone().try_into().ok())
                        .map(Principal::Person)
                        .or_else(|| {
                            reads.projects.iter().find_map(|binding| {
                                (project_workload_id(&binding.project_id, &binding.environment).as_deref()
                                    == Some(principal.as_ref()))
                                .then(|| binding.workload_id.clone().try_into().ok().map(Principal::Workload))
                                .flatten()
                            })
                        });
                    native.map_or_else(|| id.to_owned(), |native| actor_id(&native, profile))
                })
                .collect()
        };
        let native_ids: Vec<_> = native_ids.iter().map(String::as_str).collect();
        Box::pin(actor_directory_for(reads, caller, scope, &native_ids)).await?
    };
    for message in messages {
        if let Some(mut author) = message["by"]["actor"]
            .as_str()
            .and_then(|actor| directory.0.get(actor))
            .and_then(|actor| actor.view.as_object().cloned())
        {
            author.remove("id");
            match message["author"].get("verified") {
                Some(verified) => {
                    author.insert("verified".into(), verified.clone());
                }
                None => {
                    author.remove("verified");
                }
            }
            message["author"] = Value::Object(author);
        }
    }
    Ok(())
}

fn granted_workload_kind(state: &Board, actor: &str) -> Option<bool> {
    let (principal, _) = author_parts(actor);
    let mut kinds = state
        .grantees()
        .filter_map(|grantee| match grantee {
            Grantee::Individual(principal) => Some(principal),
            _ => None,
        })
        .filter_map(|candidate| {
            let (id, workload) = match candidate {
                Principal::Person(id) => (id, false),
                Principal::Workload(id) => (id, true),
            };
            let id: String = id.clone().into();
            (id == principal).then_some(workload)
        });
    let kind = kinds.next()?;
    kinds.all(|next| next == kind).then_some(kind)
}

pub(super) fn wire_user_id(principal: &str) -> &str {
    principal
        .strip_prefix("local:user:")
        .or_else(|| principal.strip_prefix("vercel:user:"))
        .filter(|id| !id.is_empty())
        .unwrap_or(principal)
}

pub(super) fn actor_ref<'a>(actor: &'a str, details: Option<&ActorProfile>) -> Cow<'a, str> {
    repository_actor_ref(
        actor,
        details.and_then(|details| details.workflow_repository_id.as_deref()),
    )
}

pub(super) fn repository_actor_ref<'a>(actor: &'a str, repository_id: Option<&str>) -> Cow<'a, str> {
    let Some(id) = repository_id else {
        return Cow::Borrowed(actor);
    };
    let (_, profile) = author_parts(actor);
    let mut reference = format!("github:repo:{id}");
    if let Some(profile) = profile {
        reference.push('+');
        reference.push_str(profile);
    }
    Cow::Owned(reference)
}

#[derive(Clone, Serialize)]
pub(super) struct AuthorReference {
    actor: String,
    principal: String,
    profile: Option<String>,
}

impl From<AuthorReference> for Value {
    fn from(reference: AuthorReference) -> Self {
        Value::Object(serde_json::Map::from_iter([
            ("actor".into(), Value::String(reference.actor)),
            ("principal".into(), Value::String(reference.principal)),
            ("profile".into(), reference.profile.map_or(Value::Null, Value::String)),
        ]))
    }
}

pub(super) fn author_ref(actor: &str, details: Option<&ActorProfile>) -> AuthorReference {
    let actor = actor_ref(actor, details);
    let (principal, profile) = author_parts(&actor);
    AuthorReference {
        principal: principal.into_owned(),
        profile: profile.map(str::to_owned),
        actor: actor.into_owned(),
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Actor views vary across external, workload and person identities."
    )
)]
pub(super) fn actor_view(actor: &str, workload: Option<bool>, details: Option<&ActorProfile>) -> Option<Value> {
    let (principal, profile) = author_parts(actor);
    let workflow = details.and_then(|details| details.workflow_repository.as_deref());
    let kind = if profile.is_some() {
        "agent"
    } else if workflow.is_some() {
        "workflow"
    } else if workload? {
        "deployment"
    } else {
        "person"
    };
    let handle = workflow.unwrap_or_else(|| wire_user_id(&principal));
    let mut view = json!({
        "kind": kind,
        "handle": profile.map_or_else(|| handle.to_owned(), |name| format!("{handle}/{name}")),
        "name": details.map_or_else(|| profile.unwrap_or(handle), |details| details.name.as_str()),
        "avatar": details.and_then(|details| details.avatar.as_deref()),
    });
    if profile.is_some() {
        view["via"] = json!({ "name": workflow.unwrap_or(&principal), "environment": null });
    }
    if workflow.is_some() {
        view["verified"] = json!(true);
    }
    Some(view)
}

pub(super) fn connector_actor_view(view: &mut Value, actor: &ConnectorActor, id: &str) {
    let (principal, profile) = author_parts(id);
    let external = profile.unwrap_or(id);
    let fallback = external.split_once(':').map_or(external, |(_, id)| id);
    let via = view["via"]["name"].as_str().unwrap_or(&principal);
    let handle = imported_handle::imported_handle(via, actor.handle(), fallback);
    view["kind"] = Value::String("external".into());
    view["handle"] = Value::String(handle);
    view["name"] = Value::String(actor.profile().name.clone());
    view["avatar"] = actor.profile().avatar.clone().map_or(Value::Null, Value::String);
}
