use super::{api, vercel_schemas_tests::Fixture};
use anyhow::Result;
use api::grantee::Target;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

async fn response(request: RequestBuilder, status: StatusCode) -> Result<Value> {
    let got = request.send().await?;
    let actual = got.status();
    let body = got.text().await?;
    assert_eq!(actual, status, "{body}");
    Ok(serde_json::from_str(&body)?)
}

#[tokio::test]
async fn vercel_grant_recipient_limit_counts_projects_before_environment_expansion() -> Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let post = |path: &str, value| {
        http.post(format!("{grants}{path}"))
            .bearer_auth(&fixture.auth.owner)
            .json(&value)
    };
    let person = |index| json!({"kind":"user","userId":format!("grant-limit-person-{index}")});
    let project = |environments| {
        json!({
            "kind":"project","project":"prj_boardconformance","environments":environments,
        })
    };
    let mut principals: Vec<_> = (0..31).map(person).collect();
    principals.push(project(json!(["preview", "production"])));
    let grant = response(
        post("", json!({"principals":principals,"can":{"ci/":["read"]}})),
        StatusCode::CREATED,
    )
    .await?;
    let recipients = grant["grant"]["principals"].as_array().unwrap();
    assert_eq!(recipients.len(), 32);
    assert_eq!(recipients[31]["environments"], json!(["production", "preview"]));

    let id = grant["grant"]["id"].as_str().unwrap();
    let update = format!("/{id}/update");
    let denied = response(post(&update, json!({"add":[person(31)]})), StatusCode::BAD_REQUEST).await?;
    assert_eq!(denied["error"]["code"], "invalid_grant");
    let duplicate = response(
        post(&update, json!({"add":[project(json!(["preview"]))]})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(duplicate["grant"]["principals"], json!(recipients));
    let changed = response(
        post(&update, json!({"remove":[person(30)],"add":[person(31)]})),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(changed["grant"]["principals"].as_array().unwrap().len(), 32);
    assert_eq!(changed["grant"]["principals"][31]["userId"], "grant-limit-person-31");

    let too_many_environments = project(json!(vec!["preview"; 17]));
    for request in [
        post("", json!({"principals":[too_many_environments],"can":{"ci/":["read"]}})),
        post(&update, json!({"remove":[too_many_environments]})),
    ] {
        let denied = response(request, StatusCode::BAD_REQUEST).await?;
        assert_eq!(denied["error"]["code"], "invalid_grant");
    }
    Ok(())
}

#[tokio::test]
async fn vercel_project_grants_apply_only_to_verified_environments() -> Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let messages = format!("{}/messages", fixture.mount);
    let principal =
        |environment| json!({"kind":"project","project":"prj_boardconformance","environments":[environment]});
    let owner = &fixture.auth.owner;
    let write = |token: &str| {
        http.post(&messages)
            .bearer_auth(token)
            .json(&json!({"channel":"dev/release","text":"Build"}))
    };
    let preview = fixture.auth.project_credential("preview");
    let production = fixture.auth.project_credential("production");
    response(
        http.post(&grants)
            .bearer_auth(owner)
            .json(&json!({"principals":[{"kind":"user","userId":"owner"}],"can":{"dev/release":"all"}})),
        StatusCode::CREATED,
    )
    .await?;
    let grant = response(
        http.post(&grants)
            .bearer_auth(owner)
            .json(&json!({"principals":[principal("preview")],"can":{"dev/release":["read","post"]}})),
        StatusCode::CREATED,
    )
    .await?;
    let id = grant["grant"]["id"].as_str().unwrap();
    assert_eq!(grant["grant"]["principals"][0]["environments"], json!(["preview"]));
    response(write(&preview), StatusCode::CREATED).await?;
    response(write(&production), StatusCode::FORBIDDEN).await?;
    let update = format!("{grants}/{id}/update");
    let both = response(
        http.post(&update)
            .bearer_auth(owner)
            .json(&json!({"add":[principal("production")]})),
        StatusCode::OK,
    )
    .await?;
    let recipients = both["grant"]["principals"].as_array().unwrap();
    assert_eq!(recipients.len(), 1);
    assert_eq!(recipients[0]["projectId"], "prj_boardconformance");
    assert_eq!(recipients[0]["environments"], json!(["production", "preview"]));
    response(write(&production), StatusCode::CREATED).await?;
    response(
        http.post(&update).bearer_auth(owner).json(&json!({
            "remove":[{"kind":"project","project":"prj_boardconformance"}],
            "add":[principal("production")],
        })),
        StatusCode::OK,
    )
    .await?;
    let explain = |token: &str, environment| {
        http.get(format!("{grants}/explain")).bearer_auth(token).query(&[
            ("channel", "dev/release"),
            ("project", "prj_boardconformance"),
            ("environment", environment),
        ])
    };
    let production_access = response(explain(owner, "production"), StatusCode::OK).await?;
    assert_eq!(production_access["can"], json!(["read", "post"]));
    assert_eq!(production_access["level"], "principal");
    assert_eq!(production_access["grants"][0]["id"], id);
    let preview_access = response(explain(owner, "preview"), StatusCode::OK).await?;
    assert_eq!(preview_access["can"], json!([]));
    response(explain(&production, "preview"), StatusCode::FORBIDDEN).await?;
    response(write(&preview), StatusCode::FORBIDDEN).await?;
    let denied = response(
        http.post(&update)
            .bearer_auth(owner)
            .json(&json!({"add":[principal("development")]})),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    assert_eq!(denied["error"]["code"], "project_not_found");
    response(write(&production), StatusCode::CREATED).await?;
    Ok(())
}

#[tokio::test]
async fn vercel_grants_match_the_subject_before_ranking_channel_patterns() -> Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let owner = &fixture.auth.owner;
    let explain = |channel| {
        http.get(format!("{grants}/explain"))
            .bearer_auth(owner)
            .query(&[("channel", channel)])
    };

    response(
        http.post(&grants).bearer_auth(owner).json(&json!({
            "principals":[{"kind":"project","project":"prj_boardconformance","environments":["preview"]}],
            "can":{"dev/release/":["read"]},
        })),
        StatusCode::CREATED,
    )
    .await?;
    let manager = response(explain("dev/release/build"), StatusCode::OK).await?;
    assert_eq!(manager["pattern"], "*");
    assert!(manager["can"].as_array().unwrap().contains(&json!("manage")));

    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "native-private".into(),
            pattern: "dev/private/".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("observer".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::PERMISSION_READ.into()],
            ..Default::default()
        })))
        .await?;
    let restricted = response(explain("dev/private/build"), StatusCode::OK).await?;
    assert_eq!(restricted["can"], json!([]));
    Ok(())
}

