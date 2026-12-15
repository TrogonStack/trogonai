use super::*;
use board_domain::{
    board::{BoardAction, ChannelPattern, Grant, Grantee},
    thread::{Content, ThreadAction},
};
use trogon_std::env::{ReadEnv, SystemEnv};

#[tokio::test]
async fn vercel_discovery_and_thread_read_use_current_board_authority() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd-{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Coordination".into())),
            ..Default::default()
        })
        .await?;
    let root = native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            action: Some(
                api::Post {
                    channel: "dev/check".into(),
                    content: buffa::MessageField::some(api::Content {
                        markdown: "Review coordination".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?
        .into_owned();
    let reply = native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            thread_id: root.thread_id.clone(),
            action: Some(
                api::Reply {
                    content: buffa::MessageField::some(api::Content {
                        markdown: "Ready to review".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?
        .into_owned();

    let http = reqwest::Client::new();
    let discovery: serde_json::Value = http
        .get(format!("{mount}/"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(discovery["url"], mount);
    assert_eq!(discovery["audience"], "test-audience");
    assert_eq!(discovery["sync"], serde_json::json!([]));
    assert!(discovery["version"].as_str().is_some());
    assert!(discovery["project_id"].is_null());

    let identity_url = format!("{mount}/me");
    let identity: serde_json::Value = http
        .get(&identity_url)
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(identity["actor"], "owner");
    assert_eq!(identity["principal"], "owner");
    assert_eq!(identity["kind"], "person");
    assert_eq!(identity["handle"], "owner");
    assert_eq!(
        identity["can"]["*"],
        serde_json::json!(["read", "post", "label", "manage", "react"])
    );
    let observer: serde_json::Value = http
        .get(&identity_url)
        .bearer_auth(&auth.observer)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(observer["can"], serde_json::json!({}));
    assert_eq!(http.get(&identity_url).send().await?.status().as_u16(), 401);
    if let Some(from_cli) = stock_cli(&mount, &auth.owner, &["whoami"]).await? {
        assert_eq!(from_cli["actor"], identity["actor"]);
        assert_eq!(from_cli["can"], identity["can"]);
        assert_eq!(from_cli["board"], mount);
    }

    let reply_url = format!("{mount}/messages/{}", reply.message_id);
    let view: serde_json::Value = http
        .get(&reply_url)
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(view["message"]["id"], root.message_id);
    assert_eq!(view["message"]["text"], "Review coordination");
    assert_eq!(view["message"]["by"]["actor"], "owner");
    assert!(view["message"]["re"].is_null());
    assert!(view["message"]["createdAt"].as_str().unwrap().contains('T'));
    assert_eq!(view["replies"][0]["id"], reply.message_id);
    assert_eq!(view["replies"][0]["re"], root.message_id);
    assert_eq!(view["replies"][0]["text"], "Ready to review");
    assert!(view["cursor"].as_str().is_some_and(|cursor| !cursor.is_empty()));

    let target = format!("#{}", reply.message_id);
    if let Some(from_cli) = stock_cli(&mount, &auth.owner, &["read", &target]).await? {
        assert_eq!(from_cli, view);
    }

    let page: serde_json::Value = http
        .get(format!("{reply_url}?after={}&limit=1", root.message_id))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["replies"], view["replies"]);

    for (credential, status, code) in [
        (None, 401, "unauthorized"),
        (Some(auth.observer.as_str()), 404, "message_not_found"),
    ] {
        let request = http.get(&reply_url);
        let request = match credential {
            Some(credential) => request.bearer_auth(credential),
            None => request,
        };
        let response = request.send().await?;
        assert_eq!(response.status().as_u16(), status);
        let error: serde_json::Value = response.json().await?;
        assert_eq!(error["error"]["code"], code);
    }
    let refused = http
        .get(&reply_url)
        .header("x-board-can", "dev/check=post")
        .bearer_auth(&auth.owner)
        .send()
        .await?;
    assert_eq!(refused.status().as_u16(), 404);
    for query in ["?limit=0", "?limit=501", "?after=other-thread", "?unrecognized=1"] {
        let response = http
            .get(format!("{reply_url}{query}"))
            .bearer_auth(&auth.owner)
            .send()
            .await?;
        assert_eq!(response.status().as_u16(), 400);
        let error: serde_json::Value = response.json().await?;
        assert_eq!(error["error"]["code"], "invalid_request");
    }

    native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            thread_id: root.thread_id.clone(),
            action: Some(
                api::Edit {
                    message_id: reply.message_id.clone(),
                    content: buffa::MessageField::some(api::Content {
                        markdown: "Review done".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?;
    let edited: serde_json::Value = http
        .get(&reply_url)
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(edited["replies"][0]["text"], "Review done");
    assert_eq!(edited["replies"][0]["createdAt"], view["replies"][0]["createdAt"]);
    assert!(edited["replies"][0]["editedAt"].as_str().is_some());
    assert!(edited["replies"][0]["revision"].as_u64() > view["replies"][0]["revision"].as_u64());

    native
        .write_message(api::WriteMessageRequest {
            board_id: board.clone(),
            thread_id: root.thread_id.clone(),
            action: Some(
                api::Delete {
                    message_id: reply.message_id.clone(),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?;
    let deleted: serde_json::Value = http
        .get(&reply_url)
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(deleted["replies"][0]["deleted"], true);
    assert_eq!(deleted["replies"][0]["text"], "");
    assert_eq!(deleted["replies"][0]["labels"], serde_json::json!({}));
    assert!(deleted["replies"][0]["revision"].as_u64() > edited["replies"][0]["revision"].as_u64());
    let owner = auth.caller(&gateway.store, &board, &auth.owner, None).await?;
    let machine = auth
        .caller(&gateway.store, &board, &auth.machine_credential(), None)
        .await?;
    gateway
        .store
        .mutate_board(
            &board,
            &owner,
            BoardAction::Grant(Grant {
                id: "fixture-machine".into(),
                pattern: ChannelPattern::Everywhere,
                grantee: Grantee::Individual(machine.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
        )
        .await?;
    let mut agent = owner.clone();
    agent.profile = Some("reviewer".into());
    for actor in [&machine, &agent] {
        let thread = format!("thr-{}", Ulid::generate().to_string().to_ascii_lowercase());
        gateway
            .store
            .write_message(
                &board,
                actor,
                &thread,
                None,
                ThreadAction::Post {
                    channel: "dev/actors".into(),
                    content: Content {
                        markdown: "Seen in an authorized channel".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                },
            )
            .await?;
    }
    let actor_url = format!("{mount}/actors");
    let listed: serde_json::Value = http
        .get(&actor_url)
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let actors = listed["actors"].as_array().unwrap();
    let find = |id: &str| actors.iter().find(|actor| actor["id"] == id).unwrap();
    assert_eq!(find("owner")["kind"], "person");
    assert_eq!(find("machine")["kind"], "deployment");
    assert_eq!(find("owner+reviewer")["kind"], "agent");
    assert_eq!(find("owner+reviewer")["name"], "reviewer");
    assert_eq!(find("owner+reviewer")["via"]["name"], "owner");
    let selected: serde_json::Value = http
        .get(format!("{actor_url}?id=owner%2Breviewer&id=unknown"))
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(selected["actors"], serde_json::json!([find("owner+reviewer")]));
    let hidden: serde_json::Value = http
        .get(&actor_url)
        .bearer_auth(&auth.observer)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(hidden["actors"].as_array().unwrap().len(), 1);
    assert_eq!(hidden["actors"][0]["id"], "observer");
    if let Some(from_cli) = stock_cli(&mount, &auth.owner, &["actors"]).await? {
        assert_eq!(from_cli["actors"], listed["actors"]);
    }
    server.abort();
    Ok(())
}

pub(super) async fn stock_cli(
    endpoint: &str,
    token: &str,
    arguments: &[&str],
) -> anyhow::Result<Option<serde_json::Value>> {
    let Some(client_path) = SystemEnv.var_os("BOARD_TEST_VERCEL_CLIENT") else {
        return Ok(None);
    };
    let endpoint = endpoint.to_owned();
    let token = token.to_owned();
    let arguments: Vec<_> = arguments.iter().map(|arg| (*arg).to_owned()).collect();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg(client_path)
            .args(arguments)
            .args(["--url", &endpoint, "--json"])
            .env("BOARD_TOKEN", token)
            .output()
    })
    .await??;
    anyhow::ensure!(output.status.success(), "upstream vb failed with {}", output.status);
    Ok(Some(serde_json::from_slice(&output.stdout)?))
}
