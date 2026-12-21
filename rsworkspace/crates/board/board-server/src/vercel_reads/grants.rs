use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{RawQuery, State},
};
use board_domain::board::{
    AccessContext, Board, ChannelPath, GithubGrant, GithubIdentity, GrantBundle, GrantCan, Grantee, Permission,
    Permissions, Principal, PrincipalId, is_project_id, project_workload, project_workload_id,
};
use board_runtime::access::{Caller, GrantRecord};
use chrono::SecondsFormat;
use http::HeaderMap;
use serde_json::{Value, json};

use super::{
    ReadError, Reads, authenticate_scoped,
    identity::{repository_actor_ref, wire_user_id},
    scope::Scope,
    writes::validates_channel,
};

pub(super) use crate::vercel_reads::constants::GRANTS_REPOSITORY_WORKLOAD_PREFIX as REPOSITORY_WORKLOAD_PREFIX;
use crate::vercel_reads::constants::{
    GRANTS_FORBIDDEN as FORBIDDEN, GRANTS_MISSING as MISSING, GRANTS_UNAVAILABLE as UNAVAILABLE,
    GRANTS_UNSUPPORTED as UNSUPPORTED,
};

fn manages(state: &Board, caller: &Caller, scope: Option<&Scope>) -> bool {
    scope.is_none_or(Scope::allows_board_manage)
        && state
            .resolve_board(&caller.access)
            .permissions
            .contains(&Permission::Manage)
}

fn permission_list(permissions: &Permissions) -> Vec<Permission> {
    [
        Permission::Read,
        Permission::Post,
        Permission::React,
        Permission::Label,
        Permission::Manage,
    ]
    .into_iter()
    .filter(|permission| permissions.contains(permission))
    .collect()
}

fn environment_rank(environment: &str) -> u8 {
    match environment {
        "production" => 0,
        "preview" => 1,
        "development" => 2,
        _ => 3,
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Grant subjects vary by provider, named project and deployment environment."
    )
)]
fn principal_views(reads: &Reads, grantees: &[Grantee]) -> Vec<Value> {
    let mut principals = Vec::with_capacity(grantees.len());
    let mut projects = BTreeMap::<(&str, String), (usize, Vec<String>)>::new();
    for grantee in grantees {
        if let Grantee::VercelProjects { team, environment } = grantee {
            let (_, environments) = projects.entry(("all-projects", team.clone())).or_insert_with(|| {
                let index = principals.len();
                principals.push(json!({"kind":"all-projects"}));
                (index, Vec::new())
            });
            environments.push(environment.clone());
            continue;
        }
        let project = match grantee {
            Grantee::VercelProject {
                project_id,
                environment,
                ..
            } => Some((project_id.as_str(), environment.as_str())),
            Grantee::Individual(Principal::Workload(id)) => project_workload(id.as_str()),
            _ => None,
        };
        if let Some((project, environment)) = project {
            let (index, environments) = projects.entry(("project", project.to_owned())).or_insert_with(|| {
                let index = principals.len();
                principals.push(json!({
                    "kind":"project", "projectId":project, "name":null, "teamId":null,
                }));
                (index, Vec::new())
            });
            if let Grantee::VercelProject { name, team, .. } = grantee {
                let view = &mut principals[*index];
                if name.is_some() && view["name"].is_null() {
                    view["name"] = json!(name);
                }
                view["teamId"] = json!(team);
            }
            environments.push(environment.to_owned());
            continue;
        }
        principals.push(principal_view(reads, grantee));
    }
    for (index, mut environments) in projects.into_values() {
        environments.sort_by(|a, b| environment_rank(a).cmp(&environment_rank(b)).then_with(|| a.cmp(b)));
        environments.dedup();
        principals[index]["environments"] = json!(environments);
    }
    principals
}

pub(super) fn own_user_id(caller: &Caller, requested: &str) -> Option<PrincipalId> {
    let Principal::Person(id) = &caller.access.principal else {
        return None;
    };
    let principal: String = id.clone().into();
    (wire_user_id(&principal) == requested).then(|| id.clone())
}

