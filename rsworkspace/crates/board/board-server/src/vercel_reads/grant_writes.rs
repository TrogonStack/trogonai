use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
};
use board_domain::board::{
    BoardError, BoardEventCase, GRANT_RECIPIENT_LIMIT, GrantBundle, GrantCan, GrantChange, GrantRemoval, GrantRules,
    GrantWriteError, Grantee, Permission, Principal, PrincipalId, is_project_id, project_workload, project_workload_id,
};
use board_runtime::access::{Caller, GrantRecord};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ReadError, Reads, authenticate_scoped, grants, scope::Scope, valid_app_name, writes::validates_channel};

use crate::vercel_reads::constants::{
    GRANT_WRITES_APP_NOT_FOUND as APP_NOT_FOUND, GRANT_WRITES_FORBIDDEN as FORBIDDEN, GRANT_WRITES_INVALID as INVALID,
    GRANT_WRITES_PROJECT_NOT_FOUND as PROJECT_NOT_FOUND, GRANT_WRITES_REPOSITORY_NOT_FOUND as REPOSITORY_NOT_FOUND,
    GRANT_WRITES_UNAVAILABLE as UNAVAILABLE,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateBody {
    principals: Vec<Recipient>,
    can: Rules,
    #[serde(default)]
    lock_me_out: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BatchBody {
    grants: Vec<GrantSpec>,
    #[serde(default)]
    lock_me_out: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantSpec {
    principals: Vec<Recipient>,
    can: Rules,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdateBody {
    add: Option<Vec<Recipient>>,
    remove: Option<Vec<Recipient>>,
    can: Option<Rules>,
    #[serde(default)]
    lock_me_out: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RevokeBody {
    #[serde(default)]
    lock_me_out: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Recipient {
    User {
        #[serde(rename = "userId")]
        user_id: Option<String>,
        email: Option<String>,
    },
    Project {
        project: String,
        environments: Option<Vec<String>>,
    },
    Github {
        repository: String,
        #[serde(default, deserialize_with = "selector_field")]
        workflow: Option<String>,
        #[serde(default, deserialize_with = "selector_field")]
        branch: Option<String>,
        #[serde(default, deserialize_with = "selector_field")]
        event: Option<String>,
    },
    App {
        app: String,
    },
    AllApps {},
    AllUsers,
    AllProjects {
        environments: Option<Vec<String>>,
    },
    Everyone,
}

fn selector_field<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

fn principal_id(id: String) -> Result<PrincipalId, ReadError> {
    if id.is_empty() || id.encode_utf16().count() > 200 || id.chars().any(char::is_whitespace) {
        return Err(INVALID);
    }
    id.try_into().map_err(|_| INVALID)
}

fn valid_environment_list(environments: &[String]) -> bool {
    (1..=16).contains(&environments.len())
        && environments
            .iter()
            .all(|environment| (1..=100).contains(&environment.encode_utf16().count()))
}

fn team_environments(environments: &[String]) -> bool {
    valid_environment_list(environments)
        && environments
            .iter()
            .all(|env| matches!(env.as_str(), "production" | "preview" | "development"))
}

impl Recipient {
    fn append_grantees(self, caller: &Caller, reads: &Reads, grantees: &mut Vec<Grantee>) -> Result<(), ReadError> {
        let grantee = match self {
            Self::User { user_id, email } => {
                let id = match (user_id, email) {
                    (Some(user_id), None) => {
                        if let Some(binding) = reads.user(&user_id).filter(|binding| binding.user_id == user_id) {
                            principal_id(binding.principal_id.clone())?
                        } else {
                            let canonical = grants::own_user_id(caller, &user_id);
                            let id = principal_id(user_id)?;
                            canonical.unwrap_or(id)
                        }
                    }
                    (None, Some(email)) if email.contains('@') => {
                        let binding = reads.user(&email).ok_or(INVALID)?;
                        principal_id(binding.principal_id.clone())?
                    }
                    _ => return Err(INVALID),
                };
                Grantee::Individual(Principal::Person(id))
            }
            Self::Project { project, environments } => {
                let bound_id = reads.project_id(&project);
                if bound_id.is_some() || is_project_id(&project) {
                    let environments = environments
                        .filter(|items| valid_environment_list(items))
                        .ok_or(INVALID)?;
                    for environment in environments {
                        let grantee = if let Some(id) = bound_id {
                            let binding = reads.project(id, &environment).ok_or(PROJECT_NOT_FOUND)?;
                            Grantee::VercelProject {
                                project_id: id.to_owned(),
                                name: binding.name.clone(),
                                team: reads.team.clone().ok_or(PROJECT_NOT_FOUND)?,
                                environment,
                                principal: Principal::Workload(
                                    binding.workload_id.clone().try_into().map_err(|_| INVALID)?,
                                ),
                            }
                        } else {
                            let id = project_workload_id(&project, &environment).ok_or(INVALID)?;
                            Grantee::Individual(Principal::Workload(id.try_into().map_err(|_| INVALID)?))
                        };
                        grantees.push(grantee);
                    }
                    return Ok(());
                }
                if environments.is_some()
                    || project.starts_with("prj_")
                    || project_workload(&project).is_some()
                    || project.starts_with(grants::REPOSITORY_WORKLOAD_PREFIX)
                    || reads.repository_by_workload(&project).is_some()
                {
                    return Err(INVALID);
                }
                Grantee::Individual(Principal::Workload(principal_id(project)?))
            }
            Self::Github {
                repository,
                workflow,
                branch,
                event,
            } => {
                let selector = grants::github_selector(reads, repository, workflow, branch, event).ok_or(INVALID)?;
                let bound = reads.repository(&selector.repository).is_some();
                let claims_enabled = reads.gateway.auth.supports_github_claims();
                if selector.is_narrowed() || selector.repository_id.is_some() || (!bound && claims_enabled) {
                    if !claims_enabled {
                        return Err(INVALID);
                    }
                    Grantee::Github(Box::new(selector))
                } else {
                    let id = reads.repository_workload_id(&selector.repository).ok_or(INVALID)?;
                    Grantee::Individual(Principal::Workload(id.try_into().map_err(|_| INVALID)?))
                }
            }
            Self::App { app } => {
                if !valid_app_name(&app) {
                    return Err(INVALID);
                }
                let team = reads.team.clone().ok_or(APP_NOT_FOUND)?;
                let binding = reads.app(&app).ok_or(APP_NOT_FOUND)?;
                Grantee::VercelApp {
                    team,
                    client_id: binding.client_id.clone(),
                    name: binding.slug.clone(),
                    principal: Principal::Workload(binding.workload_id.clone().try_into().map_err(|_| INVALID)?),
                }
            }
            Self::AllApps {} => Grantee::VercelApps {
                team: reads.team.clone().ok_or(INVALID)?,
            },
            Self::AllUsers => Grantee::AllPeople,
            Self::AllProjects { environments } => match (reads.team.as_deref(), environments) {
                (Some(team), Some(environments)) if team_environments(&environments) => {
                    grantees.extend(environments.into_iter().map(|environment| Grantee::VercelProjects {
                        team: team.into(),
                        environment,
                    }));
                    return Ok(());
                }
                (None, None) => Grantee::AllWorkloads,
                _ => return Err(INVALID),
            },
            Self::Everyone => Grantee::Everyone,
        };
        grantees.push(grantee);
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WrittenCan {
    All(String),
    Explicit(Vec<Permission>),
}

type Rules = BTreeMap<String, WrittenCan>;

fn parse_rules(rules: Rules) -> Result<GrantRules, ReadError> {
    if !(1..=64).contains(&rules.len()) {
        return Err(INVALID);
    }
    rules
        .into_iter()
        .map(|(pattern, can)| {
            if pattern != "*" && !validates_channel(pattern.strip_suffix('/').unwrap_or(&pattern)) {
                return Err(INVALID);
            }
            let pattern = pattern.try_into().map_err(|_| INVALID)?;
            let can = match can {
                WrittenCan::All(word) if word == "all" => GrantCan::All,
                WrittenCan::Explicit(values) if values.len() <= 8 => GrantCan::Explicit(values),
                _ => return Err(INVALID),
            };
            Ok((pattern, can))
        })
        .collect()
}

fn parse_recipients(caller: &Caller, recipients: Vec<Recipient>, reads: &Reads) -> Result<Vec<Grantee>, ReadError> {
    if !(1..=GRANT_RECIPIENT_LIMIT).contains(&recipients.len()) {
        return Err(INVALID);
    }
    let mut expanded = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        recipient.append_grantees(caller, reads, &mut expanded)?;
    }
    let mut parsed = Vec::with_capacity(expanded.len());
    for grantee in expanded {
        if !parsed.contains(&grantee) {
            parsed.push(grantee);
        }
    }
    Ok(parsed)
}

fn parse_removals(caller: &Caller, recipients: Vec<Recipient>, reads: &Reads) -> Result<Vec<GrantRemoval>, ReadError> {
    if !(1..=GRANT_RECIPIENT_LIMIT).contains(&recipients.len()) {
        return Err(INVALID);
    }
    let mut parsed = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        let removal = match recipient {
            Recipient::Project { project, environments }
                if reads.project_id(&project).is_some() || is_project_id(&project) =>
            {
                if environments
                    .as_ref()
                    .is_some_and(|items| !valid_environment_list(items))
                {
                    return Err(INVALID);
                }
                GrantRemoval::VercelProject(reads.project_id(&project).unwrap_or(&project).to_owned())
            }
            Recipient::AllProjects { environments } if reads.team.is_some() => {
                if environments.as_deref().is_some_and(|items| !team_environments(items)) {
                    return Err(INVALID);
                }
                GrantRemoval::VercelProjectGroup(reads.team.clone().ok_or(INVALID)?)
            }
            Recipient::Github {
                repository,
                workflow,
                branch,
                event,
            } => {
                let selector = grants::github_selector(reads, repository, workflow, branch, event).ok_or(INVALID)?;
                let repository_workload = if selector.is_narrowed() {
                    None
                } else {
                    reads
                        .repository_workload_id(&selector.repository)
                        .map(PrincipalId::try_from)
                        .transpose()
                        .map_err(|_| INVALID)?
                };
                GrantRemoval::Github {
                    selector: Box::new(selector),
                    repository_workload,
                }
            }
            Recipient::App { app } => {
                if !valid_app_name(&app) {
                    return Err(INVALID);
                }
                let client_id = reads.app(&app).map_or(app.as_str(), |binding| &binding.client_id);
                GrantRemoval::VercelApp {
                    team: reads.team.clone().ok_or(INVALID)?,
                    client_id: client_id.to_owned(),
                }
            }
            recipient => {
                let mut exact = Vec::with_capacity(1);
                recipient.append_grantees(caller, reads, &mut exact)?;
                GrantRemoval::Exact(exact.pop().ok_or(INVALID)?)
            }
        };
        if !parsed.contains(&removal) {
            parsed.push(removal);
        }
    }
    Ok(parsed)
}

impl GrantSpec {
    fn parse(self, caller: &Caller, reads: &Reads) -> Result<GrantBundle, ReadError> {
        Ok(GrantBundle {
            id: format!("g{}", ulid::Ulid::generate().to_string().to_ascii_lowercase()),
            grantees: parse_recipients(caller, self.principals, reads)?,
            can: parse_rules(self.can)?,
            match_subject_first: true,
        })
    }
}

fn valid_id(id: &str) -> Result<(), ReadError> {
    if id.is_empty() || id.len() > 256 || id.contains('/') || id.chars().any(char::is_whitespace) {
        return Err(INVALID);
    }
    Ok(())
}

enum GrantOutcome {
    Completed(Option<Vec<Value>>),
    Pending(u64),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QueuedGrantChange {
    status: &'static str,
    change_id: String,
}

fn pending_response(id: u64) -> Result<(StatusCode, Json<Value>), ReadError> {
    let pending = QueuedGrantChange {
        status: "pending",
        change_id: id.to_string(),
    };
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(pending).map_err(|_| UNAVAILABLE)?),
    ))
}

async fn apply(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    change: GrantChange,
    allow_lockout: bool,
) -> Result<GrantOutcome, ReadError> {
    let scope = scope.map(Scope::grant_scope);
    let store = &reads.gateway.store;
    let recipients: Vec<_> = match &change {
        GrantChange::Create(grants) => grants.iter().flat_map(|grant| &grant.grantees).collect(),
        GrantChange::Update { add, .. } => add.iter().collect(),
        GrantChange::Revoke(_) => Vec::new(),
    };
    if !recipients.is_empty() {
        let state = store.board_state(&reads.board).await.map_err(|_| UNAVAILABLE)?;
        state
            .decide_grant_change(&caller.access, scope.as_ref(), &change, allow_lockout, 0)
            .map_err(reject)?;
        let mut checked = Vec::new();
        for (principal, missing) in recipients.into_iter().filter_map(|grantee| match grantee {
            Grantee::Individual(principal) => {
                let missing = match principal {
                    Principal::Workload(id) if project_workload(id.as_str()).is_some() => PROJECT_NOT_FOUND,
                    Principal::Workload(id)
                        if id.as_str().starts_with(grants::REPOSITORY_WORKLOAD_PREFIX)
                            || reads.repository_by_workload(id.as_str()).is_some() =>
                    {
                        REPOSITORY_NOT_FOUND
                    }
                    _ => INVALID,
                };
                Some((principal, missing))
            }
            Grantee::VercelProject { principal, .. } => Some((principal, PROJECT_NOT_FOUND)),
            Grantee::VercelApp { principal, .. } => Some((principal, APP_NOT_FOUND)),
            _ => None,
        }) {
            if checked.contains(&principal) {
                continue;
            }
            let id = match principal {
                Principal::Person(id) | Principal::Workload(id) => id.as_str(),
            };
            if !reads
                .gateway
                .auth
                .assignment_identity(store, &reads.board, id)
                .await
                .map_err(|_| UNAVAILABLE)?
                .is_some_and(|target| target.access.principal == *principal)
            {
                return Err(missing);
            }
            checked.push(principal);
        }
    }
    let committed = match store
        .mutate_grants(&reads.board, caller, change, scope, allow_lockout)
        .await
    {
        Ok(result) => result,
        Err(error) => {
            if let Some(BoardError::AuthorizationChangePending(id)) = error.downcast_ref::<BoardError>() {
                return Ok(GrantOutcome::Pending(*id));
            }
            return Err(error
                .chain()
                .find_map(|cause| cause.downcast_ref::<GrantWriteError>())
                .map_or(UNAVAILABLE, rejection));
        }
    };
    Ok(GrantOutcome::Completed(committed.map(|result| {
        result
            .events()
            .iter()
            .filter_map(|event| {
                let (grant, at) = match event.event.as_ref()? {
                    BoardEventCase::GrantBundleCreated(event) => (&event.grant, event.at),
                    BoardEventCase::GrantBundleUpdated(event) => (&event.grant, event.at),
                    _ => return None,
                };
                let grant = GrantBundle::try_from(grant.as_option()?).ok()?;
                Some(grants::view(
                    reads,
                    &grant,
                    &GrantRecord {
                        actor: Some(caller.actor()),
                        workflow_repository_id: caller.workflow_repository_id().map(str::to_owned),
                        at: chrono::DateTime::from_timestamp_millis(at),
                        position: 0,
                    },
                ))
            })
            .collect()
    })))
}

fn reject(error: GrantWriteError) -> ReadError {
    rejection(&error)
}

fn rejection(error: &GrantWriteError) -> ReadError {
    match error {
        GrantWriteError::Denied => FORBIDDEN,
        GrantWriteError::Lockout => ReadError(
            StatusCode::CONFLICT,
            "grant_lockout",
            "grant change would remove your management access",
        ),
        GrantWriteError::NotInGrant => ReadError(
            StatusCode::BAD_REQUEST,
            "not_in_grant",
            "the grant does not name that recipient",
        ),
        GrantWriteError::Empty => ReadError(
            StatusCode::BAD_REQUEST,
            "grant_empty",
            "revoke a grant to remove every recipient",
        ),
        GrantWriteError::Board(BoardError::GrantMissing) => {
            ReadError(StatusCode::NOT_FOUND, "grant_not_found", "grant not found")
        }
        GrantWriteError::Board(BoardError::BoardMissing) => {
            ReadError(StatusCode::NOT_FOUND, "board_not_found", "board not found")
        }
        GrantWriteError::Board(BoardError::GrantExists) => {
            ReadError(StatusCode::CONFLICT, "grant_exists", "grant already exists")
        }
        GrantWriteError::Board(_) | GrantWriteError::Invalid | GrantWriteError::InvalidState => INVALID,
        GrantWriteError::AlreadyRevoked => UNAVAILABLE,
    }
}

pub(super) async fn create(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<CreateBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Json(body) = body.map_err(|_| INVALID)?;
    let grant = GrantSpec {
        principals: body.principals,
        can: body.can,
    }
    .parse(&caller, &reads)?;
    let rows = apply(
        &reads,
        &caller,
        scope.as_ref(),
        GrantChange::Create(vec![grant]),
        body.lock_me_out,
    )
    .await?;
    let rows = match rows {
        GrantOutcome::Completed(rows) => rows,
        GrantOutcome::Pending(id) => return pending_response(id),
    };
    let row = rows.and_then(|rows| rows.into_iter().next()).ok_or(UNAVAILABLE)?;
    Ok((
        StatusCode::CREATED,
        Json(crate::vercel_reads::wire::encode(
            crate::vercel_reads::wire::GrantResponse { grant: row },
        )?),
    ))
}

pub(super) async fn batch(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<BatchBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Json(body) = body.map_err(|_| INVALID)?;
    if !(1..=16).contains(&body.grants.len()) {
        return Err(INVALID);
    }
    let grants = body
        .grants
        .into_iter()
        .map(|grant| grant.parse(&caller, &reads))
        .collect::<Result<_, _>>()?;
    let rows = apply(
        &reads,
        &caller,
        scope.as_ref(),
        GrantChange::Create(grants),
        body.lock_me_out,
    )
    .await?;
    let rows = match rows {
        GrantOutcome::Completed(rows) => rows.ok_or(UNAVAILABLE)?,
        GrantOutcome::Pending(id) => return pending_response(id),
    };
    Ok((
        StatusCode::CREATED,
        Json(crate::vercel_reads::wire::encode(
            crate::vercel_reads::wire::GrantsResponse { grants: rows },
        )?),
    ))
}

pub(super) async fn update(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<UpdateBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Json(body) = body.map_err(|_| INVALID)?;
    valid_id(&id)?;
    if body.add.is_none() && body.remove.is_none() && body.can.is_none() {
        return Err(INVALID);
    }
    let add = body
        .add
        .map(|recipients| parse_recipients(&caller, recipients, &reads))
        .transpose()?
        .unwrap_or_default();
    let remove = body
        .remove
        .map(|recipients| parse_removals(&caller, recipients, &reads))
        .transpose()?
        .unwrap_or_default();
    let can = body.can.map(parse_rules).transpose()?;
    let change = GrantChange::Update { id, add, remove, can };
    let rows = apply(&reads, &caller, scope.as_ref(), change, body.lock_me_out).await?;
    let rows = match rows {
        GrantOutcome::Completed(rows) => rows,
        GrantOutcome::Pending(id) => return pending_response(id),
    };
    let row = rows.and_then(|rows| rows.into_iter().next()).ok_or(UNAVAILABLE)?;
    Ok((
        StatusCode::OK,
        Json(crate::vercel_reads::wire::encode(
            crate::vercel_reads::wire::GrantResponse { grant: row },
        )?),
    ))
}

pub(super) async fn revoke(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Option<Json<RevokeBody>>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    valid_id(&id)?;
    let allow_lockout = body.map_err(|_| INVALID)?.is_some_and(|Json(body)| body.lock_me_out);
    let result = apply(&reads, &caller, scope.as_ref(), GrantChange::Revoke(id), allow_lockout).await?;
    let result = match result {
        GrantOutcome::Completed(rows) => rows,
        GrantOutcome::Pending(id) => return pending_response(id),
    };
    Ok((
        StatusCode::OK,
        Json(crate::vercel_reads::wire::encode(
            crate::vercel_reads::wire::RevokedResponse {
                revoked: result.is_some(),
            },
        )?),
    ))
}