#[tokio::test]
async fn vercel_grant_reads_explain_effective_access_and_hide_grants_from_narrowed_callers() -> Result<()> {
    let fixture = Fixture::start().await?;
    for (id, pattern, permissions) in [
        ("observer-root", "*", vec![api::Permission::PERMISSION_POST]),
        ("observer-subtree", "dev/", vec![api::Permission::PERMISSION_READ]),
        (
            "observer-exact",
            "dev/build",
            vec![api::Permission::PERMISSION_READ, api::Permission::PERMISSION_POST],
        ),
    ] {
        fixture
            .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
                id: id.into(),
                pattern: pattern.into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(api::grantee::Target::Person("observer".into())),
                    ..Default::default()
                }),
                permissions: permissions.into_iter().map(Into::into).collect(),
                ..Default::default()
            })))
            .await?;
    }
    let http = Client::new();
    let grants = |token: &str| http.get(format!("{}/grants", fixture.mount)).bearer_auth(token);
    let explain = |token: &str| {
        http.get(format!("{}/grants/explain", fixture.mount))
            .bearer_auth(token)
            .query(&[("channel", "dev/build")])
    };
    let owner = fixture.auth.owner.as_str();
    let observer = fixture.auth.observer.as_str();
    let listed = response(grants(owner), StatusCode::OK).await?;
    let rows = listed["grants"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    let exact = rows.iter().find(|grant| grant["id"] == "observer-exact").unwrap();
    assert_eq!(
        exact["principals"],
        json!([{"kind":"user", "userId":"observer", "email":null}])
    );
    assert_eq!(exact["can"], json!({"dev/build":["read","post"]}));
    assert_eq!(exact["capped"], false);
    assert_eq!(exact["by"], "owner");
    assert!(chrono::DateTime::parse_from_rfc3339(exact["at"].as_str().unwrap()).is_ok());
    for denied in [
        grants(observer),
        grants(owner).header("x-board-can", "dev/=manage"),
        explain(observer).query(&[("user", "owner")]),
    ] {
        assert_eq!(
            response(denied, StatusCode::FORBIDDEN).await?["error"]["code"],
            "forbidden"
        );
    }
    let detailed = response(explain(owner).query(&[("user", "observer")]), StatusCode::OK).await?;
    assert_eq!(
        detailed,
        json!({
            "channel":"dev/build", "pattern":"dev/build", "over":["dev/","*"],
            "level":"principal", "grants":[exact], "capped":null, "can":["read","post"]
        })
    );
    let own = response(
        explain(observer).header("x-board-can", "dev/build=read"),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        own,
        json!({
            "channel":"dev/build", "pattern":"dev/build", "over":["dev/","*"],
            "level":"principal", "grants":[], "capped":null, "can":["read"]
        })
    );
    assert_eq!(
        response(explain(owner).query(&[("user", "unknown")]), StatusCode::OK).await?["can"],
        json!([])
    );
    assert_eq!(
        response(explain(owner).query(&[("claim", "sub=abc")]), StatusCode::BAD_REQUEST).await?["error"]["code"],
        "invalid_request"
    );
    if let Some(package) = SystemEnv.var_os("BOARD_TEST_VERCEL_PACKAGE") {
        let mount = fixture.mount.clone();
        let token = fixture.auth.owner.clone();
        let package = std::path::PathBuf::from(package).canonicalize()?;
        let (stock_list, stock_explain) = tokio::task::spawn_blocking(move || -> Result<_> {
            let run = |arguments: &[&str]| -> Result<Value> {
                let output = std::process::Command::new("node")
                    .arg(package.join("dist/cli.mjs"))
                    .args(arguments)
                    .args(["--url", &mount, "--json"])
                    .env("BOARD_TOKEN", &token)
                    .output()?;
                anyhow::ensure!(output.status.success(), "stock vb exited with {}", output.status);
                Ok(serde_json::from_slice(&output.stdout)?)
            };
            Ok((
                run(&["grants", "list"])?,
                run(&["grants", "explain", "dev/build", "--user", "observer"])?,
            ))
        })
        .await??;
        assert_eq!(stock_list, listed);
        assert_eq!(stock_explain["explanation"], detailed);
    }
    fixture
        .mutate(api::mutate_board_request::Action::RevokeGrantId(
            "observer-exact".into(),
        ))
        .await?;
    let current = response(explain(observer), StatusCode::OK).await?;
    assert_eq!(current["pattern"], "dev/");
    assert_eq!(current["can"], json!(["read"]));
    assert_eq!(
        response(grants(owner), StatusCode::OK).await?["grants"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "owner-private".into(),
            pattern: "dev/build".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("owner".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::Read.into()],
            ..Default::default()
        })))
        .await?;
    let blocked = response(explain(observer), StatusCode::OK).await?;
    assert_eq!(blocked["pattern"], Value::Null);
    assert_eq!(blocked["grants"], json!([]));
    assert_eq!(blocked["can"], json!([]));
    Ok(())
}

