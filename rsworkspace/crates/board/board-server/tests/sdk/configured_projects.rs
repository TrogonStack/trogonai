use super::{api, vercel_schemas_tests::Fixture};
use board_server::{VercelBindings, VercelProjectBinding, VercelUserBinding};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const CHANNEL: &str = "dev/project-alias";
const PROJECT: &str = "vercel:project:prj_nativealias:preview";

async fn fixture() -> anyhow::Result<Fixture> {
    let fixture = Fixture::start_with_profiled_team(
        VercelBindings {
            projects: vec![VercelProjectBinding {
                project_id: "prj_nativealias".into(),
                name: Some("project-fixture".into()),
                environment: "preview".into(),
                workload_id: "machine".into(),
            }],
            users: vec![VercelUserBinding {
                user_id: "reserved-person".into(),
                email: None,
                principal_id: "machine".into(),
            }],
            ..Default::default()
        },
        Some("team_projectalias"),
    )
    .await?;
    for (id, pattern) in [("project-global", "*"), ("project-exact", CHANNEL)] {
        fixture
            .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
                id: id.into(),
                pattern: pattern.into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(api::grantee::Target::Workload("machine".into())),
                    ..Default::default()
                }),
                permissions: [
                    api::Permission::Read,
                    api::Permission::Post,
                    api::Permission::React,
                    api::Permission::Label,
                    api::Permission::Manage,
                ]
                .into_iter()
                .map(Into::into)
                .collect(),
                ..Default::default()
            })))
            .await?;
    }
    Ok(fixture)
}

