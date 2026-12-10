use super::{api, vercel_schemas_tests::Fixture};
use board_server::auth::Authority;
use board_server::{VercelBindings, VercelUserBinding};
use reqwest::Client;
use serde_json::{Value, json};

const CHANNEL: &str = "dev/identities";
const PERSON: &str = "vercel:user:sdk-manager";

#[tokio::test]
async fn configured_user_bindings_preserve_workload_schema_and_schedule_creators() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    for (id, pattern, grantee) in [
        (
            "workload-creator-access",
            "*",
            api::grantee::Target::Workload("machine".into()),
        ),
        (
            "workload-creator-channel",
            CHANNEL,
            api::grantee::Target::Workload("machine".into()),
        ),
        (
            "creator-channel-manager",
            CHANNEL,
            api::grantee::Target::Person("owner".into()),
        ),
    ] {
        fixture
            .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
                id: id.into(),
                pattern: pattern.into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(grantee),
                    ..Default::default()
                }),
                permissions: [api::Permission::Read, api::Permission::Post, api::Permission::Manage]
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                ..Default::default()
            })))
            .await?;
    }
    let http = Client::new();
    let schema: Value = http
        .post(format!("{}/schemas", fixture.mount))
        .bearer_auth(fixture.auth.machine_credential())
        .json(&json!({"name":"workload-creator","version":1,"schema":{"type":"object"}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(schema["schema"]["by"], "machine");
    for (token, canceller) in [
        (fixture.auth.machine_credential(), "machine"),
        (fixture.auth.owner.clone(), PERSON),
    ] {
        let created: Value = http
            .post(format!("{}/schedules", fixture.mount))
            .bearer_auth(fixture.auth.machine_credential())
            .json(&json!({"channel":CHANNEL,"text":"Workload creator","in":"1h"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(created["schedule"]["by"]["actor"], "machine");
        assert_eq!(created["schedule"]["author"]["kind"], "deployment");
        let id = created["schedule"]["id"].as_str().unwrap();
        let canceled: Value = http
            .post(format!("{}/schedules/{id}/cancel", fixture.mount))
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(canceled["schedule"]["canceled"]["by"]["actor"], canceller);
        assert_eq!(canceled["schedule"]["author"]["kind"], "deployment");
    }
    Ok(())
}

#[tokio::test]
async fn configured_people_remain_consistent_in_schema_creator_views() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let registered: Value = http
        .post(format!("{}/schemas", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"name":"bound-creator","version":1,"schema":{"type":"object"}}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(registered["schema"]["by"], PERSON);
    let id = registered["schema"]["id"].as_str().unwrap();
    let stored = fixture.store.board_schemas.get(&fixture.board, id).await?;
    assert_eq!(stored.registered_by.as_deref(), Some("owner"));
    let read: Value = http
        .get(format!("{}/schemas/{id}", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(read["schema"]["by"], PERSON);
    let listed: Value = http
        .get(format!("{}/schemas", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        listed["schemas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|schema| schema["id"] == id && schema["by"] == PERSON)
    );
    fixture
        .store
        .board_schemas
        .register(
            &fixture.board,
            "owner",
            board_runtime::board_schemas::NewSchema {
                name: "unattributed-creator".into(),
                version: 1,
                description: None,
                schema: json!({"type":"object"}),
            },
        )
        .await?;
    let unattributed: Value = http
        .get(format!("{}/schemas/unattributed-creator@1", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unattributed["schema"]["by"], "owner");
    Ok(())
}

#[tokio::test]
async fn configured_people_remain_consistent_in_schedule_creator_and_canceller_views() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let created: Value = http
        .post(format!("{}/schedules", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":"Bound creator","in":"1h"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(created["schedule"]["by"]["actor"], PERSON);
    assert_eq!(created["schedule"]["author"]["handle"], "sdk-manager");
    let id = created["schedule"]["id"].as_str().unwrap();
    let listed: Value = http
        .get(format!("{}/schedules", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", CHANNEL), ("by", PERSON)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        listed["schedules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|schedule| schedule["id"] == id)
    );
    let canceled: Value = http
        .post(format!("{}/schedules/{id}/cancel", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(canceled["schedule"]["canceled"]["by"]["actor"], PERSON);
    let caller = fixture
        .auth
        .caller(&fixture.store, &fixture.board, &fixture.auth.owner, None)
        .await?;
    let native =
        board_runtime::schedules::Schedules::list_vercel(&fixture.store, &fixture.board, &caller, None, true).await?;
    let native = native
        .iter()
        .find(|schedule| schedule.id == id.replacen("sch_", "sch-", 1))
        .unwrap();
    assert_eq!(
        native.owner.principal,
        board_domain::board::Principal::Person("owner".to_owned().try_into()?)
    );
    assert_eq!(native.cancellation.as_ref().unwrap().actor, "owner");
    Ok(())
}

#[tokio::test]
async fn configured_people_round_trip_task_assignees() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let assignee = format!("{PERSON}+helper");
    let response = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":"Assigned alias","for":assignee}))
        .send()
        .await?;
    assert_eq!(response.status(), reqwest::StatusCode::CREATED);
    let created: Value = response.json().await?;
    let id = created["task"]["id"].as_str().unwrap();
    assert_eq!(created["task"]["task"]["for"], assignee);
    let reviewer = format!("{PERSON}+reviewer");
    let assigned: Value = http
        .post(format!("{}/tasks/{id}/assign", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"for":reviewer}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(assigned["task"]["task"]["for"], reviewer);
    let batch: Value = http
        .post(format!("{}/tasks/batch", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"tasks":[{"text":"Batch alias","for":assignee}]}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(batch["tasks"][0]["task"]["for"], assignee);
    Ok(())
}

#[tokio::test]
async fn configured_people_can_filter_threads_tasks_and_events_by_canonical_author() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let created: Value = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":"Author filter"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["task"]["id"].as_str().unwrap();
    for route in ["threads", "tasks"] {
        let selected: Value = http
            .get(format!("{}/{route}", fixture.mount))
            .bearer_auth(&fixture.auth.owner)
            .query(&[("channel", CHANNEL), ("by", PERSON)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(
            selected[route]
                .as_array()
                .unwrap()
                .iter()
                .any(|thread| thread["message"]["id"] == id),
            "{route} did not resolve its canonical author"
        );
    }
    let feed: Value = http
        .get(format!("{}/events", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", CHANNEL), ("by", PERSON), ("last", "10")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        feed["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["message"]["id"] == id)
    );
    Ok(())
}

async fn fixture() -> anyhow::Result<Fixture> {
    let fixture = Fixture::start_with_bindings(VercelBindings {
        users: vec![
            VercelUserBinding {
                user_id: "sdk-manager".into(),
                email: None,
                principal_id: "owner".into(),
            },
            VercelUserBinding {
                user_id: "reserved-person".into(),
                email: None,
                principal_id: "machine".into(),
            },
        ],
        ..Default::default()
    })
    .await?;
    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "configured-owner-access".into(),
            pattern: CHANNEL.into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("owner".into())),
                ..Default::default()
            }),
            permissions: [
                api::Permission::Read,
                api::Permission::Post,
                api::Permission::Label,
                api::Permission::React,
            ]
            .into_iter()
            .map(Into::into)
            .collect(),
            ..Default::default()
        })))
        .await?;
    Ok(fixture)
}

#[tokio::test]
async fn configured_user_bindings_preserve_workload_task_reaction_and_event_identity() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "typed-workload-writer".into(),
            pattern: CHANNEL.into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Workload("machine".into())),
                ..Default::default()
            }),
            permissions: [
                api::Permission::Read,
                api::Permission::Post,
                api::Permission::Label,
                api::Permission::React,
            ]
            .into_iter()
            .map(Into::into)
            .collect(),
            ..Default::default()
        })))
        .await?;
    let http = Client::new();
    let created: Value = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(fixture.auth.machine_credential())
        .json(&json!({"channel":CHANNEL,"text":"Workload identity","claim":true,"lease":60}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["task"]["id"].as_str().unwrap();
    assert_eq!(created["task"]["task"]["owner"], "machine");
    assert_eq!(created["task"]["task"]["by"], "machine");
    assert_eq!(created["task"]["task"]["claim"]["actor"], "machine");
    http.post(format!("{}/messages/{id}/reactions", fixture.mount))
        .bearer_auth(fixture.auth.machine_credential())
        .json(&json!({"emoji":"eyes"}))
        .send()
        .await?
        .error_for_status()?;
    let read: Value = http
        .get(format!("{}/messages/{id}", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(read["message"]["reactions"]["eyes"], json!(["machine"]));
    let feed: Value = http
        .get(format!("{}/events", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", CHANNEL), ("last", "10")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let event = feed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "reaction.added")
        .unwrap();
    assert_eq!(event["payload"]["by"]["actor"], "machine");
    assert_eq!(event["actor"]["id"], "machine");
    assert_eq!(event["actor"]["kind"], "deployment");
    Ok(())
}

#[tokio::test]
async fn configured_people_remain_consistent_in_task_owners_and_claims() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let created: Value = http
        .post(format!("{}/tasks", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":"Configured task owner"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["task"]["id"].as_str().unwrap();
    assert_eq!(created["task"]["task"]["owner"], PERSON);
    assert_eq!(created["task"]["task"]["by"], PERSON);
    let claimed: Value = http
        .post(format!("{}/tasks/{id}/claim", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"lease":60}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(claimed["task"]["task"]["claim"]["actor"], PERSON);
    let tasks: Value = http
        .get(format!("{}/tasks", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", CHANNEL), ("owner", PERSON), ("state", "all")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["message"]["id"] == id)
    );
    Ok(())
}

#[tokio::test]
async fn configured_people_remain_consistent_in_reaction_sets() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let created: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":"Reaction author"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["message"]["id"].as_str().unwrap();
    http.post(format!("{}/messages/{id}/reactions", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"emoji":"eyes"}))
        .send()
        .await?
        .error_for_status()?;
    let read: Value = http
        .get(format!("{}/messages/{id}", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(read["message"]["reactions"]["eyes"], json!([PERSON]));
    http.post(format!("{}/messages/{id}/reactions", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"emoji":"eyes","remove":true}))
        .send()
        .await?
        .error_for_status()?;
    let removed: Value = http
        .get(format!("{}/messages/{id}", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(removed["message"]["reactions"].get("eyes").is_none());
    Ok(())
}

#[tokio::test]
async fn configured_people_remain_consistent_in_event_payloads_and_actors() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let created: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":"Event author"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["message"]["id"].as_str().unwrap();
    let feed: Value = http
        .get(format!("{}/events", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", CHANNEL), ("last", "10")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let event = feed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "message.posted" && event["message"]["id"] == id)
        .unwrap();
    assert_eq!(event["message"]["by"]["actor"], PERSON);
    assert_eq!(event["payload"]["by"]["actor"], PERSON);
    assert_eq!(event["actor"]["id"], PERSON);
    Ok(())
}

#[tokio::test]
async fn configured_person_exact_mentions_match_the_current_caller_filter() -> anyhow::Result<()> {
    let fixture = fixture().await?;
    let http = Client::new();
    let posted: Value = http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .json(&json!({"channel":CHANNEL,"text":format!("Notify @[{PERSON}]")}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let found: Value = http
        .get(format!("{}/threads", fixture.mount))
        .bearer_auth(&fixture.auth.owner)
        .query(&[("channel", CHANNEL), ("mentions", "me")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        found["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|thread| thread["message"]["id"] == posted["message"]["id"]),
        "canonical person mentions must match me"
    );
    Ok(())
}