#[tokio::test]
async fn vercel_grants_write_atomically_with_current_reach_and_lockout_checks() -> Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let owner = fixture.auth.owner.as_str();
    let observer = fixture.auth.observer.as_str();
    let post = |path: &str, token: &str, body: Value| {
        http.post(format!("{}/grants{path}", fixture.mount))
            .bearer_auth(token)
            .json(&body)
    };
    let list = || http.get(format!("{}/grants", fixture.mount)).bearer_auth(owner);
    let user = |id: &str| json!({"kind":"user","userId":id});
    let wildcard = json!({"principals":[user("observer")],"can":{"*":["read"]}});
    let made = response(post("", owner, wildcard.clone()), StatusCode::CREATED).await?;
    let id = made["grant"]["id"].as_str().unwrap();
    assert_eq!(made["grant"]["by"], "owner");
    assert!(made["grant"]["at"].is_string());
    let updated = response(
        post(
            &format!("/{id}/update"),
            owner,
            json!({
                "add":[user("owner")], "can":{"*":["read","post"]}
            }),
        ),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(updated["grant"]["id"], id);
    assert_eq!(updated["grant"]["principals"].as_array().unwrap().len(), 2);
    assert_eq!(updated["grant"]["can"], json!({"*":["read","post"]}));
    let explain = || {
        http.get(format!("{}/grants/explain?channel=other", fixture.mount))
            .bearer_auth(observer)
    };
    assert_eq!(
        response(explain(), StatusCode::OK).await?["can"],
        json!(["read", "post"])
    );
    for (token, path) in [
        (observer, format!("/{id}/revoke")),
        (observer, "/never-existed/revoke".into()),
    ] {
        assert_eq!(
            response(post(&path, token, json!({})), StatusCode::FORBIDDEN).await?["error"]["code"],
            "forbidden"
        );
    }
    assert_eq!(
        response(post(&format!("/{id}/revoke"), owner, json!({})), StatusCode::OK).await?["revoked"],
        true
    );
    assert_eq!(
        response(post(&format!("/{id}/revoke"), owner, json!({})), StatusCode::OK).await?["revoked"],
        false
    );
    let baseline = response(list(), StatusCode::OK).await?;
    let lock = json!({"principals":[{"kind":"everyone"}],"can":{"dev/":[]}});
    let keep = json!({"principals":[user("owner")],"can":{"dev/":"all"}});
    assert_eq!(
        response(post("", owner, lock.clone()), StatusCode::CONFLICT).await?["error"]["code"],
        "grant_lockout"
    );
    assert_eq!(
        response(post("/creator/revoke", owner, json!({})), StatusCode::CONFLICT).await?["error"]["code"],
        "grant_lockout"
    );
    let unsupported =
        json!({"principals":[{"kind":"project","project":"machine","environments":["preview"]}],"can":{"*":["post"]}});
    assert_eq!(
        response(
            post("/batch", owner, json!({"grants":[wildcard, unsupported]})),
            StatusCode::BAD_REQUEST
        )
        .await?["error"]["code"],
        "invalid_grant"
    );
    assert_eq!(response(list(), StatusCode::OK).await?, baseline);
    let denied_batch = post("/batch", owner, json!({"grants":[lock, keep]})).header("x-board-can", "*=all;dev/hidden=");
    assert_eq!(
        response(denied_batch, StatusCode::FORBIDDEN).await?["error"]["code"],
        "forbidden"
    );
    assert_eq!(response(list(), StatusCode::OK).await?, baseline);
    let batch = response(
        post("/batch", owner, json!({"grants":[lock, keep]})),
        StatusCode::CREATED,
    )
    .await?;
    let batch = batch["grants"].as_array().unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0]["can"], json!({"dev/":[]}));
    assert_eq!(batch[1]["can"], json!({"dev/":"all"}));
    let snapshot = response(list(), StatusCode::OK).await?;
    assert_eq!(snapshot["grants"].as_array().unwrap().len(), 3);
    assert!(snapshot["grants"].as_array().unwrap().contains(&batch[0]));
    assert!(snapshot["grants"].as_array().unwrap().contains(&batch[1]));
    let scoped = json!({"principals":[user("observer")],"can":{"dev/":["read"]}});
    let created_scoped = response(
        post("", owner, scoped).header("x-board-can", "dev/=manage"),
        StatusCode::CREATED,
    )
    .await?;
    assert_eq!(created_scoped["grant"]["can"], json!({"dev/":["read"]}));
    let outsider = json!({"principals":[user("unknown")],"can":{"*":["read"]}});
    assert_eq!(
        response(post("", owner, outsider), StatusCode::BAD_REQUEST).await?["error"]["code"],
        "invalid_grant"
    );
    let forced = json!({"principals":[{"kind":"everyone"}],"can":{"locked/":[]},"lockMeOut":true});
    let made = response(post("", owner, forced), StatusCode::CREATED).await?;
    let id = made["grant"]["id"].as_str().unwrap();
    assert_eq!(
        response(
            post(&format!("/{id}/revoke"), owner, json!({"lockMeOut":true})),
            StatusCode::FORBIDDEN
        )
        .await?["error"]["code"],
        "forbidden"
    );

    if let Some(package) = SystemEnv.var_os("BOARD_TEST_VERCEL_PACKAGE") {
        let package = std::path::PathBuf::from(package).canonicalize()?;
        let mount = fixture.mount.clone();
        let token = fixture.auth.owner.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let vb = |arguments: &[&str]| -> Result<Value> {
                let output = std::process::Command::new("node")
                    .arg(package.join("dist/cli.mjs"))
                    .args(arguments)
                    .args(["--url", &mount, "--json"])
                    .env("BOARD_TOKEN", &token)
                    .output()?;
                anyhow::ensure!(output.status.success(), "stock vb exited with {}", output.status);
                Ok(serde_json::from_slice(&output.stdout)?)
            };
            let made = vb(&["grants", "create", "--user", "observer", "--can", "*=read"])?;
            let id = made["grant"]["id"].as_str().unwrap();
            assert_eq!(
                vb(&["grants", "update", id, "--can", "*=read,post"])?["grant"]["can"],
                json!({"*":["read","post"]})
            );
            assert_eq!(vb(&["grants", "revoke", id])?["outcome"], "revoked");
            assert_eq!(vb(&["grants", "revoke", id])?["outcome"], "unchanged");
            let file = tempfile::NamedTempFile::new()?;
            serde_json::to_writer(
                file.as_file(),
                &json!([
                    {"principals":[{"kind":"user","userId":"owner"}],"can":{"stock/":"all"}},
                    {"principals":[{"kind":"user","userId":"observer"}],"can":{"stock/":["read"],"*":["post"]}}
                ]),
            )?;
            let batch = vb(&["grants", "create", "--file", file.path().to_str().unwrap()])?;
            let rows = batch["grants"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[1]["can"], json!({"stock/":["read"],"*":["post"]}));
            let id = rows[1]["id"].as_str().unwrap();
            assert_eq!(
                vb(&[
                    "grants",
                    "update",
                    id,
                    "--add-user",
                    "owner",
                    "--remove-user",
                    "observer"
                ])?["grant"]["principals"],
                json!([{"kind":"user","userId":"owner","email":null}])
            );
            Ok(())
        })
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn vercel_grants_allow_an_ancestor_grant_past_an_everyone_lock() -> Result<()> {
    let fixture = Fixture::start().await?;
    let http = Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let owner = &fixture.auth.owner;
    let observer = &fixture.auth.observer;
    let post = |token: &str, suffix: &str, body| http.post(format!("{grants}{suffix}")).bearer_auth(token).json(&body);
    let user = |id| json!({"kind":"user","userId":id});
    let project = json!({"kind":"project","project":"prj_boardconformance","environments":["preview"]});
    response(
        post(owner, "", json!({"principals":[user("observer")],"can":{"*":"all"}})),
        StatusCode::CREATED,
    )
    .await?;
    let locked = response(
        post(
            owner,
            "/batch",
            json!({"grants":[
                {"principals":[{"kind":"everyone"}],"can":{"security/":[]}},
                {"principals":[user("owner")],"can":{"security/":"all"}},
            ]}),
        ),
        StatusCode::CREATED,
    )
    .await?;
    let lock = locked["grants"][0]["id"].as_str().unwrap();

    let write = |credential: &str, channel| {
        http.post(format!("{}/messages", fixture.mount))
            .bearer_auth(credential)
            .json(&json!({"channel":channel,"text":"Check channel access"}))
    };
    response(write(observer, "security/incidents"), StatusCode::FORBIDDEN).await?;
    let made = response(
        post(observer, "", json!({"principals":[project],"can":{"*":"all"}})),
        StatusCode::CREATED,
    )
    .await?;
    let grant = made["grant"]["id"].as_str().unwrap();
    response(
        post(
            observer,
            &format!("/{grant}/update"),
            json!({"can":{"*":["read","post"]}}),
        ),
        StatusCode::OK,
    )
    .await?;
    let preview = fixture.auth.project_credential("preview");
    response(write(&preview, "dev/builds"), StatusCode::CREATED).await?;
    response(write(&preview, "security/incidents"), StatusCode::FORBIDDEN).await?;
    for can in [
        json!({"security/":["read"]}),
        json!({"security/incidents":["read"]}),
        json!({"*":"all","security/":"all"}),
    ] {
        response(
            post(observer, "", json!({"principals":[project],"can":can})),
            StatusCode::FORBIDDEN,
        )
        .await?;
    }

    let revoke = format!("/{lock}/revoke");
    response(post(observer, &revoke, json!({})), StatusCode::FORBIDDEN).await?;
    let lifted = response(post(owner, &revoke, json!({})), StatusCode::OK).await?;
    assert_eq!(lifted["revoked"], true);
    response(write(&preview, "security/incidents"), StatusCode::CREATED).await?;
    Ok(())
}

