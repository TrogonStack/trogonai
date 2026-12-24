#![allow(clippy::expect_used)]

use std::{collections::BTreeSet, sync::Arc};

use anyhow::Context;
use board_domain::board::{AccessContext, GithubIdentity, Permission, Principal};
use board_runtime::{Store, access::Caller, test_support};
use board_server::{Gateway, VercelBindings, VercelProjectBinding, auth::Authority};
use connectrpc::{ConnectError, ErrorCode};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use ulid::Ulid;

const SUBJECT: &str = "opaque-workflow-subject";
const REPOSITORY: &str = "github:repo:123456";

struct WorkflowAuthority {
    owner: String,
    workflow: String,
}

#[async_trait::async_trait]
impl Authority for WorkflowAuthority {
    fn supports_github_claims(&self) -> bool {
        true
    }

    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        Ok(BTreeSet::new())
    }

    async fn assignment_identity(&self, _: &Store, _: &str, _: &str) -> Result<Option<Caller>, ConnectError> {
        Ok(None)
    }

    async fn caller(&self, _: &Store, _: &str, token: &str, profile: Option<&str>) -> Result<Caller, ConnectError> {
        let workflow = token == self.workflow;
        if !workflow && token != self.owner {
            return Err(ConnectError::new(
                ErrorCode::Unauthenticated,
                "unknown fixture credential",
            ));
        }
        let principal = if workflow {
            Principal::Workload(SUBJECT.to_owned().try_into().expect("fixture workload"))
        } else {
            Principal::Person("owner".to_owned().try_into().expect("fixture owner"))
        };
        Ok(Caller {
            credential_until: None,
            access: AccessContext {
                principal,
                github: workflow.then(|| {
                    Box::new(GithubIdentity {
                        repository: "acme/schema-fixture".into(),
                        repository_id: "123456".into(),
                        workflow_ref: Some("acme/schema-fixture/.github/workflows/check.yml@refs/heads/main".into()),
                        git_ref: Some("refs/heads/main".into()),
                        event: Some("push".into()),
                    })
                }),
                groups: BTreeSet::new(),
                role_cap: [Permission::Read, Permission::Post, Permission::Manage]
                    .into_iter()
                    .collect(),
                delegated_cap: None,
            },
            can_create_board: !workflow,
            profile: profile.map(str::to_owned),
            profile_details: None,
        })
    }
}

struct Fixture {
    _broker: test_support::Server,
    server: tokio::task::AbortHandle,
    auth: Arc<WorkflowAuthority>,
    store: Store,
    board: String,
    mount: String,
    http: Client,
}

