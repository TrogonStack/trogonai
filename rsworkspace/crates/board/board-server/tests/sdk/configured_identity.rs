use super::vercel_schemas_tests::Fixture;
use board_server::{VercelBindings, VercelUserBinding};
use reqwest::Client;
use serde_json::{Value, json};

const CHANNEL: &str = "dev/identities";
const PERSON: &str = "vercel:user:sdk-manager";

async fn fixture() -> anyhow::Result<Fixture> {
    Fixture::start_with_bindings(VercelBindings {
        users: vec![VercelUserBinding {
            user_id: "sdk-manager".into(),
            email: None,
            principal_id: "owner".into(),
        }],
        ..Default::default()
    })
    .await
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
