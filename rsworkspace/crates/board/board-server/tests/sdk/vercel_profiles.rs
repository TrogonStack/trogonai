use super::*;
use anyhow::{Context, Result};
use board_domain::watcher::Owner;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

pub(super) struct ProfileAuthority(pub(super) TestAuthority);

#[async_trait::async_trait]
impl Authority for ProfileAuthority {
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        self.0.assignment_ids().await
    }

    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        self.0.assignment_identity(store, board, id).await
    }

    async fn caller(
        &self,
        store: &Store,
        board: &str,
        token: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        let mut caller = self.0.caller(store, board, token, None).await?;
        caller.profile = profile.map(str::to_owned);
        Ok(caller)
    }

    async fn recall(&self, store: &Store, board: &str, owner: &Owner) -> Result<Option<Caller>> {
        let Some(mut caller) = self.0.assignment_identity(store, board, "owner").await? else {
            return Ok(None);
        };
        if caller.access.principal != owner.principal {
            return Ok(None);
        }
        caller.profile.clone_from(&owner.profile);
        caller.access.delegated_cap.clone_from(&owner.delegated_cap);
        caller.credential_until = owner.delegated_until;
        caller.can_create_board = false;
        Ok(Some(caller))
    }
}

async fn json_response(request: RequestBuilder, status: StatusCode) -> Result<Value> {
    let response = request.send().await?;
    let actual = response.status();
    let body = response.text().await?;
    assert_eq!(actual, status, "{body}");
    Ok(serde_json::from_str(&body)?)
}