pub(super) fn valid_repository(repository: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    repository.len() <= 200
        && repository
            .split_once('/')
            .is_some_and(|(owner, name)| valid_part(owner) && valid_part(name))
}

pub(super) fn repository_workload_id(repository: &str) -> Option<String> {
    valid_repository(repository).then(|| format!("{REPOSITORY_WORKLOAD_PREFIX}{repository}"))
}

pub(super) fn github_selector(
    reads: &Reads,
    repository: String,
    workflow: Option<String>,
    branch: Option<String>,
    event: Option<String>,
) -> Option<GithubGrant> {
    let valid = |value: &Option<String>, max| {
        value.as_ref().is_none_or(|value| {
            !value.is_empty() && value.encode_utf16().count() <= max && !value.chars().any(char::is_control)
        })
    };
    if !valid_repository(&repository) || !valid(&workflow, 300) || !valid(&branch, 255) || !valid(&event, 64) {
        return None;
    }
    let branch = branch.map(|branch| branch.strip_prefix("refs/heads/").unwrap_or(&branch).to_owned());
    if branch.as_deref() == Some("") {
        return None;
    }
    let workflow = workflow.map(|workflow| {
        if workflow.contains('/') {
            workflow
        } else {
            format!(".github/workflows/{workflow}")
        }
    });
    let binding = reads.repository(&repository);
    Some(GithubGrant {
        repository: binding.map_or(repository, |binding| binding.repository.clone()),
        repository_id: binding.and_then(|binding| binding.repository_id.clone()),
        workflow,
        branch,
        event,
    })
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The compatibility protocol supports provider-specific grant subject variants."
    )
)]
fn principal_view(reads: &Reads, grantee: &Grantee) -> Value {
    match grantee {
        Grantee::Individual(Principal::Person(id)) => {
            let binding = reads.user_by_principal(id.as_str());
            let user_id = binding.map_or_else(|| wire_user_id(id.as_str()), |binding| binding.user_id.as_str());
            json!({ "kind":"user", "userId":user_id, "email":binding.and_then(|binding| binding.email.as_deref()) })
        }
        Grantee::Individual(Principal::Workload(id)) => {
            let id = id.as_str();
            let repository = reads
                .repository_by_workload(id)
                .map(|binding| binding.repository.as_str())
                .or_else(|| {
                    id.strip_prefix(REPOSITORY_WORKLOAD_PREFIX)
                        .filter(|repository| valid_repository(repository))
                });
            match repository {
                Some(repository) => json!({
                    "kind":"github","repository":repository,"repositoryId":null
                }),
                None => {
                    json!({ "kind":"project", "projectId":id, "name":null, "environments":[], "teamId":null })
                }
            }
        }
        Grantee::Github(selector) => {
            let mut view = json!({
                "kind":"github",
                "repository":selector.repository,
                "repositoryId":selector.repository_id,
            });
            for (key, value) in [
                ("workflow", &selector.workflow),
                ("branch", &selector.branch),
                ("event", &selector.event),
            ] {
                if let Some(value) = value {
                    view[key] = json!(value);
                }
            }
            view
        }
        Grantee::Group(name) => json!({ "kind":"group", "name":name }),
        Grantee::AllPeople => json!({ "kind":"all-users" }),
        Grantee::AllWorkloads => json!({ "kind":"all-projects", "environments":[] }),
        Grantee::VercelProject {
            project_id,
            name,
            team,
            environment,
            ..
        } => {
            json!({"kind":"project","projectId":project_id,"name":name,"teamId":team,"environments":[environment]})
        }
        Grantee::VercelProjects { environment, .. } => {
            json!({ "kind":"all-projects", "environments":[environment] })
        }
        Grantee::VercelApp { client_id, name, .. } => json!({"kind":"app","clientId":client_id,"name":name}),
        Grantee::VercelApps { .. } => json!({"kind":"all-apps"}),
        Grantee::Everyone => json!({ "kind":"everyone" }),
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "Grant permissions use channel patterns as dynamic keys and support multiple subject variants."
    )
)]
pub(super) fn view(reads: &Reads, grant: &GrantBundle, record: &GrantRecord) -> Value {
    let principals = principal_views(reads, &grant.grantees);
    let can: BTreeMap<String, Value> = grant
        .can
        .iter()
        .map(|(pattern, can)| {
            let value = match can {
                GrantCan::All => json!("all"),
                GrantCan::Explicit(permissions) => json!(permissions),
                GrantCan::Native(permissions) => json!(permission_list(permissions)),
            };
            (pattern.clone().into(), value)
        })
        .collect();
    json!({
        "id": grant.id,
        "principals": principals,
        "can": can,
        "capped": false,
        "by": record.actor.as_deref().map(|actor| {
            repository_actor_ref(actor, record.workflow_repository_id.as_deref())
        }),
        "at": record.at.map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true)),
    })
}