impl Fixture {
    async fn start(configured: bool) -> anyhow::Result<Self> {
        let broker = test_support::Server::start().await;
        let auth = Arc::new(WorkflowAuthority {
            owner: Ulid::generate().to_string(),
            workflow: Ulid::generate().to_string(),
        });
        let store = Store::open(broker.jetstream().await).await?;
        let gateway = Gateway {
            store: store.clone(),
            auth: auth.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let mount = format!("{origin}/compat/vercel");
        let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
        let bindings = VercelBindings {
            projects: if configured {
                vec![VercelProjectBinding {
                    project_id: "prj_schemafixture".into(),
                    name: Some("schema-fixture".into()),
                    environment: "preview".into(),
                    workload_id: SUBJECT.into(),
                }]
            } else {
                vec![]
            },
            ..Default::default()
        };
        let router = gateway.router_with_vercel_config(
            &board,
            mount.parse()?,
            "schema-fixture",
            configured.then_some("team_schemafixture"),
            bindings,
        )?;
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let fixture = Self {
            _broker: broker,
            server: server.abort_handle(),
            auth,
            store,
            board,
            mount,
            http: Client::new(),
        };
        let mutate = format!("{origin}/v1alpha1/boards/{}:mutate", fixture.board);
        for body in [
            json!({"createName":"Workflow schema creators"}),
            json!({"grant":{"id":"workflow-manager","pattern":"*","grantee":{"workload":SUBJECT},"permissions":["PERMISSION_READ","PERMISSION_MANAGE"]}}),
        ] {
            fixture
                .http
                .post(&mutate)
                .bearer_auth(&fixture.auth.owner)
                .json(&body)
                .send()
                .await?
                .error_for_status()?;
        }
        Ok(fixture)
    }

    fn workflow(&self, request: RequestBuilder, profile: bool) -> RequestBuilder {
        let request = request.bearer_auth(&self.auth.workflow);
        if profile {
            request.header("x-board-profile", "Review-Bot")
        } else {
            request
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn assert_workflow_creator(configured: bool) -> anyhow::Result<()> {
    let fixture = Fixture::start(configured).await?;
    let schemas = format!("{}/schemas", fixture.mount);
    for profiled in [false, true] {
        let expected = if profiled {
            format!("{REPOSITORY}+review-bot")
        } else {
            REPOSITORY.into()
        };
        let me: Value = fixture
            .workflow(fixture.http.get(format!("{}/me", fixture.mount)), profiled)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(me["actor"], expected);
        let name = if profiled {
            "workflow-profile"
        } else {
            "workflow-creator"
        };
        let definition = json!({"name":name,"version":1,"schema":{"type":"object"}});
        let registered: Value = fixture
            .workflow(fixture.http.post(&schemas).json(&definition), profiled)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(registered["created"], true);
        assert_eq!(
            registered["schema"]["by"], me["actor"],
            "schema creator must use the verified workflow actor"
        );
        let id = format!("{name}@1");
        let detail: Value = fixture
            .http
            .get(format!("{schemas}/{id}"))
            .bearer_auth(&fixture.auth.owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(detail["schema"], registered["schema"]);
        let listed: Value = fixture
            .http
            .get(&schemas)
            .bearer_auth(&fixture.auth.owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            listed["schemas"]
                .as_array()
                .context("schema list")?
                .iter()
                .find(|schema| schema["id"] == id),
            Some(&registered["schema"])
        );
        let retried: Value = fixture
            .http
            .post(&schemas)
            .bearer_auth(&fixture.auth.owner)
            .json(&definition)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(retried["created"], false);
        assert_eq!(
            retried["schema"], registered["schema"],
            "the first registrar is immutable"
        );
        let stored = fixture.store.board_schemas.get(&fixture.board, &id).await?;
        assert_eq!(
            stored.registered_by.as_deref(),
            Some(if profiled {
                "opaque-workflow-subject+review-bot"
            } else {
                SUBJECT
            })
        );
        assert_eq!(
            stored.registered_principal,
            Some(Principal::Workload(SUBJECT.to_owned().try_into()?))
        );
        let profile = stored.registered_profile.as_ref().context("verified creator profile")?;
        assert_eq!(profile.workflow_repository_id.as_deref(), Some("123456"));
        assert_eq!(profile.workflow_repository.as_deref(), Some("acme/schema-fixture"));
        let reopened = Store::open(fixture._broker.jetstream().await).await?;
        assert_eq!(reopened.board_schemas.get(&fixture.board, &id).await?, stored);
    }
    fixture
        .store
        .board_schemas
        .register(
            &fixture.board,
            SUBJECT,
            board_runtime::board_schemas::NewSchema {
                name: "unattributed-workflow".into(),
                version: 1,
                description: None,
                schema: json!({"type":"object"}),
            },
        )
        .await?;
    let unattributed: Value = fixture
        .http
        .get(format!("{schemas}/unattributed-workflow@1"))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        unattributed["schema"]["by"], SUBJECT,
        "unknown creators must not acquire a project or workflow identity"
    );
    let stored = fixture
        .store
        .board_schemas
        .get(&fixture.board, "unattributed-workflow@1")
        .await?;
    assert!(stored.registered_principal.is_none());
    assert!(stored.registered_profile.is_none());
    Ok(())
}

#[tokio::test]
async fn workflow_schema_creators_match_verified_actor_refs_and_keep_native_ids() -> anyhow::Result<()> {
    assert_workflow_creator(false).await
}

#[tokio::test]
async fn configured_project_bindings_cannot_replace_verified_workflow_schema_creators() -> anyhow::Result<()> {
    assert_workflow_creator(true).await
}
