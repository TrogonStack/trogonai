use super::{VercelHttpWakeDelivery, VercelWakeCredential};
use crate::{VercelWakeDelivery, VercelWakeTarget};
use anyhow::Result;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
use url::Url;

const TEAM: &str = "team_fixture";
const PROJECT: &str = "prj_fixture";
const PATH: &str = "/api/board/wake";
const HASH: &str = "1d0fe6f9d4dcb7d947e03d5e10911068";
const API_TOKEN: &str = "fixture-api-token";
const API_AUTH: &str = "Bearer fixture-api-token";
const PROTECTION: &str = "fixture-protection-bypass";
const ALIAS: &str = "board.fixture.invalid";

#[derive(Debug)]
struct RequestView {
    method: Method,
    path: String,
    host: Option<String>,
    query: BTreeMap<String, String>,
    authorization: bool,
    api_token_matches: bool,
    protection: bool,
    bypass_matches: bool,
    hash_matches: bool,
    body_empty: bool,
}

struct Provider {
    project: Value,
    deployments: BTreeMap<Option<u64>, Value>,
    redirect: bool,
    requests: Mutex<Vec<RequestView>>,
}

struct Mock {
    origin: Url,
    provider: Arc<Provider>,
    server: JoinHandle<std::io::Result<()>>,
}

impl Mock {
    async fn start(project: Value, deployments: Value, redirect: bool) -> Result<Self> {
        Self::start_with_pages(project, BTreeMap::from([(None, deployments)]), redirect).await
    }