fn views(
    reads: &Reads,
    state: &Board,
    provenance: &BTreeMap<String, GrantRecord>,
    include: impl Fn(&str) -> bool,
) -> Vec<Value> {
    let mut grants: Vec<_> = provenance.iter().filter(|(id, _)| include(id)).collect();
    grants.sort_by_key(|(_, record)| record.position);
    grants
        .into_iter()
        .filter_map(|(id, record)| state.grant_bundle(id).map(|grant| view(reads, &grant, record)))
        .collect()
}

pub(super) async fn list(State(reads): State<Arc<Reads>>, headers: HeaderMap) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let store = &reads.gateway.store;
    let state = store.board_state(&reads.board).await.map_err(|_| UNAVAILABLE)?;
    if state.name().is_none() {
        return Err(MISSING);
    }
    if !manages(&state, &caller, scope.as_ref()) {
        return Err(FORBIDDEN);
    }
    let (state, provenance) = store.grant_inspection(&reads.board).await.map_err(|_| UNAVAILABLE)?;
    if !manages(&state, &caller, scope.as_ref()) {
        return Err(FORBIDDEN);
    }
    let grants = views(&reads, &state, &provenance, |_| true);
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::GrantsResponse { grants },
    )?))
}

#[derive(Clone, Copy)]
enum Target<'a> {
    User(&'a str),
    Github(&'a GithubGrant),
    Project(&'a str, Option<&'a str>),
    App(&'a str),
    Hosted,
}

struct ExplainQuery {
    channel: ChannelPath,
    user: Option<String>,
    github: Option<GithubGrant>,
    project: Option<String>,
    environment: Option<String>,
    app: Option<String>,
    hosted: bool,
}

impl ExplainQuery {
    fn parse(reads: &Reads, raw: Option<&str>) -> Result<Self, ReadError> {
        let mut fields = BTreeMap::new();
        for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
            let limit = match key.as_ref() {
                "channel" => 2048,
                "github" | "project" | "app" => 200,
                "user" => 320,
                "workflow" => 300,
                "branch" => 255,
                "environment" => 100,
                "event" => 64,
                "oidc" => 1000,
                "claim" => {
                    if value.split_once('=').is_none_or(|(name, _)| name.is_empty()) {
                        return Err(ReadError::INVALID_QUERY);
                    }
                    fields.insert(key.into_owned(), String::new());
                    continue;
                }
                _ => continue,
            };
            if value.is_empty()
                || value.encode_utf16().count() > limit
                || fields.insert(key.into_owned(), value.into_owned()).is_some()
            {
                return Err(ReadError::INVALID_QUERY);
            }
        }
        let known = |key| fields.contains_key(key);
        if ["user", "project", "github", "oidc", "app"]
            .into_iter()
            .filter(|key| known(*key))
            .count()
            > 1
            || (known("environment") && !known("project"))
            || (["workflow", "branch", "event"].into_iter().any(known) && !known("github"))
            || (known("claim") && !known("oidc"))
        {
            return Err(ReadError::INVALID_QUERY);
        }
        let hosted = known("oidc");
        let channel = fields
            .remove("channel")
            .filter(|path| validates_channel(path))
            .ok_or(ReadError::INVALID_QUERY)?;
        let github = fields
            .remove("github")
            .map(|repository| {
                github_selector(
                    reads,
                    repository,
                    fields.remove("workflow"),
                    fields.remove("branch"),
                    fields.remove("event"),
                )
                .ok_or(ReadError::INVALID_QUERY)
            })
            .transpose()?;
        Ok(Self {
            channel: channel.parse().map_err(|_| ReadError::INVALID_QUERY)?,
            user: fields.remove("user"),
            github,
            project: fields.remove("project"),
            environment: fields.remove("environment"),
            app: fields.remove("app"),
            hosted,
        })
    }

    fn target(&self) -> Option<Target<'_>> {
        if self.hosted {
            return Some(Target::Hosted);
        }
        self.user
            .as_deref()
            .map(Target::User)
            .or_else(|| self.github.as_ref().map(Target::Github))
            .or_else(|| {
                self.project
                    .as_deref()
                    .map(|project| Target::Project(project, self.environment.as_deref()))
            })
            .or_else(|| self.app.as_deref().map(Target::App))
    }
}