#[tokio::test]
async fn vercel_grant_revocation_cannot_unmask_permissions_held_outside_a_delegation() -> Result<()> {
    let fixture = Fixture::start().await?;
    let mutate = |id: &str, pattern: &str, target, permissions: Vec<api::Permission>| {
        fixture.mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: id.into(),
            pattern: pattern.into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(target),
                ..Default::default()
            }),
            permissions: permissions.into_iter().map(Into::into).collect(),
            ..Default::default()
        })))
    };
    mutate(
        "workload-default",
        "*",
        Target::Workload("machine".into()),
        vec![api::Permission::Post],
    )
    .await?;
    mutate(
        "regional-manager",
        "regional/",
        Target::Person("observer".into()),
        vec![api::Permission::Manage],
    )
    .await?;
    let http = Client::new();
    let revoke = |id: &str| {
        http.post(format!("{}/grants/{id}/revoke", fixture.mount))
            .bearer_auth(&fixture.auth.observer)
            .header("x-board-can", "regional/=manage")
            .json(&json!({"lockMeOut":true}))
    };
    assert_eq!(
        response(revoke("regional-manager"), StatusCode::FORBIDDEN).await?["error"]["code"],
        "forbidden"
    );
    mutate(
        "regional-default",
        "regional/",
        Target::Everyone(Box::default()),
        vec![api::Permission::Post],
    )
    .await?;
    mutate(
        "regional-denial",
        "regional/",
        Target::Workload("machine".into()),
        vec![],
    )
    .await?;
    assert_eq!(
        response(revoke("regional-denial"), StatusCode::FORBIDDEN).await?["error"]["code"],
        "forbidden"
    );
    let me = response(
        http.get(format!("{}/me", fixture.mount))
            .bearer_auth(fixture.auth.machine_credential()),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(me["can"], json!({"*":["post"],"regional/":[]}));
    Ok(())
}
