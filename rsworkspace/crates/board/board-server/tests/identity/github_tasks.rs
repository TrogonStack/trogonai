use anyhow::{Context, Result};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const CHANNEL: &str = "ci/workflow/tasks";
const REPOSITORY_ACTOR: &str = "github:repo:123456";
const SOLVER: &str = "github:repo:123456+solver";
const REVIEWER: &str = "github:repo:123456+reviewer";

pub(super) async fn assert_views(
    client: &Client,
    mount: &str,
    workflow: &str,
    another_workload: &str,
    manager: &str,
) -> Result<()> {
    let post = async |path: &str, token: &str, profile: Option<&str>, body: Value| {
        let mut request = client.post(format!("{mount}{path}")).bearer_auth(token);
        if let Some(profile) = profile {
            request = request.header("x-board-profile", profile);
        }
        request.json(&body).send().await
    };
    let created = post(
        "/tasks",
        workflow,
        None,
        json!({
            "channel": CHANNEL,
            "text": "Assigned workflow task",
            "for": SOLVER,
            "labels": {"queue": "workflow"}
        }),
    )
    .await?;
    let status = created.status();
    let created: Value = created.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["task"]["task"]["for"], SOLVER);
    let id = created["task"]["id"].as_str().context("assigned task ID")?;
    let operation = |op| format!("/tasks/{id}/{op}");

    let refused = post(&operation("assign"), another_workload, None, json!({"for":REVIEWER})).await?;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_not_owned");
    let refused = post(
        &operation("assign"),
        manager,
        None,
        json!({"for":"github:repo:765432+reviewer"}),
    )
    .await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);

    let refused = post(
        &operation("claim"),
        another_workload,
        Some("Solver"),
        json!({"lease":60}),
    )
    .await?;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "task_assigned");
    let held: Value = post(&operation("claim"), workflow, Some("Solver"), json!({"lease":60}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(held["task"]["task"]["claim"]["actor"], SOLVER);

    let proof = held["claim"].as_object().context("task lease proof")?;
    let refused = post(
        &operation("renew"),
        another_workload,
        Some("Solver"),
        json!({"epoch":proof["epoch"],"token":"other-workload-proof","lease":60}),
    )
    .await?;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(refused.json::<Value>().await?["error"]["code"], "claim_lost");
    let renewed: Value = post(
        &operation("renew"),
        another_workload,
        Some("Reviewer"),
        json!({"epoch":proof["epoch"],"token":proof["token"],"lease":60}),
    )
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(renewed["task"]["task"]["claim"]["actor"], SOLVER);

    let reassigned: Value = post(&operation("assign"), manager, None, json!({"for":REVIEWER}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(reassigned["task"]["task"]["for"], REVIEWER);
    assert_eq!(reassigned["task"]["task"]["claim"]["actor"], SOLVER);

    let listed: Value = client
        .get(format!("{mount}/tasks"))
        .bearer_auth(manager)
        .query(&[("channel", CHANNEL), ("for", REVIEWER)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(listed["tasks"].as_array().context("filtered task list")?.len(), 1);
    assert_eq!(listed["tasks"][0]["message"]["id"], id);

    let cleared: Value = post(&operation("assign"), workflow, None, json!({"for":null}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(cleared["task"]["task"]["for"].is_null());
    post(
        &operation("release"),
        workflow,
        Some("Solver"),
        json!({"epoch":proof["epoch"],"token":proof["token"]}),
    )
    .await?
    .error_for_status()?;

    let mut queue = json!({"channel":CHANNEL,"label":{"queue":"workflow"},"lease":60});
    let empty: Value = post("/tasks/claim", another_workload, Some("Reviewer"), queue.clone())
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(empty["task"].is_null());
    queue["from"] = json!([REPOSITORY_ACTOR]);
    let dequeued: Value = post("/tasks/claim", another_workload, Some("Reviewer"), queue)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(dequeued["task"]["id"], id);
    assert_eq!(dequeued["task"]["task"]["claim"]["actor"], REVIEWER);

    let batched: Value = post(
        "/tasks/batch",
        workflow,
        None,
        json!({"channel":CHANNEL,"tasks":[{"text":"Batched workflow task","for":SOLVER}]}),
    )
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(batched["tasks"][0]["task"]["for"], SOLVER);
    let events: Value = client
        .get(format!("{mount}/events"))
        .bearer_auth(manager)
        .query(&[("channel", CHANNEL), ("last", "100")])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let events = events["events"].as_array().context("workflow task events")?;
    for (kind, expected) in [("task.created", SOLVER), ("task.assigned", REVIEWER)] {
        assert!(events.iter().any(|event| {
            event["type"] == kind && event["message"]["id"] == id && event["payload"]["for"] == expected
        }));
    }
    Ok(())
}
