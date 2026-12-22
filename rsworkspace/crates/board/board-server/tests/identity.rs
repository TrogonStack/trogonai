#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use board_domain::board::{vercel_apps_group, vercel_projects_group};
use board_runtime::test_support as common;
use board_server::{
    VercelAppBinding, VercelBindings, VercelProjectBinding, VercelRepositoryBinding, VercelUserBinding,
};
use reqwest::StatusCode;

#[path = "identity/github_actors.rs"]
mod github_actors_tests;
#[path = "identity/github_grant_audit.rs"]
mod github_grant_audit_tests;
#[path = "identity/github_schedules.rs"]
mod github_schedules_tests;
#[path = "identity/github_tasks.rs"]
mod github_tasks_tests;
#[path = "identity/github_watchers.rs"]
mod github_watchers_tests;
#[path = "identity/vercel_wakes.rs"]
mod vercel_wakes_tests;

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_client::trogonai::board::v1alpha1 as api;
use board_runtime::Store;
use board_server::{
    Gateway,
    auth::{Authority, TenantAuthority},
    sign_in::{BrowserSessions, SessionIdentity},
};
use connectrpc::{ErrorCode, Protocol};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::{
    process::Command,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use trogon_std::DockerContainer;
use ulid::Ulid;

const ACCOUNT: &str = "board-test";
const ISSUER: &str = "https://issuer.example.invalid";
const AUDIENCE: &str = "board";
const GITHUB_ISSUER: &str = "https://token.actions.githubusercontent.com";

fn signed_identity() -> Result<(Arc<JwksOidcVerifier>, String)> {
    let (verifier, mut tokens) = signed_identities(&["board-user"])?;
    Ok((verifier, tokens.remove(0)))
}

fn signed_identities(subjects: &[&str]) -> Result<(Arc<JwksOidcVerifier>, Vec<String>)> {
    let claims = subjects
        .iter()
        .map(|subject| json!({"sub":subject}))
        .collect::<Vec<_>>();
    signed_claims(ISSUER, &claims)
}

fn signed_claims(issuer: &str, claims: &[Value]) -> Result<(Arc<JwksOidcVerifier>, Vec<String>)> {
    let private = RsaPrivateKey::new(&mut OsRng, 2048)?;
    let public = private.to_public_key();
    let jwks = serde_json::from_value(json!({"keys":[{
        "kty":"RSA","alg":"RS256","kid":"ephemeral","use":"sig","key_ops":["verify"],
        "n":URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())
    }]}))?;
    let verifier = JwksOidcVerifier::with_static_jwks(OidcIssuerUrl::parse(issuer)?, vec![AUDIENCE.into()], jwks);
    let key = EncodingKey::from_rsa_der(private.to_pkcs1_der()?.as_bytes());
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("ephemeral".into());
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let tokens = claims
        .iter()
        .map(|claims| {
            let mut claims = claims.as_object().context("signed claims must be an object")?.clone();
            claims.insert("iss".into(), json!(issuer));
            claims.entry("aud").or_insert(json!(AUDIENCE));
            claims.insert("iat".into(), json!(now));
            claims.insert("exp".into(), json!(now + 600));
            Ok(encode(&header, &claims, &key)?)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((Arc::new(verifier), tokens))
}

struct SpiceDb {
    _container: DockerContainer,
    endpoint: String,
    token: String,
    client: reqwest::Client,
}

impl SpiceDb {
    async fn start() -> Result<Self> {
        // Joining the process lifeline's PID namespace takes the server down with a test process that aborts
        // or is killed, which never runs the drop that removes it.
        let lifeline = format!("container:{}", common::process_lifeline().await);
        let started = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--pid",
                &lifeline,
                "--publish",
                "127.0.0.1::8443",
                "authzed/spicedb:v1.53.0",
                "serve-testing",
                "--http-enabled",
            ])
            .output();
        let container = DockerContainer::from_run("the SpiceDB test server", started)?;
        let graph = Self {
            endpoint: format!("http://{}", container.published_address(8443)?),
            _container: container,
            token: Ulid::generate().to_string(),
            client: reqwest::Client::new(),
        };
        let response = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let result = graph
                    .client
                    .post(format!("{}/v1/schema/write", graph.endpoint))
                    .bearer_auth(&graph.token)
                    .json(&json!({"schema":include_str!("../permissions.zed")}))
                    .send()
                    .await;
                if let Ok(response) = result
                    && response.status().is_success()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        ensure!(response.is_ok(), "SpiceDB schema was not provisioned");
        Ok(graph)
    }

    async fn group_membership(&self, group: &str, subject: &str, operation: &str) -> Result<()> {
        let group_id = format!("{}/{}", URL_SAFE_NO_PAD.encode(ACCOUNT), URL_SAFE_NO_PAD.encode(group));
        let response = self
            .client
            .post(format!("{}/v1/relationships/write", self.endpoint))
            .bearer_auth(&self.token)
            .json(&json!({"updates":[{
                "operation":operation,
                "relationship":{
                    "resource":{"objectType":"board_group","objectId":group_id},
                    "relation":"member",
                    "subject":{"object":{"objectType":"board_identity","objectId":subject}}
                }
            }]}))
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "SpiceDB group relationship write failed"
        );
        Ok(())
    }

    async fn membership(&self, subject: &str, changes: &[(&str, &str)]) -> Result<()> {
        let updates: Vec<_> = changes
            .iter()
            .map(|(operation, relation)| {
                json!({
                    "operation":operation,
                    "relationship":{"resource":{"objectType":"board_tenant","objectId":ACCOUNT},"relation":relation,
                        "subject":{"object":{"objectType":"board_identity","objectId":subject}}}
                })
            })
            .collect();
        let response = self
            .client
            .post(format!("{}/v1/relationships/write", self.endpoint))
            .bearer_auth(&self.token)
            .json(&json!({"updates":updates}))
            .send()
            .await?;
        ensure!(response.status().is_success(), "SpiceDB relationship write failed");
        Ok(())
    }
}