    async fn start_with_pages(
        project: Value,
        deployments: BTreeMap<Option<u64>, Value>,
        redirect: bool,
    ) -> Result<Self> {
        let provider = Arc::new(Provider {
            project,
            deployments,
            redirect,
            requests: Mutex::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?).parse()?;
        let router = Router::new().fallback(request).with_state(provider.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self {
            origin,
            provider,
            server,
        })
    }

    fn delivery(&self, alias: Option<&str>) -> Result<VercelHttpWakeDelivery> {
        Ok(VercelHttpWakeDelivery::new(
            API_TOKEN.into(),
            vec![VercelWakeCredential {
                team_id: TEAM.into(),
                project_id: PROJECT.into(),
                protection_secret: PROTECTION.into(),
                production_alias: alias.map(str::to_owned),
            }],
        )?
        .with_loopback(self.origin.clone()))
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn request(State(provider): State<Arc<Provider>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body_empty = to_bytes(body, 1024).await.is_ok_and(|body| body.is_empty());
    let path = parts.uri.path();
    let value = |name: &str| header_value(&parts.headers, name);
    let query = url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
        .filter(|(key, _)| {
            matches!(
                key.as_ref(),
                "teamId" | "projectId" | "state" | "target" | "branch" | "until"
            )
        })
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<BTreeMap<_, _>>();
    let until = query.get("until").map(|value| value.parse::<u64>()).transpose();
    provider.requests.lock().await.push(RequestView {
        method: parts.method.clone(),
        path: path.into(),
        host: value("host").map(str::to_owned),
        query,
        authorization: parts.headers.contains_key(header::AUTHORIZATION),
        api_token_matches: value("authorization") == Some(API_AUTH),
        protection: parts.headers.contains_key("x-vercel-protection-bypass"),
        bypass_matches: value("x-vercel-protection-bypass") == Some(PROTECTION),
        hash_matches: value("x-board-watchers") == Some(HASH),
        body_empty,
    });
    match (parts.method, path) {
        (Method::GET, "/v9/projects/prj_fixture") => Json(provider.project.clone()).into_response(),
        (Method::GET, "/v7/deployments") => match until {
            Ok(until) => provider.deployments.get(&until).map_or_else(
                || StatusCode::NOT_FOUND.into_response(),
                |page| Json(page.clone()).into_response(),
            ),
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        },
        (Method::POST, PATH) if provider.redirect => {
            (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/never-follow")]).into_response()
        }
        (Method::POST, PATH) => StatusCode::ACCEPTED.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn production_alias(domain: &str, deployment_host: &str) -> Value {
    json!({
        "domain": domain,
        "environment":"production",
        "target":"PRODUCTION",
        "redirect":null,
        "gitBranch":null,
        "deployment":{
            "deploymentHostname":deployment_host,
            "readyState":"READY",
            "id":"dpl_fixture",
            "url":deployment_host
        }
    })
}

fn project(account: &str, id: &str, aliases: Vec<Value>) -> Value {
    json!({"id":id,"accountId":account,"alias":aliases,"customEnvironments":[]})
}

fn deployment(id: &str, branch: &str, host: &str, created_at: u64) -> Value {
    json!({
        "projectId":id,
        "readyState":"READY",
        "createdAt":created_at,
        "url":host,
        "target":null,
        "customEnvironment":null,
        "meta":{"githubCommitRef":branch}
    })
}

fn target(environment: &str, branch: Option<&str>) -> VercelWakeTarget {
    VercelWakeTarget {
        team_id: TEAM.into(),
        project_id: PROJECT.into(),
        environment: environment.into(),
        path: "/api/board".into(),
        branch: branch.map(str::to_owned),
    }
}

fn assert_control(request: &RequestView) {
    assert_eq!(request.method, Method::GET);
    assert_eq!(request.query.get("teamId").map(String::as_str), Some(TEAM));
    assert!(request.authorization && request.api_token_matches);
    assert!(!request.protection && !request.hash_matches);
    assert!(request.body_empty);
}

fn assert_wake(request: &RequestView, host: &str) {
    assert_eq!(request.method, Method::POST);
    assert_eq!(request.path, PATH);
    assert_eq!(request.host.as_deref(), Some(host));
    assert!(request.query.is_empty());
    assert!(!request.authorization);
    assert!(request.protection && request.bypass_matches && request.hash_matches);
    assert!(request.body_empty);
}

#[tokio::test]
async fn wakes_the_linked_production_deployment_over_the_protected_path() -> Result<()> {
    let mock = Mock::start(
        project(
            TEAM,
            PROJECT,
            vec![
                production_alias("other.fixture.invalid", "other-production.vercel.app"),
                production_alias(ALIAS, "selected-production.vercel.app"),
            ],
        ),
        Value::Null,
        false,
    )
    .await?;
    mock.delivery(Some(ALIAS))?
        .wake(&target("production", None), HASH)
        .await?;
    let requests = mock.provider.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_control(&requests[0]);
    assert_eq!(requests[0].path, "/v9/projects/prj_fixture");
    assert_wake(&requests[1], "selected-production.vercel.app");
    Ok(())
}

#[tokio::test]
async fn wakes_the_newest_ready_preview_on_the_registered_branch() -> Result<()> {
    let mut building = deployment(PROJECT, "feature", "building.vercel.app", 500);
    building["readyState"] = json!("BUILDING");
    let mut production = deployment(PROJECT, "feature", "production.vercel.app", 600);
    production["target"] = json!("production");
    let mock = Mock::start(
        project(TEAM, PROJECT, vec![]),
        json!({
            "deployments":[
                deployment(PROJECT, "feature", "old-preview.vercel.app", 100),
                deployment(PROJECT, "feature", "new-preview.vercel.app", 200),
                deployment(PROJECT, "another", "other-branch.vercel.app", 300),
                deployment("prj_foreign", "feature", "other-project.vercel.app", 400),
                building,
                production
            ],
            "pagination":{"next":null}
        }),
        false,
    )
    .await?;
    mock.delivery(None)?
        .wake(&target("preview", Some("feature")), HASH)
        .await?;
    let requests = mock.provider.requests.lock().await;
    let calls = requests
        .iter()
        .filter(|request| request.path == "/v7/deployments")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 1);
    let lookup = calls[0];
    assert_control(lookup);
    for (name, value) in [("projectId", PROJECT), ("branch", "feature"), ("state", "READY")] {
        assert_eq!(lookup.query.get(name).map(String::as_str), Some(value));
    }
    assert_wake(requests.last().expect("preview wake request"), "new-preview.vercel.app");
    Ok(())
}

#[tokio::test]
async fn follows_preview_cursor_when_the_first_page_has_no_eligible_deployment() -> Result<()> {
    let mut production = deployment(PROJECT, "feature", "production.vercel.app", 300);
    production["target"] = json!("production");
    let mock = Mock::start_with_pages(
        Value::Null,
        BTreeMap::from([
            (
                None,
                json!({
                    "deployments":[production, deployment(PROJECT, "other", "other-branch.vercel.app", 250)],
                    "pagination":{"next":200}
                }),
            ),
            (
                Some(200),
                json!({
                    "deployments":[deployment(PROJECT, "feature", "second-page.vercel.app", 150)],
                    "pagination":{"next":null}
                }),
            ),
        ]),
        false,
    )
    .await?;
    mock.delivery(None)?
        .wake(&target("preview", Some("feature")), HASH)
        .await?;
    let requests = mock.provider.requests.lock().await;
    assert_eq!(requests.len(), 3);
    for lookup in &requests[..2] {
        assert_control(lookup);
        assert_eq!(lookup.path, "/v7/deployments");
        assert_eq!(lookup.query.get("projectId").map(String::as_str), Some(PROJECT));
        assert_eq!(lookup.query.get("branch").map(String::as_str), Some("feature"));
        assert_eq!(lookup.query.get("state").map(String::as_str), Some("READY"));
    }
    assert!(!requests[0].query.contains_key("until"));
    assert_eq!(requests[1].query.get("until").map(String::as_str), Some("200"));
    assert_wake(&requests[2], "second-page.vercel.app");
    Ok(())
}

#[tokio::test]
async fn custom_environment_slug_selects_only_the_linked_environment_id() -> Result<()> {
    let mut project = project(TEAM, PROJECT, vec![]);
    project["customEnvironments"] = json!([
        {"id":"env_review","slug":"review"},
        {"id":"env_qa","slug":"qa"}
    ]);

    let mut review = deployment(PROJECT, "review", "review.vercel.app", 100);
    review["customEnvironment"] = json!({"id":"env_review"});
    let mut qa = deployment(PROJECT, "review", "qa.vercel.app", 200);
    qa["customEnvironment"] = json!({"id":"env_qa"});
    let mock = Mock::start(
        project,
        json!({
            "deployments":[deployment(PROJECT, "review", "ordinary-preview.vercel.app", 300), qa, review],
            "pagination":{"next":null}
        }),
        false,
    )
    .await?;
    mock.delivery(None)?.wake(&target("review", None), HASH).await?;
    let requests = mock.provider.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert_control(&requests[0]);
    assert_eq!(requests[0].path, "/v9/projects/prj_fixture");
    assert_control(&requests[1]);
    assert_eq!(requests[1].path, "/v7/deployments");
    assert_eq!(requests[1].query.get("projectId").map(String::as_str), Some(PROJECT));
    assert_eq!(requests[1].query.get("state").map(String::as_str), Some("READY"));
    assert!(!requests[1].query.contains_key("branch"));
    assert_wake(&requests[2], "review.vercel.app");
    Ok(())
}

#[tokio::test]
async fn refuses_cross_project_and_untrusted_production_targets_before_dispatch() -> Result<()> {
    let good = vec![production_alias(ALIAS, "production.vercel.app")];
    for project in [
        project("team_foreign", PROJECT, good.clone()),
        project(TEAM, "prj_foreign", good),
        project(
            TEAM,
            PROJECT,
            vec![production_alias(ALIAS, "not-vercel.app.fixture.invalid")],
        ),
    ] {
        let mock = Mock::start(project, Value::Null, false).await?;
        assert!(
            mock.delivery(Some(ALIAS))?
                .wake(&target("production", None), HASH)
                .await
                .is_err()
        );
        let requests = mock.provider.requests.lock().await;
        assert_eq!(requests.len(), 1);
        assert_control(&requests[0]);
    }

    let mock = Mock::start(Value::Null, Value::Null, false).await?;
    let mut unbound = target("production", None);
    unbound.project_id = "prj_unbound".into();
    assert!(mock.delivery(Some(ALIAS))?.wake(&unbound, HASH).await.is_err());
    assert!(mock.provider.requests.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn refuses_to_follow_a_wake_redirect() -> Result<()> {
    let mock = Mock::start(
        project(TEAM, PROJECT, vec![production_alias(ALIAS, "production.vercel.app")]),
        Value::Null,
        true,
    )
    .await?;
    assert!(
        mock.delivery(Some(ALIAS))?
            .wake(&target("production", None), HASH)
            .await
            .is_err()
    );
    let requests = mock.provider.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_control(&requests[0]);
    assert_wake(&requests[1], "production.vercel.app");
    Ok(())
}