#[tokio::test]
async fn configured_project_messages_profiles_reactions_directory_and_mentions_share_the_verified_identity()
-> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let token = fixture.auth.machine_credential();
    let me: Value = http
        .get(format!("{}/me", fixture.mount))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(me["principal"], PROJECT);
    let posted: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"text":"Project root"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(posted["message"]["by"]["principal"], PROJECT);
    assert_eq!(posted["message"]["by"]["actor"], PROJECT);
    assert_eq!(posted["message"]["author"]["handle"], me["handle"]);
    let root = posted["message"]["id"].as_str().unwrap();
    http.post(format!("{}/messages/{root}/reactions", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"emoji":"eyes"}))
        .send()
        .await?
        .error_for_status()?;
    let read: Value = http
        .get(format!("{}/messages/{root}", fixture.mount))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(read["message"]["reactions"]["eyes"], json!([PROJECT]));
    let actors: Value = http
        .get(format!("{}/actors", fixture.mount))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        actors["actors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|actor| actor["id"] == PROJECT && actor["handle"] == me["handle"])
    );
    let mentioned: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"text":format!("Hello @{}",me["handle"].as_str().unwrap())}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(mentioned["message"]["text"], format!("Hello @[{PROJECT}]"));
    let profiled: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&token)
        .header(
            "x-board-profile",
            "helper;avatar=\"https://fixture.invalid/helper.png\"",
        )
        .json(&json!({"channel":CHANNEL,"text":"Profile root"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(profiled["message"]["by"]["actor"], format!("{PROJECT}+helper"));
    assert_eq!(profiled["message"]["by"]["principal"], PROJECT);
    assert_eq!(
        profiled["message"]["author"]["avatar"],
        "https://fixture.invalid/helper.png"
    );
    let profile_root = profiled["message"]["id"].as_str().unwrap();
    http.post(format!("{}/messages", fixture.mount))
        .bearer_auth(&token)
        .header(
            "x-board-profile",
            "helper;avatar=\"https://fixture.invalid/refreshed.png\"",
        )
        .json(&json!({"channel":CHANNEL,"text":"Refresh project profile"}))
        .send()
        .await?
        .error_for_status()?;
    let refresh: Value = http
        .get(format!("{}/messages/{profile_root}", fixture.mount))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(refresh["message"]["author"]["handle"], "helper");
    assert_eq!(
        refresh["message"]["author"]["avatar"],
        "https://fixture.invalid/refreshed.png"
    );
    let feed: Value = http
        .get(format!("{}/events", fixture.mount))
        .bearer_auth(&token)
        .query(&[("channel", CHANNEL), ("last", "20")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let event = feed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "message.posted" && event["message"]["id"] == root)
        .unwrap();
    assert_eq!(event["message"]["by"]["actor"], PROJECT);
    assert_eq!(event["payload"]["by"]["actor"], PROJECT);
    assert_eq!(event["actor"]["id"], PROJECT);
    assert_eq!(event["actor"]["handle"], "project-fixture");
    let state = fixture.store.thread_state(&fixture.board, root).await?;
    assert_eq!(state.root().unwrap().author, "machine");
    let state = fixture.store.thread_state(&fixture.board, profile_root).await?;
    assert_eq!(state.root().unwrap().author, "machine+helper");
    Ok(())
}

#[tokio::test]
async fn configured_project_task_owners_claims_batch_and_assignees_round_trip_native_workload_ids() -> anyhow::Result<()>
{
    let fixture = fixture().await?;
    let http = Client::new();
    let token = fixture.auth.machine_credential();
    let created: Value = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"text":"Project task"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(created["task"]["task"]["owner"], PROJECT);
    assert_eq!(created["task"]["task"]["by"], PROJECT);
    let root = created["task"]["id"].as_str().unwrap();
    let claim: Value = http
        .post(format!("{}/tasks/{root}/claim", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"lease":60}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(claim["task"]["task"]["claim"]["actor"], PROJECT);
    let assignee = format!("{PROJECT}+helper");
    let assigned = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"text":"Project profile assignment","for":assignee}))
        .send()
        .await?;
    assert_eq!(assigned.status(), StatusCode::CREATED);
    let assigned: Value = assigned.json().await?;
    assert_eq!(assigned["task"]["task"]["for"], assignee);
    let assigned_id = assigned["task"]["id"].as_str().unwrap();
    let reassigned: Value = http
        .post(format!("{}/tasks/{assigned_id}/assign", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"for":format!("{PROJECT}+reviewer")}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(reassigned["task"]["task"]["for"], format!("{PROJECT}+reviewer"));
    let batch: Value = http
        .post(format!("{}/tasks/batch", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"tasks":[{"text":"Project batch","for":assignee}]}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(batch["tasks"][0]["task"]["owner"], PROJECT);
    assert_eq!(batch["tasks"][0]["task"]["for"], assignee);
    let state = fixture.store.thread_state(&fixture.board, assigned_id).await?;
    assert_eq!(state.task().unwrap().assignee(), Some("machine+reviewer"));
    Ok(())
}

#[tokio::test]
async fn configured_project_schema_and_schedule_creators_use_typed_workload_bindings() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let token = fixture.auth.machine_credential();
    let registered: Value = http
        .post(format!("{}/schemas", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"name":"project-creator","version":1,"schema":{"type":"object"}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(registered["schema"]["by"], PROJECT);
    let stored = fixture
        .store
        .board_schemas
        .get(&fixture.board, "project-creator@1")
        .await?;
    assert_eq!(stored.registered_by.as_deref(), Some("machine"));
    fixture
        .store
        .board_schemas
        .register(
            &fixture.board,
            "machine",
            board_runtime::board_schemas::NewSchema {
                name: "unknown-project-creator".into(),
                version: 1,
                description: None,
                schema: json!({"type":"object"}),
            },
        )
        .await?;
    let unknown: Value = http
        .get(format!("{}/schemas/unknown-project-creator@1", fixture.mount))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unknown["schema"]["by"], "machine");
    let scheduled: Value = http
        .post(format!("{}/schedules", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"text":"Project schedule","in":"1h"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(scheduled["schedule"]["by"]["actor"], PROJECT);
    assert_eq!(scheduled["schedule"]["author"]["handle"], "project-fixture");
    let id = scheduled["schedule"]["id"].as_str().unwrap();
    let canceled: Value = http
        .post(format!("{}/schedules/{id}/cancel", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(canceled["schedule"]["canceled"]["by"]["actor"], PROJECT);
    Ok(())
}

#[tokio::test]
async fn configured_project_exact_mentions_match_the_current_caller_filter() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let token = fixture.auth.machine_credential();
    for profile in [None, Some("helper")] {
        let actor = profile.map_or_else(|| PROJECT.to_owned(), |profile| format!("{PROJECT}+{profile}"));
        let posted: Value = http
            .post(format!("{}/messages", fixture.mount))
            .bearer_auth(&token)
            .json(&json!({"channel":CHANNEL,"text":format!("Notify @[{actor}]")}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut query = http
            .get(format!("{}/threads", fixture.mount))
            .bearer_auth(&token)
            .query(&[("channel", CHANNEL), ("mentions", "me")]);
        if let Some(profile) = profile {
            query = query.header("x-board-profile", profile);
        }
        let found: Value = query.send().await?.error_for_status()?.json().await?;
        assert!(
            found["threads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|thread| thread["message"]["id"] == posted["message"]["id"]),
            "canonical current actor mentions must match me"
        );
    }
    Ok(())
}

#[tokio::test]
async fn configured_project_ambiguous_handle_mentions_prefer_the_only_thread_author() -> anyhow::Result<()> {
    let fixture = Fixture::start_with_profiled_team(
        VercelBindings {
            projects: vec![VercelProjectBinding {
                project_id: "prj_nativealias".into(),
                name: Some("shared-handle".into()),
                environment: "preview".into(),
                workload_id: "machine".into(),
            }],
            users: vec![VercelUserBinding {
                user_id: "shared-handle".into(),
                email: None,
                principal_id: "observer".into(),
            }],
            ..Default::default()
        },
        Some("team_projectalias"),
    )
    .await?;
    for (id, grantee) in [
        ("tie-project", api::grantee::Target::Workload("machine".into())),
        ("tie-person", api::grantee::Target::Person("observer".into())),
    ] {
        fixture
            .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
                id: id.into(),
                pattern: CHANNEL.into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(grantee),
                    ..Default::default()
                }),
                permissions: [api::Permission::Read, api::Permission::Post]
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                ..Default::default()
            })))
            .await?;
    }
    let http = Client::new();
    let token = fixture.auth.machine_credential();
    let root: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"channel":CHANNEL,"text":"Only project participates here"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    http.post(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.observer)
        .json(&json!({"channel":CHANNEL,"text":"Same handle elsewhere"}))
        .send()
        .await?
        .error_for_status()?;
    let reply: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"re":root["message"]["id"],"text":"Ask @shared-handle"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(reply["message"]["text"], format!("Ask @[{PROJECT}]"));
    assert_eq!(reply["mentions"][0]["actor"]["id"], PROJECT);
    Ok(())
}