async fn assert_derived_client_keys(
    client: &reqwest::Client,
    mount: &str,
    token: &str,
    other: &str,
    channel: &str,
    wire_owner: &str,
    native_owner: &str,
) -> Result<()> {
    let key = |owner: &str, hash: char| format!("key:{owner}:{}", hash.to_string().repeat(32));
    let alias = key(wire_owner, 'a');
    let native = key(native_owner, 'a');
    let post = |token: &str, id: &str| {
        client
            .post(format!("{mount}/messages"))
            .bearer_auth(token)
            .json(&json!({"channel":channel,"text":"Derived post","id":id}))
    };
    let raw: Value = post(token, &native).send().await?.error_for_status()?.json().await?;
    let replay: Value = post(token, &alias).send().await?.error_for_status()?.json().await?;
    assert_eq!(replay["message"]["id"], raw["message"]["id"]);
    assert_eq!(
        post(other, &alias).send().await?.status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    let mut posts = reqwest::Url::parse(&format!("{mount}/posts/"))?;
    posts.path_segments_mut().unwrap().pop_if_empty().push(&alias);
    let posted: Value = client
        .get(posts)
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(posted["message"]["id"], raw["message"]["id"]);

    let task = |id: &str| {
        client
            .post(format!("{mount}/tasks"))
            .bearer_auth(token)
            .json(&json!({"channel":channel,"text":"Derived task","id":id}))
    };
    let made: Value = task(&key(wire_owner, 'b'))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let replay: Value = task(&key(native_owner, 'b'))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(replay["task"]["id"], made["task"]["id"]);

    let batch = |id: &str| {
        client
            .post(format!("{mount}/tasks/batch"))
            .bearer_auth(token)
            .json(&json!({"channel":channel,"tasks":[{"text":"Derived batch"}],"id":id}))
    };
    let made: Value = batch(&key(native_owner, 'c'))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let replay: Value = batch(&key(wire_owner, 'c'))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(replay["tasks"][0]["id"], made["tasks"][0]["id"]);
    let mut batches = reqwest::Url::parse(&format!("{mount}/tasks/batch/"))?;
    batches
        .path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(&key(wire_owner, 'c'));
    let found: Value = client
        .get(batches)
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(found["tasks"][0]["id"], made["tasks"][0]["id"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_github_workload_can_use_the_same_tenant_as_people() -> Result<()> {
    Box::pin(exercise_signed_github_workload()).await
}

async fn exercise_signed_github_workload() -> Result<()> {
    let graph = SpiceDb::start().await?;
    let broker = common::Server::start().await;
    let (primary, people) = signed_claims(
        ISSUER,
        &[json!({
            "sub":"board-user",
            "repository":"acme/board-fixture",
            "repository_id":"123456",
            "workflow_ref":"acme/board-fixture/.github/workflows/ci.yml@refs/heads/main",
            "ref":"refs/heads/main",
            "event_name":"push",
        })],
    )?;
    let person = &people[0];
    let claims = json!({
        "sub":"repo:acme/board-fixture:ref:refs/heads/main",
        "repository":"acme/board-fixture",
        "repository_id":"123456",
        "workflow_ref":"acme/board-fixture/.github/workflows/ci.yml@refs/heads/main",
        "ref":"refs/heads/main",
        "event_name":"push",
    });
    let mut wrong_audience = claims.clone();
    wrong_audience["aud"] = json!("another-board");
    let mut missing_repository = claims.clone();
    missing_repository["repository_id"] = Value::Null;
    let mut wrong_repository = claims.clone();
    wrong_repository["repository_id"] = json!("765432");
    let mut wrong_workflow = claims.clone();
    wrong_workflow["workflow_ref"] = json!("acme/board-fixture/.github/workflows/ci.yml@other.yml@refs/heads/main");
    let mut wrong_branch = claims.clone();
    wrong_branch["ref"] = json!("refs/heads/release");
    wrong_branch["workflow_ref"] = json!("acme/board-fixture/.github/workflows/ci.yml@refs/heads/release");
    let mut wrong_event = claims.clone();
    wrong_event["event_name"] = json!("pull_request");
    let mut renamed = claims.clone();
    renamed["repository"] = json!("acme/renamed");
    renamed["workflow_ref"] = json!("acme/renamed/.github/workflows/ci.yml@refs/heads/main");
    let mut missing_workflow = claims.clone();
    missing_workflow["workflow_ref"] = Value::Null;
    let mut another_workload = claims.clone();
    another_workload["sub"] = json!("repo:acme/board-fixture:environment:fixture");
    let mut renamed_another_workload = renamed.clone();
    renamed_another_workload["sub"] = another_workload["sub"].clone();
    let (github, tokens) = signed_claims(
        GITHUB_ISSUER,
        &[
            claims,
            wrong_audience,
            missing_repository,
            wrong_repository,
            wrong_workflow,
            wrong_branch,
            wrong_event,
            renamed,
            missing_workflow,
            another_workload,
            renamed_another_workload,
        ],
    )?;
    let mut subjects = Vec::new();
    for (verifier, token, kind) in [
        (&primary, person, "person"),
        (&github, &tokens[0], "workload"),
        (&github, &tokens[9], "workload"),
    ] {
        let verified = verifier
            .verify(&BearerToken::new(token), &AudienceAccount::new(ACCOUNT))
            .await?;
        let subject = verified.claims().caller_id.as_str();
        graph
            .membership(
                subject,
                &[("OPERATION_TOUCH", kind), ("OPERATION_TOUCH", "administrator")],
            )
            .await?;
        subjects.push(subject.to_owned());
    }
    let authority = TenantAuthority::with_verifier(primary, ACCOUNT, &graph.endpoint, graph.token.clone())?
        .with_github_verifier(github);
    let store = Store::open(broker.jetstream().await).await?.with_tenant_id(ACCOUNT);
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());

    let person_caller = authority.caller(&store, &board, person, None).await?;
    assert!(matches!(
        person_caller.access.principal,
        board_domain::board::Principal::Person(_)
    ));
    assert!(person_caller.access.github.is_none());

    let workflow = authority.caller(&store, &board, &tokens[0], None).await?;
    assert!(matches!(
        workflow.access.principal,
        board_domain::board::Principal::Workload(_)
    ));
    let facts = workflow.access.github.as_deref().context("verified GitHub facts")?;
    assert_eq!(facts.repository, "acme/board-fixture");
    assert_eq!(facts.repository_id, "123456");
    assert_eq!(
        facts.workflow_ref.as_deref(),
        Some("acme/board-fixture/.github/workflows/ci.yml@refs/heads/main")
    );
    assert_eq!(facts.git_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(facts.event.as_deref(), Some("push"));

    let normalized = workflow.access.narrow(&[board_domain::board::Permission::Read].into());
    let mut owner = workflow.owner();
    owner.delegated_cap = normalized.delegated_cap;
    owner.delegated_until = workflow.credential_until;
    let handle = store.handles.issue(store.tenant_id(), &board, owner.clone()).await?;
    let reopened = Store::open(broker.jetstream().await).await?.with_tenant_id(ACCOUNT);
    let stored = reopened
        .handles
        .resolve(reopened.tenant_id(), &handle, &board)
        .await?
        .context("stored GitHub handle owner")?;
    assert_eq!(stored, owner);
    let recalled = authority
        .recall(&store, &board, &owner)
        .await?
        .context("current GitHub workload")?;
    assert_eq!(recalled.access.github.as_deref(), Some(facts));
    assert!(
        authority
            .assignment_identity(&store, &board, &subjects[1])
            .await?
            .context("tenant workload")?
            .access
            .github
            .is_none()
    );

    let mut compact = tokens[0].split('.');
    let header = compact.next().context("signed JWT header")?;
    let payload = compact.next().context("signed JWT payload")?;
    let signature = compact.next().context("signed JWT signature")?;
    let mut claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    claims["repository_id"] = json!("654321");
    let forged = format!(
        "{header}.{}.{signature}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
    );
    for rejected in [&tokens[1], &tokens[2], &forged] {
        let failure = authority.caller(&store, &board, rejected, None).await.unwrap_err();
        assert_eq!(failure.code, ErrorCode::Unauthenticated);
    }

    let authority = Arc::new(authority);
    let gateway = Gateway {
        store: store.clone(),
        auth: authority.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let router = gateway.router_with_vercel_config(
        &board,
        mount.parse()?,
        AUDIENCE,
        None,
        board_server::VercelBindings {
            repositories: vec![board_server::VercelRepositoryBinding {
                repository: "acme/board-fixture".into(),
                workload_id: subjects[1].clone(),
                repository_id: Some("123456".into()),
            }],
            ..Default::default()
        },
    )?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let sdk = board_client::connect(&endpoint, Protocol::Connect, Some(person), None)?;
    sdk.mutate_board(api::MutateBoardRequest {
        board_id: board.clone(),
        action: Some(api::mutate_board_request::Action::CreateName("GitHub fixture".into())),
        ..Default::default()
    })
    .await?;
    let workflow_identity: Value = graph
        .client
        .get(format!("{mount}/me"))
        .bearer_auth(&tokens[0])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(workflow_identity["kind"], "workflow");
    assert_eq!(workflow_identity["actor"], "github:repo:123456");
    assert_eq!(workflow_identity["principal"], "github:repo:123456");
    assert_eq!(workflow_identity["handle"], "acme/board-fixture");
    assert_eq!(workflow_identity["name"], "acme/board-fixture");

    let grant = graph.client.post(format!("{mount}/grants"))
        .bearer_auth(person)
        .json(&json!({
            "principals":[{"kind":"github","repository":"acme/board-fixture","workflow":"ci.yml","branch":"main","event":"push"}],
            "can":{
                "*":["manage"],
                "ci/workflow/":["read","post","label","react"],
                "ci/grant-audit/":["read","post","manage"]
            },
        }))
        .send().await?;
    let status = grant.status();
    let response: Value = grant.json().await?;
    assert_eq!(status, reqwest::StatusCode::CREATED, "{response}");
    assert_eq!(
        response["grant"]["principals"][0],
        json!({"kind":"github","repository":"acme/board-fixture","repositoryId":"123456",
            "workflow":".github/workflows/ci.yml","branch":"main","event":"push"}),
    );
    assert_eq!(response["grant"]["by"], person_caller.actor());
    Box::pin(assert_derived_client_keys(
        &graph.client,
        &mount,
        &tokens[0],
        person,
        "ci/workflow/derived",
        "github:repo:123456",
        &workflow.actor(),
    ))
    .await?;
    Box::pin(github_grant_audit_tests::assert_attribution(
        &graph.client,
        &mount,
        &tokens[0],
        person,
        &response["grant"],
    ))
    .await?;
    let channel_creator = Box::pin(github_actors_tests::channel_creator(
        &graph.client,
        &mount,
        &tokens[0],
        person,
    ))
    .await?;
    let schedule_canceller = Box::pin(github_schedules_tests::schedule_canceller(
        &graph.client,
        &mount,
        &tokens[0],
        person,
        &person_caller.actor(),
    ))
    .await?;
    assert_eq!(
        (channel_creator, schedule_canceller),
        (
            json!({"actor":"github:repo:123456+channel-bot","principal":"github:repo:123456","profile":"channel-bot"}),
            json!({"actor":"github:repo:123456+cancel-bot","principal":"github:repo:123456","profile":"cancel-bot"}),
        ),
    );
    let actor = workflow_identity["actor"].as_str().context("workflow actor ID")?;
    Box::pin(github_actors_tests::assert_views(
        &graph.client,
        &mount,
        &tokens[0],
        &tokens[9],
        person,
        actor,
        &workflow.actor(),
    ))
    .await?;
    let other_actor = authority.caller(&store, &board, &tokens[9], None).await?.actor();
    Box::pin(github_actors_tests::assert_historical_reaction_removals(
        &graph.client,
        &mount,
        &store,
        &board,
        person,
        [(&tokens[0], &workflow.actor()), (&tokens[9], &other_actor)],
    ))
    .await?;
    Box::pin(github_tasks_tests::assert_views(
        &graph.client,
        &mount,
        &tokens[0],
        &tokens[9],
        person,
    ))
    .await?;
    Box::pin(github_actors_tests::check_stock_sdk(&mount, &tokens[0])).await?;
    let grant_id = response["grant"]["id"].as_str().context("workflow grant ID")?;
    let write = async |token: &str| {
        graph
            .client
            .post(format!("{mount}/messages"))
            .bearer_auth(token)
            .json(&json!({"channel":"ci/workflow/result","text":"Workflow result"}))
            .send()
            .await
            .map(|response| response.status())
    };
    for token in [&tokens[0], &tokens[7]] {
        assert_eq!(write(token).await?, reqwest::StatusCode::CREATED);
    }
    for token in &tokens[3..7] {
        assert_eq!(write(token).await?, reqwest::StatusCode::FORBIDDEN);
    }
    assert_eq!(write(&tokens[8]).await?, reqwest::StatusCode::FORBIDDEN);
    Box::pin(github_actors_tests::assert_repository_rename(
        &graph.client,
        &mount,
        person,
        (&tokens[0], &tokens[7], &workflow.actor()),
        (&tokens[9], &tokens[10], &other_actor),
    ))
    .await?;
    let null_selector = graph
        .client
        .post(format!("{mount}/grants"))
        .bearer_auth(person)
        .json(&json!({
            "principals":[{"kind":"github","repository":"acme/board-fixture","workflow":null}],
            "can":{"ci/workflow/":["read","post"]},
        }))
        .send()
        .await?;
    assert_eq!(null_selector.status(), reqwest::StatusCode::BAD_REQUEST);
    let explain = async |event: &str| -> Result<Value> {
        Ok(graph
            .client
            .get(format!("{mount}/grants/explain"))
            .bearer_auth(person)
            .query(&[
                ("channel", "ci/workflow/result"),
                ("github", "ACME/BOARD-FIXTURE"),
                ("workflow", "ci.yml"),
                ("event", event),
            ])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    assert_eq!(explain("push").await?["can"], json!(["read", "post", "react", "label"]));
    assert_eq!(explain("pull_request").await?["can"], json!([]));

    let state = store.board_state(&board).await?;
    let channel = "ci/workflow/result".parse()?;
    assert_eq!(
        state.resolve(&recalled.access, &channel).permissions,
        [board_domain::board::Permission::Read].into()
    );

    let delivered = github_schedules_tests::queue(&graph.client, &mount, &tokens[0], "Scheduled by main").await?;
    github_schedules_tests::reconcile(&gateway).await?;
    github_schedules_tests::assert_outcome(&store, &board, &person_caller, &delivered, true).await?;

    let js = broker.jetstream().await;
    let mut notifications = github_watchers_tests::register(&endpoint, &board, &tokens[0], &js.client()).await?;
    Box::pin(github_watchers_tests::register_pull(
        &graph.client,
        &mount,
        &tokens[0],
        &tokens[9],
        person,
    ))
    .await?;
    let publish = async |text: &str| -> Result<String> {
        let response: Value = graph
            .client
            .post(format!("{mount}/messages"))
            .bearer_auth(person)
            .json(&json!({"channel":"ci/workflow/result","text":text}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response["message"]["id"]
            .as_str()
            .context("published message ID")?
            .to_owned())
    };
    let visible = publish("Visible under the main branch grant").await?;
    github_schedules_tests::reconcile(&gateway).await?;
    github_watchers_tests::assert_delivery(&mut notifications, "Visible under the main branch grant").await?;
    Box::pin(github_watchers_tests::assert_pull_delivery(
        &graph.client,
        &mount,
        &tokens[0],
        &tokens[9],
        &visible,
    ))
    .await?;

    let revoked =
        github_schedules_tests::queue(&graph.client, &mount, &tokens[0], "Scheduled before the grant changed").await?;
    publish("Queued before the grant changed").await?;

    let updated: Value = graph.client.post(format!("{mount}/grants/{grant_id}/update"))
        .bearer_auth(person)
        .json(&json!({
            "remove":[{"kind":"github","repository":"acme/board-fixture","branch":"refs/heads/main"}],
            "add":[{"kind":"github","repository":"acme/board-fixture","workflow":"ci.yml","branch":"release","event":"push"}],
        }))
        .send().await?.error_for_status()?.json().await?;
    assert_eq!(updated["grant"]["principals"].as_array().unwrap().len(), 1);
    assert_eq!(updated["grant"]["principals"][0]["branch"], "release");
    assert_eq!(write(&tokens[0]).await?, reqwest::StatusCode::FORBIDDEN);
    assert_eq!(write(&tokens[5]).await?, reqwest::StatusCode::CREATED);

    assert!(
        store
            .board_state(&board)
            .await?
            .resolve(&recalled.access, &channel)
            .permissions
            .is_empty()
    );
    let release = authority.caller(&store, &board, &tokens[5], None).await?;
    assert_eq!(release.access.principal, workflow.access.principal);
    assert!(
        store
            .channel_access(&board, &release.access, &channel)
            .await?
            .permissions
            .contains(&board_domain::board::Permission::Read)
    );
    assert!(
        store
            .channel_access(&board, &workflow.access, &channel)
            .await?
            .permissions
            .is_empty()
    );

    let reopened = Box::pin(Store::open(broker.jetstream().await))
        .await?
        .with_tenant_id(ACCOUNT);
    let restarted = Gateway {
        store: reopened,
        auth: authority.clone(),
    };
    github_schedules_tests::reconcile(&restarted).await?;
    github_schedules_tests::assert_outcome(&restarted.store, &board, &person_caller, &revoked, false).await?;
    github_watchers_tests::assert_withheld(&mut notifications).await;
    assert!(
        github_watchers_tests::pull(&graph.client, &mount, &tokens[0])
            .await?
            .is_empty()
    );

    server.abort();
    graph
        .membership(&subjects[1], &[("OPERATION_DELETE", "workload")])
        .await?;
    assert!(authority.recall(&store, &board, &owner).await?.is_none());
    graph.membership(&subjects[1], &[("OPERATION_TOUCH", "person")]).await?;
    let failure = authority.caller(&store, &board, &tokens[0], None).await.unwrap_err();
    assert_eq!(failure.code, ErrorCode::PermissionDenied);
    assert!(authority.recall(&store, &board, &owner).await?.is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vercel_provider_grants_follow_current_membership_of_signed_workloads() -> Result<()> {
    let graph = SpiceDb::start().await?;
    let broker = common::Server::start().await;
    let (verifier, tokens) = signed_identities(&[
        "grant-owner",
        "app-workload",
        "production-workload",
        "grant-recipient",
        "repository-workload",
    ])?;
    let mut subjects = Vec::new();
    for token in &tokens {
        let verified = verifier
            .verify(&BearerToken::new(token), &AudienceAccount::new(ACCOUNT))
            .await?;
        subjects.push(verified.claims().caller_id.as_str().to_owned());
    }
    graph
        .membership(
            &subjects[0],
            &[("OPERATION_TOUCH", "person"), ("OPERATION_TOUCH", "administrator")],
        )
        .await?;
    for workload in [&subjects[1], &subjects[2], &subjects[4]] {
        graph
            .membership(
                workload,
                &[("OPERATION_TOUCH", "workload"), ("OPERATION_TOUCH", "contributor")],
            )
            .await?;
    }
    graph
        .membership(
            &subjects[3],
            &[("OPERATION_TOUCH", "person"), ("OPERATION_TOUCH", "contributor")],
        )
        .await?;
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?.with_tenant_id(ACCOUNT),
        auth: Arc::new(TenantAuthority::with_verifier(
            verifier,
            ACCOUNT,
            &graph.endpoint,
            graph.token.clone(),
        )?),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let team = "team_identityfixture";
    let router = gateway.router_with_vercel_config(
        &board,
        mount.parse()?,
        AUDIENCE,
        Some(team),
        VercelBindings {
            apps: vec![VercelAppBinding {
                client_id: "app_fixture".into(),
                slug: Some("fixture-app".into()),
                workload_id: subjects[1].clone(),
            }],
            projects: vec![VercelProjectBinding {
                project_id: "prj_identityfixture".into(),
                name: Some("fixture-project".into()),
                environment: "production".into(),
                workload_id: subjects[2].clone(),
            }],
            repositories: vec![
                VercelRepositoryBinding {
                    repository: "acme/board-fixture".into(),
                    workload_id: subjects[4].clone(),
                    repository_id: None,
                },
                VercelRepositoryBinding {
                    repository: "acme/wrong-kind".into(),
                    workload_id: subjects[3].clone(),
                    repository_id: None,
                },
            ],
            users: vec![
                VercelUserBinding {
                    user_id: "usr_fixture".into(),
                    email: Some("Recipient@Example.invalid".into()),
                    principal_id: subjects[3].clone(),
                },
                VercelUserBinding {
                    user_id: "usr_wrong_kind".into(),
                    email: None,
                    principal_id: subjects[1].clone(),
                },
            ],
            ..Default::default()
        },
    )?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let sdk = board_client::connect(&endpoint, Protocol::Connect, Some(&tokens[0]), None)?;
    sdk.mutate_board(api::MutateBoardRequest {
        board_id: board,
        action: Some(api::mutate_board_request::Action::CreateName(
            "Provider grant fixture".into(),
        )),
        ..Default::default()
    })
    .await?;
    graph.client.post(format!("{mount}/grants/batch")).bearer_auth(&tokens[0])
        .json(&json!({"grants":[
            {"principals":[{"kind":"app","app":"fixture-app"}],"can":{"ci/apps/":["read","post"]}},
            {"principals":[{"kind":"all-apps"}],"can":{"ci/all-apps/":["read","post"]}},
            {"principals":[{"kind":"all-projects","environments":["production"]}],"can":{"ci/projects/":["read","post"]}},
        ]})).send().await?.error_for_status()?;

    let repository = "acme/board-fixture";
    let repository_grant = graph
        .client
        .post(format!("{mount}/grants"))
        .bearer_auth(&tokens[0])
        .json(&json!({
            "principals":[{"kind":"github","repository":repository}],
            "can":{"ci/repository/":["read","post"]},
        }))
        .send()
        .await?;
    let status = repository_grant.status();
    let repository_grant: Value = repository_grant.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{repository_grant}");
    assert_eq!(
        repository_grant["grant"]["principals"],
        json!([{"kind":"github","repository":repository,"repositoryId":null}]),
    );

    for invalid in [
        json!({"kind":"github","repository":"acme/missing"}),
        json!({"kind":"github","repository":"acme/wrong-kind"}),
        json!({"kind":"github","repository":repository,"workflow":"ci.yml"}),
        json!({"kind":"github","repository":repository,"branch":"main"}),
        json!({"kind":"github","repository":repository,"event":"push"}),
        json!({"kind":"project","project":subjects[4]}),
    ] {
        let rejected = graph
            .client
            .post(format!("{mount}/grants"))
            .bearer_auth(&tokens[0])
            .json(&json!({"principals":[invalid],"can":{"ci/repository/":["read","post"]}}))
            .send()
            .await?;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{invalid}");
    }
    let repository_grant_id = repository_grant["grant"]["id"]
        .as_str()
        .context("repository grant ID")?;
    let explained: Value = graph
        .client
        .get(format!("{mount}/grants/explain"))
        .bearer_auth(&tokens[0])
        .query(&[("channel", "ci/repository/check"), ("github", "ACME/BOARD-FIXTURE")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(explained["level"], "principal");
    assert_eq!(explained["can"], json!(["read", "post"]));

    let person_grant = graph
        .client
        .post(format!("{mount}/grants"))
        .bearer_auth(&tokens[0])
        .json(&json!({
            "principals":[{"kind":"user","email":"Recipient@Example.invalid"}],
            "can":{"ci/partner/":["read","post"]},
        }))
        .send()
        .await?;
    let status = person_grant.status();
    let person_grant: Value = person_grant.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{person_grant}");
    assert_eq!(
        person_grant["grant"]["principals"],
        json!([{"kind":"user","userId":"usr_fixture","email":"recipient@example.invalid"}]),
    );

    let person_grant_id = person_grant["grant"]["id"].as_str().context("person grant ID")?;
    for invalid in [
        json!({"kind":"user","userId":"usr_fixture","email":"recipient@example.invalid"}),
        json!({"kind":"user","email":"unknown@example.invalid"}),
        json!({"kind":"user","userId":"usr_wrong_kind"}),
    ] {
        let status = graph
            .client
            .post(format!("{mount}/grants"))
            .bearer_auth(&tokens[0])
            .json(&json!({"principals":[invalid],"can":{"ci/partner/":["read","post"]}}))
            .send()
            .await?
            .status();
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    for selector in ["usr_fixture", "Recipient@Example.invalid"] {
        let explained: Value = graph
            .client
            .get(format!("{mount}/grants/explain"))
            .bearer_auth(&tokens[0])
            .query(&[("channel", "ci/partner/check"), ("user", selector)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(explained["level"], "principal");
        assert_eq!(explained["can"], json!(["read", "post"]));
        assert_eq!(
            explained["grants"][0]["principals"],
            person_grant["grant"]["principals"]
        );
    }

    let create_project_grant = async |project: &str, environment: &str| {
        graph
            .client
            .post(format!("{mount}/grants"))
            .bearer_auth(&tokens[0])
            .json(&json!({
                "principals":[{"kind":"project","project":project,"environments":[environment]}],
                "can":{"ci/named-project/":["read","post"]},
            }))
            .send()
            .await
    };
    for (project, environment) in [("fixture-project", "preview"), ("prj_unmapped", "production")] {
        let response = create_project_grant(project, environment).await?;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value = response.json().await?;
        assert_eq!(body["error"]["code"], "project_not_found");
    }
    let named = create_project_grant("fixture-project", "production").await?;
    let status = named.status();
    let named: Value = named.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{named}");
    assert_eq!(
        named["grant"]["principals"],
        json!([{
            "kind":"project","projectId":"prj_identityfixture","name":"fixture-project",
            "teamId":team,"environments":["production"],
        }]),
    );
    let grant = named["grant"]["id"].as_str().context("named project grant id")?;

    let write = async |token: &str, channel| {
        graph
            .client
            .post(format!("{mount}/messages"))
            .bearer_auth(token)
            .json(&json!({"channel":channel,"text":"Verified workload"}))
            .send()
            .await
            .map(|response| response.status())
    };
    assert_eq!(write(&tokens[2], "ci/named-project/run").await?, StatusCode::FORBIDDEN);
    assert_eq!(write(&tokens[3], "ci/partner/check").await?, StatusCode::CREATED);
    assert_eq!(write(&tokens[1], "ci/partner/check").await?, StatusCode::FORBIDDEN);
    let denied = graph
        .client
        .get(format!("{mount}/grants/explain"))
        .bearer_auth(&tokens[3])
        .query(&[("channel", "ci/partner/check"), ("user", "usr_fixture")])
        .send()
        .await?
        .status();
    assert_eq!(denied, StatusCode::FORBIDDEN);
    graph
        .membership(&subjects[3], &[("OPERATION_DELETE", "person")])
        .await?;
    assert_eq!(write(&tokens[3], "ci/partner/check").await?, StatusCode::NOT_FOUND);
    graph.membership(&subjects[3], &[("OPERATION_TOUCH", "person")]).await?;
    assert_eq!(write(&tokens[3], "ci/partner/check").await?, StatusCode::CREATED);
    let replaced: Value = graph
        .client
        .post(format!("{mount}/grants/{person_grant_id}/update"))
        .bearer_auth(&tokens[0])
        .json(&json!({
            "remove":[{"kind":"user","email":"recipient@example.invalid"}],
            "add":[{"kind":"user","userId":"usr_fixture"}],
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(replaced["grant"]["principals"], person_grant["grant"]["principals"]);
    let revoked: Value = graph
        .client
        .post(format!("{mount}/grants/{person_grant_id}/revoke"))
        .bearer_auth(&tokens[0])
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(revoked["revoked"], true);
    assert_eq!(write(&tokens[3], "ci/partner/check").await?, StatusCode::FORBIDDEN);

    assert_eq!(write(&tokens[4], "ci/repository/check").await?, StatusCode::CREATED);
    assert_eq!(write(&tokens[1], "ci/repository/check").await?, StatusCode::FORBIDDEN);
    graph
        .membership(&subjects[4], &[("OPERATION_DELETE", "workload")])
        .await?;
    assert_eq!(write(&tokens[4], "ci/repository/check").await?, StatusCode::NOT_FOUND);
    graph
        .membership(&subjects[4], &[("OPERATION_TOUCH", "workload")])
        .await?;
    let replaced: Value = graph
        .client
        .post(format!("{mount}/grants/{repository_grant_id}/update"))
        .bearer_auth(&tokens[0])
        .json(&json!({
            "remove":[{"kind":"github","repository":"ACME/BOARD-FIXTURE"}],
            "add":[{"kind":"github","repository":repository}],
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(replaced["grant"]["principals"], repository_grant["grant"]["principals"]);
    assert_eq!(write(&tokens[4], "ci/repository/check").await?, StatusCode::CREATED);
    let revoked: Value = graph
        .client
        .post(format!("{mount}/grants/{repository_grant_id}/revoke"))
        .bearer_auth(&tokens[0])
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(revoked["revoked"], true);
    assert_eq!(write(&tokens[4], "ci/repository/check").await?, StatusCode::FORBIDDEN);

    let app_group = vercel_apps_group(team);
    let project_group = vercel_projects_group(team, "production");
    let targets = [
        (&tokens[1], &subjects[1], &app_group, "ci/apps/run"),
        (&tokens[2], &subjects[2], &project_group, "ci/projects/run"),
    ];
    for (_, subject, group, _) in targets {
        let group_id = format!("{}/{}", URL_SAFE_NO_PAD.encode(ACCOUNT), URL_SAFE_NO_PAD.encode(group));
        let check = graph
            .client
            .post(format!("{}/v1/permissions/check", graph.endpoint))
            .bearer_auth(&graph.token)
            .json(&json!({
                "consistency":{"fullyConsistent":true},
                "resource":{"objectType":"board_group","objectId":group_id},
                "permission":"member",
                "subject":{"object":{"objectType":"board_identity","objectId":subject}}
            }))
            .send()
            .await?;
        let status = check.status();
        let result: Value = check.json().await?;
        assert_eq!(status, StatusCode::OK, "{}", result["message"]);
        assert_eq!(result["permissionship"], "PERMISSIONSHIP_NO_PERMISSION");
    }
    assert_eq!(write(&tokens[1], "ci/all-apps/run").await?, StatusCode::FORBIDDEN);
    for (token, subject, group, channel) in targets {
        assert_eq!(write(token, channel).await?, StatusCode::FORBIDDEN);
        graph.group_membership(group, subject, "OPERATION_TOUCH").await?;
        assert_eq!(write(token, channel).await?, StatusCode::CREATED);
    }
    let me = |token: &str| graph.client.get(format!("{mount}/me")).bearer_auth(token);
    let owner: Value = me(&tokens[0]).send().await?.error_for_status()?.json().await?;
    assert_eq!(owner["kind"], "person");
    assert_eq!(owner["principal"], subjects[0]);

    let project: Value = me(&tokens[2]).send().await?.error_for_status()?.json().await?;
    assert_eq!(project["principal"], "vercel:project:prj_identityfixture:production");
    assert_eq!(project["actor"], project["principal"]);
    assert_eq!(project["kind"], "deployment");
    assert_eq!(project["handle"], "fixture-project");
    assert_eq!(project["name"], "fixture-project");
    Box::pin(assert_derived_client_keys(
        &graph.client,
        &mount,
        &tokens[2],
        &tokens[0],
        "ci/named-project/run",
        "vercel:project:prj_identityfixture:production",
        &subjects[2],
    ))
    .await?;

    let profiled: Value = me(&tokens[2])
        .header("x-board-profile", "Release-Bot")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(profiled["principal"], project["principal"]);
    assert_eq!(
        profiled["actor"],
        "vercel:project:prj_identityfixture:production+release-bot"
    );
    assert_eq!(profiled["kind"], "agent");
    assert_eq!(
        profiled["via"],
        json!({"name":"fixture-project","environment":"production"})
    );
    assert_eq!(write(&tokens[1], "ci/projects/run").await?, StatusCode::FORBIDDEN);
    assert_eq!(write(&tokens[2], "ci/apps/run").await?, StatusCode::FORBIDDEN);
    assert_eq!(write(&tokens[1], "ci/all-apps/run").await?, StatusCode::CREATED);
    assert_eq!(write(&tokens[2], "ci/all-apps/run").await?, StatusCode::FORBIDDEN);
    assert_eq!(write(&tokens[2], "ci/named-project/run").await?, StatusCode::CREATED);
    assert_eq!(write(&tokens[1], "ci/named-project/run").await?, StatusCode::FORBIDDEN);
    let explain_project = async |project: &str, environment: Option<&str>| -> Result<Value> {
        let mut query = vec![("channel", "ci/named-project/run"), ("project", project)];
        if let Some(environment) = environment {
            query.push(("environment", environment));
        }
        Ok(graph
            .client
            .get(format!("{mount}/grants/explain"))
            .bearer_auth(&tokens[0])
            .query(&query)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    };
    for (project, environment) in [("prj_identityfixture", Some("production")), ("fixture-project", None)] {
        let explained = explain_project(project, environment).await?;
        assert_eq!(explained["level"], "principal");
        assert_eq!(explained["can"], json!(["read", "post"]));
    }
    let preview = explain_project("fixture-project", Some("preview")).await?;
    assert_eq!(preview["can"], json!([]));
    for (token, subject, group, channel) in targets {
        graph.group_membership(group, subject, "OPERATION_DELETE").await?;
        assert_eq!(write(token, channel).await?, StatusCode::FORBIDDEN);
    }
    assert_eq!(write(&tokens[1], "ci/all-apps/run").await?, StatusCode::FORBIDDEN);
    assert_eq!(write(&tokens[2], "ci/named-project/run").await?, StatusCode::FORBIDDEN);
    graph
        .group_membership(&project_group, &subjects[2], "OPERATION_TOUCH")
        .await?;
    assert_eq!(write(&tokens[2], "ci/named-project/run").await?, StatusCode::CREATED);
    let replaced: Value = graph
        .client
        .post(format!("{mount}/grants/{grant}/update"))
        .bearer_auth(&tokens[0])
        .json(&json!({
            "remove":[{"kind":"project","project":"fixture-project"}],
            "add":[{"kind":"project","project":"prj_identityfixture","environments":["production"]}],
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(replaced["grant"]["principals"], named["grant"]["principals"]);
    let revoked: Value = graph
        .client
        .post(format!("{mount}/grants/{grant}/revoke"))
        .bearer_auth(&tokens[0])
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(revoked["revoked"], true);
    assert_eq!(write(&tokens[2], "ci/named-project/run").await?, StatusCode::FORBIDDEN);
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_identity_and_current_graph_control_connect_http_and_nats_access() -> Result<()> {
    let graph = SpiceDb::start().await?;
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?.with_tenant_id(ACCOUNT);
    let (verifier, token) = signed_identity()?;
    let verified = verifier
        .verify(&BearerToken::new(&token), &AudienceAccount::new(ACCOUNT))
        .await?;
    let subject = verified.claims().caller_id.as_str();
    let auth = TenantAuthority::with_verifier(verifier, ACCOUNT, &graph.endpoint, graph.token.clone())?;
    let gateway = Arc::new(Gateway {
        store,
        auth: Arc::new(auth),
    });
    let nats = js.client();
    let _micro = gateway.micro(&nats).await?;
    nats.flush().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = gateway.clone().router();
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let sdk = board_client::connect(&endpoint, Protocol::Connect, Some(&token), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let create = api::MutateBoardRequest {
        board_id: board.clone(),
        action: Some(api::mutate_board_request::Action::CreateName("Access".into())),
        ..Default::default()
    };
    assert_eq!(
        sdk.mutate_board(create.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    graph
        .membership(
            subject,
            &[("OPERATION_TOUCH", "person"), ("OPERATION_TOUCH", "administrator")],
        )
        .await?;
    sdk.mutate_board(create).await?;
    let directory = sdk
        .list_issue_assignees(api::ListIssueAssigneesRequest {
            board_id: board.clone(),
            channel: "work".into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(
        directory
            .assignees
            .iter()
            .any(|person| person.principal_id == subject
                && person.kind.as_known() == Some(api::IssueAssigneeKind::Person))
    );
    let get = api::GetBoardRequest {
        board_id: board.clone(),
        ..Default::default()
    };
    assert_eq!(sdk.get_board(get.clone()).await?.into_owned().name, "Access");
    let rest = graph
        .client
        .get(format!("{endpoint}/v1alpha1/boards/{board}"))
        .bearer_auth(&token)
        .send()
        .await?;
    assert!(rest.status().is_success());
    assert_eq!(rest.json::<Value>().await?["name"], "Access");

    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {token}").as_str());
    headers.insert("Content-Type", "application/json");
    let micro = nats
        .request_with_headers(
            "trogonai.board.v1alpha1.GetBoard",
            headers,
            serde_json::to_vec(&get)?.into(),
        )
        .await?;
    let doc: Value = serde_json::from_slice(&micro.payload).context("NATS get board returned JSON")?;
    assert_eq!(doc["name"], "Access");

    let narrow = |profile: &str, permissions: &[&str], ttl: u32| -> Result<api::NarrowHandleRequest> {
        Ok(serde_json::from_value(
            json!({"boardId":board,"profile":profile,"can":permissions,"ttlSeconds":ttl}),
        )?)
    };
    let child = sdk
        .narrow_handle(narrow("reviewer", &["PERMISSION_READ", "PERMISSION_POST"], 120)?)
        .await?
        .into_owned();
    let scoped = board_client::connect(&endpoint, Protocol::Connect, Some(&child.access_token), None)?;
    assert!(matches!(
        scoped
            .discover_issues(api::DiscoverIssuesRequest::default())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated | ErrorCode::PermissionDenied
    ));
    // The tenant-wide board list is as closed to a one-board credential as issue discovery.
    assert!(
        sdk.list_boards(api::ListBoardsRequest::default())
            .await?
            .into_owned()
            .boards
            .iter()
            .any(|listed| listed.id == board),
        "the full credential lists the board"
    );
    assert!(matches!(
        scoped
            .list_boards(api::ListBoardsRequest::default())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated | ErrorCode::PermissionDenied
    ));
    assert_eq!(scoped.get_board(get.clone()).await?.into_owned().name, "Access");
    let explicit = board_client::connect(
        &endpoint,
        Protocol::Connect,
        Some(&child.access_token),
        Some("reviewer"),
    )?;
    assert!(explicit.get_board(get.clone()).await.is_ok());
    let other_profile = board_client::connect(&endpoint, Protocol::Connect, Some(&child.access_token), Some("writer"))?;
    assert_eq!(
        other_profile.get_board(get.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let other = api::GetBoardRequest {
        board_id: format!("brd_{}", Ulid::generate().to_string().to_lowercase()),
        ..Default::default()
    };
    assert_eq!(
        scoped.get_board(other.clone()).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    let partner = other.board_id;
    sdk.mutate_board(api::MutateBoardRequest {
        board_id: partner.clone(),
        action: Some(api::mutate_board_request::Action::CreateName("Partner".into())),
        ..Default::default()
    })
    .await?;
    for (client, id) in [(&scoped, &board), (&sdk, &partner)] {
        client
            .create_issue(api::CreateIssueRequest {
                board_id: id.clone(),
                title: "Cross-board".into(),
                channel: "dev".into(),
                ..Default::default()
            })
            .await?;
    }
    let link: api::ChangeIssueRelationshipsRequest = serde_json::from_value(
        json!({"boardId":partner,"issueId":"1","setParent":{"parentIssueId":format!("{board}/1")}}),
    )?;
    const INTERNAL_NOTES_ID: &str = "def_00000000000000000000000001";
    let tenant_field: api::SaveTenantIssueDefinitionRequest = serde_json::from_value(
        json!({"id":INTERNAL_NOTES_ID,"definition":{"name":"Internal notes","field":{"visibility":"restricted","text":{}}}}),
    )?;
    sdk.save_tenant_issue_definition(tenant_field.clone()).await?;
    let scoped_definitions = api::ListTenantIssueDefinitionsRequest {
        board_id: Some(board.clone()),
        channel: Some("dev".into()),
        ..Default::default()
    };
    assert_eq!(
        scoped
            .list_tenant_issue_definitions(scoped_definitions)
            .await?
            .into_owned()
            .entries[0]
            .id,
        INTERNAL_NOTES_ID
    );
    assert!(scoped.list_tenant_issue_definitions(Default::default()).await.is_err());
    assert!(scoped.save_tenant_issue_definition(tenant_field).await.is_err());
    assert!(
        scoped
            .list_tenant_issue_definitions(api::ListTenantIssueDefinitionsRequest {
                board_id: Some(partner.clone()),
                channel: Some("dev".into()),
                ..Default::default()
            })
            .await
            .is_err()
    );
    sdk.update_issue(serde_json::from_value(json!({"boardId":board,"issueId":"1","patch":{"tenantFields":{INTERNAL_NOTES_ID:{"text":"visible to tenant members"}}}}))?).await?;
    let with_field = scoped
        .get_issue(api::GetIssueRequest {
            board_id: board.clone(),
            issue_id: "1".into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(with_field.tenant_fields.contains_key(INTERNAL_NOTES_ID));
    sdk.change_issue_relationships(link).await?;
    let read_edges = api::GetIssueRelationshipsRequest {
        board_id: board.clone(),
        issue_id: "1".into(),
        ..Default::default()
    };
    assert_eq!(
        sdk.get_issue_relationships(read_edges.clone())
            .await?
            .into_owned()
            .children
            .len(),
        1
    );
    let hidden = scoped.get_issue_relationships(read_edges).await?.into_owned();
    assert!(hidden.children.is_empty());
    assert_eq!(hidden.progress.as_option().unwrap().total, 0);
    let forbidden: api::ChangeIssueRelationshipsRequest =
        serde_json::from_value(json!({"boardId":board,"issueId":"1","addRelated":{"issueId":format!("{partner}/1")}}))?;
    assert!(scoped.change_issue_relationships(forbidden).await.is_err());
    let elevated = scoped
        .narrow_handle(narrow("reviewer", &["PERMISSION_MANAGE"], 60)?)
        .await;
    assert_eq!(
        elevated.err().context("child requested additional permissions")?.code,
        ErrorCode::PermissionDenied
    );
    let expiring = scoped
        .narrow_handle(narrow("reviewer", &["PERMISSION_READ"], 3)?)
        .await?
        .into_owned();
    let short = board_client::connect(&endpoint, Protocol::Grpc, Some(&expiring.access_token), None)?;
    let owner = gateway
        .store
        .handles
        .resolve(gateway.store.tenant_id(), &expiring.access_token, &board)
        .await?
        .context("newly minted owner available")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    tokio::time::sleep(Duration::from_secs(expiring.expires_at.saturating_sub(now) + 1)).await;
    assert_eq!(
        short.get_board(get.clone()).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    assert!(gateway.auth.recall(&gateway.store, &board, &owner).await?.is_none());

    let waiting = scoped.claim_next(api::ClaimNextRequest {
        board_id: board.clone(),
        channel: "empty".into(),
        lease_ms: 10_000,
        wait_ms: 8_000,
        idempotency_key: Some("revoked-wait".into()),
        ..Default::default()
    });
    let demote = async {
        tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if let Ok(mut stream) = js.get_stream("KV_board-ready-tasks").await
                    && stream.info().await.is_ok_and(|info| info.state.consumer_count > 0)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .context("claim wait installed a live projection watch")?;
        graph
            .membership(
                subject,
                &[("OPERATION_DELETE", "administrator"), ("OPERATION_TOUCH", "viewer")],
            )
            .await
    };
    let (claim, demotion) = tokio::join!(waiting, demote);
    demotion?;
    assert_eq!(
        claim.err().context("revoked claim wait succeeded")?.code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(sdk.get_board(get.clone()).await?.into_owned().name, "Access");
    let channel = api::MutateBoardRequest {
        board_id: board,
        action: Some(api::mutate_board_request::Action::CreateChannel("dev".into())),
        ..Default::default()
    };
    assert_eq!(
        sdk.mutate_board(channel.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        scoped.mutate_board(channel).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert!(scoped.get_board(get.clone()).await.is_ok());
    graph.membership(subject, &[("OPERATION_DELETE", "person")]).await?;
    assert_eq!(
        sdk.get_board(get.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    assert!(scoped.get_board(get.clone()).await.is_err());
    let (_, untrusted) = signed_identity()?;
    let foreign = board_client::connect(&endpoint, Protocol::Grpc, Some(&untrusted), None)?;
    assert_eq!(
        foreign.get_board(get).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_session_resolves_to_the_same_caller_and_graph_checks_as_its_bearer() -> Result<()> {
    let graph = SpiceDb::start().await?;
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?.with_tenant_id(ACCOUNT);
    let (verifier, token) = signed_identity()?;
    let verified = verifier
        .verify(&BearerToken::new(&token), &AudienceAccount::new(ACCOUNT))
        .await?;
    let caller_id = verified.claims().caller_id.as_str().to_owned();
    let sessions = BrowserSessions::open(&js, ISSUER, ACCOUNT).await?;
    let now_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let session = sessions
        .create(&SessionIdentity {
            issuer: ISSUER.into(),
            subject: "board-user".into(),
            caller_id: caller_id.clone(),
            display_name: None,
            expires_at_ms: now_ms + 600_000,
        })
        .await?;
    let auth = TenantAuthority::with_verifier(verifier, ACCOUNT, &graph.endpoint, graph.token.clone())?
        .with_browser_sessions(sessions);
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());

    let bearer = auth.caller(&store, &board, &token, None).await.unwrap_err();
    let cookie = auth.session_caller(&store, &board, &session, None).await.unwrap_err();
    assert_eq!(bearer.code, ErrorCode::PermissionDenied);
    assert_eq!(cookie.code, bearer.code);

    graph
        .membership(
            &caller_id,
            &[("OPERATION_TOUCH", "person"), ("OPERATION_TOUCH", "administrator")],
        )
        .await?;
    let bearer = auth.caller(&store, &board, &token, None).await?;
    let cookie = auth.session_caller(&store, &board, &session, None).await?;
    assert_eq!(
        format!("{:?}", bearer.access.principal),
        format!("{:?}", cookie.access.principal)
    );
    assert!(format!("{:?}", cookie.access.principal).contains(&caller_id));
    assert_eq!(bearer.access.groups, cookie.access.groups);
    assert_eq!(
        format!("{:?}", bearer.access.role_cap),
        format!("{:?}", cookie.access.role_cap)
    );
    assert_eq!(
        format!("{:?}", bearer.access.delegated_cap),
        format!("{:?}", cookie.access.delegated_cap)
    );
    assert_eq!(bearer.can_create_board, cookie.can_create_board);
    assert!(cookie.can_create_board);

    graph
        .membership(
            &caller_id,
            &[("OPERATION_DELETE", "person"), ("OPERATION_DELETE", "administrator")],
        )
        .await?;
    let bearer = auth.caller(&store, &board, &token, None).await.unwrap_err();
    let cookie = auth.session_caller(&store, &board, &session, None).await.unwrap_err();
    assert_eq!(bearer.code, ErrorCode::PermissionDenied);
    assert_eq!(cookie.code, bearer.code);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tenant_authority_rejects_a_store_with_a_different_parent() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?.with_tenant_id("tenant-a");
    let (verifier, token) = signed_identity()?;
    let authority = TenantAuthority::with_verifier(verifier, "tenant-b", "http://127.0.0.1:1", "unused".into())?;

    let error = authority
        .caller(&store, "brd_parentcheck", &token, None)
        .await
        .expect_err("a store outside the authority parent must be denied");
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    Ok(())
}