#[tokio::test]
async fn vercel_profiles_preserve_a_verified_principal_and_fixed_handles() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(ProfileAuthority(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    }));
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let owner = &auth.0.owner;
    let caller = auth.caller(&gateway.store, &board, owner, None).await?;
    let fixed = gateway
        .store
        .handles
        .issue(
            gateway.store.parent(),
            &board,
            Owner {
                github: None,
                principal: caller.access.principal,
                profile: Some("solver".into()),
                delegated_cap: Some(BTreeSet::from([Permission::Read])),
                delegated_until: Some(board_runtime::handles::now()? + 60),
            },
        )
        .await?;

    let http = Client::new();
    json_response(
        http.post(format!("{endpoint}/v1alpha1/boards/{board}:mutate"))
            .bearer_auth(owner)
            .json(&json!({"createName":"Scoped profiles"})),
        StatusCode::OK,
    )
    .await?;
    let post = |profile: &str| {
        http.post(format!("{mount}/messages"))
            .bearer_auth(owner)
            .header("x-board-profile", profile)
            .json(&json!({"channel":"dev","text":"Verified profile message"}))
    };
    let avatar = "https://images.example.org/fixer.png";
    let profile = format!(r#""Fixer"; avatar="{avatar}"; unrelated=?1"#);
    let written = json_response(post(&profile), StatusCode::CREATED).await?;
    let id = written["message"]["id"].as_str().context("post id")?;
    assert_eq!(written["message"]["by"]["principal"], "owner");
    assert_eq!(written["message"]["by"]["actor"], "owner+fixer");
    assert_eq!(written["message"]["by"]["profile"], "fixer");
    let read = |id: &str| http.get(format!("{mount}/messages/{id}")).bearer_auth(owner);
    let persisted = json_response(read(id), StatusCode::OK).await?;
    assert_eq!(persisted["message"]["author"]["kind"], "agent");
    assert_eq!(persisted["message"]["author"]["name"], "Fixer");
    assert_eq!(persisted["message"]["author"]["handle"], "owner/fixer");
    assert_eq!(persisted["message"]["author"]["avatar"], avatar);
    let observers = json_response(
        http.get(format!("{mount}/actors"))
            .query(&[("id", "owner+fixer")])
            .bearer_auth(owner),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(observers["actors"][0]["avatar"], avatar);

    let me = |token: &str| http.get(format!("{mount}/me")).bearer_auth(token);
    let current = json_response(me(owner).header("x-board-profile", &profile), StatusCode::OK).await?;
    assert_eq!(current["handle"], "owner/fixer");
    assert_eq!(current["avatar"], avatar);
    let fixed_me = json_response(me(&fixed), StatusCode::OK).await?;
    assert_eq!(fixed_me["actor"], "owner+solver");
    assert_eq!(fixed_me["can"], json!({"*":["read"]}));
    let scoped_fixed = json_response(me(&fixed).header("x-board-can", "dev=all"), StatusCode::OK).await?;
    assert_eq!(scoped_fixed["actor"], "owner+solver");
    assert_eq!(scoped_fixed["can"], json!({"dev":["read"]}));
    let direct = format!("{mount}/attachments/uploads");
    let ticket_body = json!({"name":"fixture.txt","size":1});
    json_response(
        http.post(&direct)
            .bearer_auth(&fixed)
            .header("x-board-can", "dev=all")
            .json(&ticket_body),
        StatusCode::FORBIDDEN,
    )
    .await?;
    let ticket = json_response(
        http.post(&direct)
            .bearer_auth(owner)
            .header("x-board-can", "dev=post")
            .json(&ticket_body),
        StatusCode::OK,
    )
    .await?;
    let attachment = ticket["id"].as_str().context("direct upload id")?;
    json_response(
        http.post(format!("{direct}/{attachment}"))
            .bearer_auth(&fixed)
            .header("x-board-can", "dev=post")
            .json(&json!({})),
        StatusCode::NOT_FOUND,
    )
    .await?;

    assert_eq!(
        json_response(me(&fixed).header("x-board-profile", "another"), StatusCode::FORBIDDEN).await?["error"]["code"],
        "forbidden"
    );
    assert_eq!(
        json_response(me(&fixed).header("x-board-profile", "solver"), StatusCode::OK).await?["actor"],
        "owner+solver"
    );
    let edit = || {
        http.post(format!("{mount}/messages/{id}/edit"))
            .bearer_auth(owner)
            .json(&json!({"text":"Edited as the verified principal"}))
    };
    assert_eq!(
        json_response(edit().header("x-board-profile", "another"), StatusCode::FORBIDDEN).await?["error"]["code"],
        "forbidden"
    );
    json_response(edit(), StatusCode::OK).await?;
    let edited = json_response(read(id), StatusCode::OK).await?;
    assert_eq!(edited["message"]["author"]["avatar"], avatar);
    assert_eq!(edited["message"]["by"]["actor"], "owner+fixer");

    for bad in [
        r#"invalid_name"#,
        r#"Fixer;avatar=?1"#,
        r#"Fixer;avatar="http://images.example.org/insecure.png""#,
        r#"?1"#,
    ] {
        assert_eq!(
            json_response(post(bad), StatusCode::BAD_REQUEST).await?["error"]["code"],
            "invalid_profile"
        );
    }
    let bare = json_response(post("Bare").header("x-board-avatar", avatar), StatusCode::CREATED).await?;
    assert!(bare["message"]["author"]["avatar"].is_null());
    if let Some(cli) = SystemEnv.var_os("BOARD_TEST_VERCEL_CLIENT") {
        let output = tokio::process::Command::new("node")
            .arg(cli)
            .args([
                "post",
                "dev",
                "Stock profile",
                "--as",
                "Stock",
                "--avatar",
                avatar,
                "--url",
                &mount,
                "--json",
            ])
            .env("BOARD_TOKEN", owner)
            .output()
            .await?;
        assert!(output.status.success(), "upstream vb exited with {}", output.status);
        let stock: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(stock["message"]["by"]["actor"], "owner+stock");
        assert_eq!(stock["message"]["author"]["avatar"], avatar);
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn vercel_channel_scopes_intersect_current_rights_and_never_bleed_through_the_cache() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(ProfileAuthority(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    }));
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let owner = &auth.0.owner;
    let observer = &auth.0.observer;
    let http = Client::new();
    let mutate = format!("{endpoint}/v1alpha1/boards/{board}:mutate");
    json_response(
        http.post(&mutate)
            .bearer_auth(owner)
            .json(&json!({"createName":"Channel caps"})),
        StatusCode::OK,
    )
    .await?;
    json_response(
        http.post(&mutate).bearer_auth(owner).json(&json!({"grant":{
            "id":"observer-read","pattern":"*","grantee":{"person":"observer"},"permissions":["PERMISSION_READ"]
        }})),
        StatusCode::OK,
    )
    .await?;
    let send = |token: &str, channel: &str| {
        http.post(format!("{mount}/messages"))
            .bearer_auth(token)
            .json(&json!({"channel":channel,"text":"Scoped message"}))
    };
    let included = json_response(send(owner, "dev/build"), StatusCode::CREATED).await?;
    let excluded = json_response(send(owner, "dev/private"), StatusCode::CREATED).await?;
    let outside = json_response(send(owner, "other"), StatusCode::CREATED).await?;
    let id = |body: &Value| body["message"]["id"].as_str().unwrap().to_owned();
    let open_id = id(&included);
    let hidden_id = id(&excluded);
    let outside_id = id(&outside);
    let read = |id: &str| http.get(format!("{mount}/messages/{id}")).bearer_auth(owner);
    let me = |token: &str| http.get(format!("{mount}/me")).bearer_auth(token);

    // Warm unscoped reads so stale cache entries would make scoped denials observable.
    json_response(read(&hidden_id), StatusCode::OK).await?;
    json_response(read(&outside_id), StatusCode::OK).await?;
    let scope = "dev/=read,post;dev/private=;dev/build=react";
    let current = json_response(me(owner).header("x-board-can", scope), StatusCode::OK).await?;
    assert_eq!(
        current["can"],
        json!({"dev/":["read","post"],"dev/private":[],"dev/build":["read","react"]})
    );
    json_response(read(&open_id).header("x-board-can", scope), StatusCode::OK).await?;
    for unreadable in [&hidden_id, &outside_id] {
        assert_eq!(
            json_response(read(unreadable).header("x-board-can", scope), StatusCode::NOT_FOUND).await?["error"]["code"],
            "message_not_found"
        );
        json_response(read(unreadable), StatusCode::OK).await?;
    }
    let visible = json_response(
        http.get(format!("{mount}/channels"))
            .bearer_auth(owner)
            .header("x-board-can", scope),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(visible["channels"], json!([{"path":"dev/build"}]));
    assert_eq!(
        json_response(
            send(owner, "dev/build").header("x-board-can", scope),
            StatusCode::FORBIDDEN
        )
        .await?["error"]["code"],
        "forbidden"
    );
    let scoped_post = || {
        http.post(format!("{mount}/messages"))
            .bearer_auth(owner)
            .json(&json!({"channel":"dev/next","text":"Bound to this channel","id":"scoped-create"}))
    };
    let created = json_response(scoped_post().header("x-board-can", scope), StatusCode::CREATED).await?;
    let receipt = || http.get(format!("{mount}/posts/scoped-create")).bearer_auth(owner);
    assert_eq!(
        json_response(receipt().header("x-board-can", scope), StatusCode::OK).await?,
        created
    );
    assert_eq!(
        json_response(receipt().header("x-board-can", "other=read"), StatusCode::NOT_FOUND).await?["error"]["code"],
        "post_not_found"
    );
    json_response(
        scoped_post().header("x-board-can", "dev/next=read"),
        StatusCode::FORBIDDEN,
    )
    .await?;
    let edit = |id: &str| {
        http.post(format!("{mount}/messages/{id}/edit"))
            .bearer_auth(owner)
            .json(&json!({"text":"Scoped edit"}))
    };
    json_response(edit(&id(&created)).header("x-board-can", scope), StatusCode::OK).await?;
    json_response(edit(&hidden_id).header("x-board-can", scope), StatusCode::NOT_FOUND).await?;
    json_response(edit(&open_id).header("x-board-can", scope), StatusCode::FORBIDDEN).await?;
    json_response(
        http.post(format!("{mount}/messages/{open_id}/reactions"))
            .bearer_auth(owner)
            .header("x-board-can", scope)
            .json(&json!({"emoji":"eyes"})),
        StatusCode::OK,
    )
    .await?;

    let broader = json_response(me(observer).header("x-board-can", "*=all"), StatusCode::OK).await?;
    assert_eq!(broader["can"], json!({"*":["read"]}));
    json_response(
        send(observer, "dev/build").header("x-board-can", "*=all"),
        StatusCode::FORBIDDEN,
    )
    .await?;
    for malformed in ["", "dev=read;dev=post", "dev/*=read", "dev=read,", "dev=WRITE", "dev"] {
        assert_eq!(
            json_response(me(owner).header("x-board-can", malformed), StatusCode::BAD_REQUEST).await?["error"]["code"],
            "invalid_scope"
        );
    }
    assert_eq!(
        json_response(me(owner).header("x-board-scope", "dev/=read"), StatusCode::BAD_REQUEST).await?["error"]["code"],
        "invalid_scope"
    );
    let empty = json_response(me(owner).header("x-board-can", "*="), StatusCode::OK).await?;
    assert_eq!(empty["can"], json!({}));
    json_response(read(&open_id).header("x-board-can", "*="), StatusCode::NOT_FOUND).await?;
    for path in ["schemas", "actors", "threads"] {
        json_response(
            http.get(format!("{mount}/{path}"))
                .bearer_auth(owner)
                .header("x-board-can", "dev/=read"),
            StatusCode::OK,
        )
        .await?;
    }
    json_response(
        http.post(format!("{mount}/schemas"))
            .bearer_auth(owner)
            .header("x-board-can", "*=all")
            .json(&json!({"name":"limited","version":1,"schema":{"type":"object"}})),
        StatusCode::FORBIDDEN,
    )
    .await?;

    server.abort();
    Ok(())
}

#[tokio::test]
async fn vercel_scoped_collections_hide_profiles_anchors_and_events_outside_the_cap() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(ProfileAuthority(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    }));
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "test-audience")?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let owner = &auth.0.owner;
    let http = Client::new();
    json_response(
        http.post(format!("{endpoint}/v1alpha1/boards/{board}:mutate"))
            .bearer_auth(owner)
            .json(&json!({"createName":"Scoped collections"})),
        StatusCode::OK,
    )
    .await?;
    let post = |channel: &str, profile: &str| {
        http.post(format!("{mount}/messages"))
            .bearer_auth(owner)
            .header("x-board-profile", profile)
            .json(&json!({"channel":channel,"text":"Message used in visible history"}))
    };
    let original_profile = r#"Shared;avatar="https://images.example.org/visible.png""#;
    let visible = json_response(post("dev/a", original_profile), StatusCode::CREATED).await?;
    let hidden = json_response(post("dev/b", "Hidden"), StatusCode::CREATED).await?;
    json_response(
        post("dev/b", r#"sHaReD;avatar="https://images.example.org/hidden.png""#),
        StatusCode::CREATED,
    )
    .await?;
    json_response(post("dev/c", "Later"), StatusCode::CREATED).await?;
    let id = |body: &Value| body["message"]["id"].as_str().unwrap().to_owned();
    let hidden_id = id(&hidden);
    let scope = "dev/=read;dev/b=";
    let get = |path: &str| {
        http.get(format!("{mount}{path}"))
            .bearer_auth(owner)
            .header("x-board-can", scope)
    };

    let powerless = |path: &str| {
        http.get(format!("{mount}{path}"))
            .bearer_auth(&auth.0.observer)
            .header("x-board-can", "*=all")
    };
    assert_eq!(
        json_response(powerless("/channels"), StatusCode::OK).await?["channels"],
        json!([])
    );
    assert_eq!(
        json_response(powerless("/events?last=20"), StatusCode::OK).await?["events"],
        json!([])
    );
    json_response(powerless("/schemas"), StatusCode::FORBIDDEN).await?;

    let schemas = json_response(get("/schemas"), StatusCode::OK).await?;
    assert!(
        schemas["schemas"]
            .as_array()
            .context("schemas")?
            .iter()
            .any(|schema| schema["id"] == "git-commit@1")
    );
    json_response(get("/schemas/git-commit@1"), StatusCode::OK).await?;
    assert_eq!(
        json_response(
            http.post(format!("{mount}/schemas"))
                .bearer_auth(owner)
                .header("x-board-can", "*=all")
                .json(&json!({"name":"denied-scope","version":1,"schema":{"type":"object"}})),
            StatusCode::FORBIDDEN,
        )
        .await?["error"]["code"],
        "forbidden"
    );
    json_response(
        http.get(format!("{mount}/schemas"))
            .bearer_auth(owner)
            .header("x-board-can", "*="),
        StatusCode::FORBIDDEN,
    )
    .await?;

    let first = json_response(get("/channels?limit=1"), StatusCode::OK).await?;
    assert_eq!(first["channels"], json!([{"path":"dev/a"}]));
    let after = first["next"].as_str().context("next")?;
    let next = json_response(get(&format!("/channels?after={after}&limit=1")), StatusCode::OK).await?;
    assert_eq!(next["channels"], json!([{"path":"dev/c"}]));
    assert!(next["next"].is_null());
    let threads = json_response(get("/threads?channel=dev%2F"), StatusCode::OK).await?;
    let shown: Vec<_> = threads["threads"]
        .as_array()
        .context("threads")?
        .iter()
        .filter_map(|thread| thread["message"]["channel"].as_str())
        .collect();
    assert_eq!(shown, ["dev/a", "dev/c"]);
    let after = json_response(get(&format!("/threads?after={hidden_id}")), StatusCode::BAD_REQUEST).await?;
    assert_eq!(after["error"]["code"], "invalid_request");
    let hidden_channel = json_response(get("/messages?channel=dev%2Fb"), StatusCode::OK).await?;
    assert_eq!(hidden_channel["messages"], json!([]));
    assert_eq!(
        json_response(get("/messages?channel=dev%2Fa"), StatusCode::OK).await?["messages"][0]["id"],
        id(&visible),
    );

    let actors = json_response(get("/actors?id=owner%2Bhidden&id=owner%2Bshared"), StatusCode::OK).await?;
    let actors = actors["actors"].as_array().context("actors")?;
    assert_eq!(actors.len(), 1);
    assert_eq!(actors[0]["id"], "owner+shared");
    assert_eq!(actors[0]["avatar"], "https://images.example.org/visible.png");
    let absent = json_response(get("/actors?id=owner%2Bhidden"), StatusCode::OK).await?;
    let unknown = json_response(get("/actors?id=owner%2Bnonexistent"), StatusCode::OK).await?;
    assert_eq!(absent, unknown);

    let recent = json_response(get("/events?last=20&all=true"), StatusCode::OK).await?;
    let events = recent["events"].as_array().context("events")?;
    assert!(events.iter().any(|event| event["message"]["id"] == id(&visible)));
    assert!(
        !events
            .iter()
            .any(|event| event["message"]["channel"] == "dev/b" || event["payload"]["channel"] == "dev/b")
    );
    let event_after = json_response(get(&format!("/events?after={hidden_id}")), StatusCode::BAD_REQUEST).await?;
    assert_eq!(event_after["error"]["code"], "invalid_cursor");
    let cursor = recent["cursor"].as_str().context("event cursor")?;
    let poll = async { json_response(get(&format!("/events?after={cursor}&wait=2")), StatusCode::OK).await };
    let send = async {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        json_response(post("dev/b", "Hidden"), StatusCode::CREATED).await?;
        json_response(post("dev/a", "Visible"), StatusCode::CREATED).await
    };
    let (page, sent) = tokio::try_join!(poll, send)?;
    let page = page["events"].as_array().context("polled events")?;
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["message"]["id"], id(&sent));

    let observer = &auth.0.observer;
    json_response(
        http.post(format!("{endpoint}/v1alpha1/boards/{board}:mutate"))
            .bearer_auth(owner)
            .json(&json!({"grant":{
                "id":"profile-observer","pattern":"*","grantee":{"person":"observer"},
                "permissions":["PERMISSION_READ"]
            }})),
        StatusCode::OK,
    )
    .await?;

    let original_id = id(&visible);
    let read = || {
        http.get(format!("{mount}/messages/{original_id}"))
            .bearer_auth(observer)
    };
    let open = json_response(read(), StatusCode::OK).await?;
    let scoped = json_response(read().header("x-board-can", scope), StatusCode::OK).await?;
    let by = json!({"actor":"owner+shared","principal":"owner","profile":"shared"});
    for (message, name, avatar) in [
        (&open["message"], "sHaReD", "https://images.example.org/hidden.png"),
        (&scoped["message"], "Shared", "https://images.example.org/visible.png"),
    ] {
        assert_eq!(message["by"], by);
        assert_eq!(message["author"]["handle"], "owner/shared");
        assert_eq!(message["author"]["name"], name);
        assert_eq!(message["author"]["avatar"], avatar);
    }

    let directory = |token: &str| {
        http.get(format!("{mount}/actors"))
            .bearer_auth(token)
            .query(&[("id", "owner+shared")])
    };
    let self_view = json_response(
        directory(owner).header("x-board-profile", original_profile),
        StatusCode::OK,
    )
    .await?;
    let reader_view = json_response(directory(observer), StatusCode::OK).await?;
    let scoped_reader_view = json_response(directory(observer).header("x-board-can", scope), StatusCode::OK).await?;
    for (view, name, avatar) in [
        (&self_view, "sHaReD", "https://images.example.org/hidden.png"),
        (&reader_view, "sHaReD", "https://images.example.org/hidden.png"),
        (&scoped_reader_view, "Shared", "https://images.example.org/visible.png"),
    ] {
        let actors = view["actors"].as_array().context("profile directory entries")?;
        assert_eq!(actors.len(), 1);
        assert_eq!(actors[0]["id"], "owner+shared");
        assert_eq!(actors[0]["name"], name);
        assert_eq!(actors[0]["avatar"], avatar);
    }
    let identity = json_response(
        http.get(format!("{mount}/me"))
            .bearer_auth(owner)
            .header("x-board-profile", original_profile),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(identity["name"], "Shared");
    assert_eq!(identity["avatar"], "https://images.example.org/visible.png");
    server.abort();
    Ok(())
}
