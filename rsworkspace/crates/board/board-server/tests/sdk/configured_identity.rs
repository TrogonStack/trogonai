use super::{api, vercel_schemas_tests::Fixture};
use board_server::{VercelBindings, VercelUserBinding};
use reqwest::Client;
use serde_json::{Value, json};

const CHANNEL: &str = "dev/identities";
const PERSON: &str = "vercel:user:sdk-manager";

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