async fn github_subject(reads: &Reads, selector: &GithubGrant) -> Result<Option<Caller>, ReadError> {
    let claims_enabled = reads.gateway.auth.supports_github_claims();
    if selector.is_narrowed() && !claims_enabled {
        return Err(UNSUPPORTED);
    }
    let id = reads
        .repository_workload_id(&selector.repository)
        .ok_or(ReadError::INVALID_QUERY)?;
    let subject = reads
        .gateway
        .auth
        .assignment_identity(&reads.gateway.store, &reads.board, &id)
        .await
        .map_err(|_| UNAVAILABLE)?
        .filter(
            |target| matches!(&target.access.principal, Principal::Workload(principal) if principal.as_str() == id),
        );
    if !claims_enabled {
        return Ok(subject);
    }
    let mut subject = match subject {
        Some(subject) => subject,
        None if reads.repository(&selector.repository).is_none() => Caller {
            credential_until: None,
            access: AccessContext {
                principal: Principal::Workload(id.try_into().map_err(|_| ReadError::INVALID_QUERY)?),
                github: None,
                groups: Default::default(),
                role_cap: [
                    Permission::Read,
                    Permission::Post,
                    Permission::React,
                    Permission::Label,
                    Permission::Manage,
                ]
                .into(),
                delegated_cap: None,
            },
            can_create_board: false,
            profile: None,
            profile_details: None,
        },
        None => return Ok(None),
    };
    let branch = selector.branch.as_deref().unwrap_or("main");
    let git_ref = format!("refs/heads/{branch}");
    subject.access.github = Some(Box::new(GithubIdentity {
        repository: selector.repository.clone(),
        repository_id: selector.repository_id.clone().unwrap_or_default(),
        workflow_ref: selector
            .workflow
            .as_ref()
            .map(|workflow| format!("{}/{workflow}@{git_ref}", selector.repository)),
        git_ref: Some(git_ref),
        event: selector.event.clone(),
    }));
    Ok(Some(subject))
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        serde_json_macro,
        reason = "The access explanation includes dynamically selected grant and channel-pattern fields."
    )
)]
pub(super) async fn explain(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let query = ExplainQuery::parse(&reads, raw.as_deref())?;
    let store = &reads.gateway.store;
    let mut state = store.board_state(&reads.board).await.map_err(|_| UNAVAILABLE)?;
    if state.name().is_none() {
        return Err(MISSING);
    }
    let target = query.target();
    if target.is_some() && !manages(&state, &caller, scope.as_ref()) {
        return Err(FORBIDDEN);
    }
    let subject = match target {
        Some(Target::Hosted) => return Err(UNSUPPORTED),
        Some(Target::User(selector)) => {
            let bound = reads.user(selector);
            let own = own_user_id(&caller, selector);
            let id = bound
                .map(|binding| binding.principal_id.as_str())
                .or_else(|| own.as_ref().map(PrincipalId::as_str))
                .or_else(|| (!selector.contains('@')).then_some(selector));
            match id {
                Some(id) => reads.gateway.auth.assignment_identity(store, &reads.board, id)
                    .await
                    .map_err(|_| UNAVAILABLE)?
                    .filter(|target| matches!(&target.access.principal, Principal::Person(principal) if principal.as_str() == id)),
                None => None,
            }
        }
        Some(Target::Github(selector)) => github_subject(&reads, selector).await?,
        Some(Target::Project(project, environment)) => {
            let bound_id = reads.project_id(project);
            let id = bound_id.unwrap_or(project);
            let workload = if is_project_id(id) {
                let environment = environment.unwrap_or("production");
                let synthetic = project_workload_id(id, environment).ok_or(ReadError::INVALID_QUERY)?;
                if bound_id.is_some() {
                    reads
                        .project(id, environment)
                        .map(|binding| binding.workload_id.clone())
                } else {
                    Some(synthetic)
                }
            } else if environment.is_none() {
                (!id.starts_with(REPOSITORY_WORKLOAD_PREFIX) && reads.repository_by_workload(id).is_none())
                    .then(|| id.to_owned())
            } else {
                return Err(ReadError::INVALID_QUERY);
            };
            match workload {
                Some(id) => reads.gateway.auth.assignment_identity(store, &reads.board, &id)
                    .await
                    .map_err(|_| UNAVAILABLE)?
                    .filter(|target| matches!(&target.access.principal, Principal::Workload(principal) if principal.as_str() == id)),
                None => None,
            }
        }
        Some(Target::App(name)) => match reads.app(name) {
            Some(binding) => reads
                .gateway
                .auth
                .assignment_identity(store, &reads.board, &binding.workload_id)
                .await
                .map_err(|_| UNAVAILABLE)?
                .filter(|caller| {
                    matches!(&caller.access.principal, Principal::Workload(id)
                    if String::from(id.clone()) == binding.workload_id)
                }),
            None => None,
        },
        None => Some(match scope.as_ref() {
            Some(scope) => scope.for_channel(&caller, &query.channel),
            None => caller.clone(),
        }),
    };
    let provenance = if manages(&state, &caller, scope.as_ref()) {
        let (current, provenance) = store.grant_inspection(&reads.board).await.map_err(|_| UNAVAILABLE)?;
        state = current;
        if manages(&state, &caller, scope.as_ref()) {
            provenance
        } else if target.is_some() {
            return Err(FORBIDDEN);
        } else {
            BTreeMap::new()
        }
    } else {
        BTreeMap::new()
    };
    let explanation = subject.and_then(|subject| {
        let explanation = state.explain(&subject.access, &query.channel);
        let provider_workload = matches!(target, Some(Target::App(_) | Target::Github(_)))
            || matches!(target, Some(Target::Project(project, _))
                if is_project_id(project) || project_workload(project).is_some() || reads.project_id(project).is_some());
        let named = !provider_workload
            || state.admits_to_vercel_everyone(&subject.access)
            || !explanation.decision.grant_ids.is_empty();
        named.then_some(explanation)
    });
    let Some(explanation) = explanation else {
        return Ok(Json(json!({
            "channel": query.channel, "pattern": null, "over": [], "level": null,
            "grants": [], "capped": null, "can": [],
        })));
    };
    let grants = views(&reads, &state, &provenance, |id| {
        explanation.decision.grant_ids.iter().any(|deciding| deciding == id)
    });
    let can_see_winner = explanation.level.is_some() || !provenance.is_empty();
    let pattern = can_see_winner.then_some(explanation.decision.pattern).flatten();
    let over = if can_see_winner { explanation.over } else { Vec::new() };
    Ok(Json(json!({
        "channel": query.channel,
        "pattern": pattern,
        "over": over,
        "level": explanation.level,
        "grants": grants,
        "capped": explanation.role_limited.then_some("tenant_role"),
        "can": permission_list(&explanation.decision.permissions),
    })))
}
