use super::vercel_schemas_tests::Fixture;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const CHANNEL: &str = "support/slack";
const CHILD: &str = "support/slack/child";
const SIBLING: &str = "support/other";
const OTHER_WORKLOAD: &str = "vercel:project:prj_boardconformance:preview";

struct Native {
    fixture: Fixture,
    http: Client,
    board_url: String,
}

impl Native {
    async fn start() -> anyhow::Result<Self> {
        let fixture = Fixture::start().await?;
        let origin = fixture.mount.strip_suffix("/compat/vercel").unwrap();
        let board_url = format!("{origin}/v1alpha1/boards/{}", fixture.board);
        let native = Self {
            fixture,
            http: Client::new(),
            board_url,
        };
        for channel in [CHANNEL, CHILD, SIBLING] {
            native
                .mutate(
                    &native.fixture.auth.owner,
                    json!({"createChannel": channel}),
                    StatusCode::OK,
                )
                .await?;
        }
        native
            .grant(
                "owner-exact-channel",
                CHANNEL,
                json!({"person": "owner"}),
                &["PERMISSION_READ", "PERMISSION_MANAGE"],
            )
            .await?;
        for (id, grantee) in [
            ("machine", json!({"workload": "machine"})),
            ("other", json!({"workload": OTHER_WORKLOAD})),
            ("person", json!({"person": "observer"})),
        ] {
            for (index, channel) in [CHANNEL, CHILD, SIBLING].into_iter().enumerate() {
                native
                    .grant(
                        &format!("{id}-{index}"),
                        channel,
                        grantee.clone(),
                        &["PERMISSION_READ", "PERMISSION_POST"],
                    )
                    .await?;
            }
        }
        Ok(native)
    }

    async fn mutate(&self, token: &str, action: Value, expected: StatusCode) -> anyhow::Result<Value> {
        let response = self
            .http
            .post(format!("{}:mutate", self.board_url))
            .bearer_auth(token)
            .json(&action)
            .send()
            .await?;
        let status = response.status();
        let body: Value = response.json().await?;
        assert_eq!(status, expected, "native mutation {action} response: {body}");
        Ok(body)
    }

    async fn grant(&self, id: &str, channel: &str, grantee: Value, permissions: &[&str]) -> anyhow::Result<()> {
        self.mutate(
            &self.fixture.auth.owner,
            json!({"grant": {
                "id": id,
                "pattern": channel,
                "grantee": grantee,
                "permissions": permissions
            }}),
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }

    async fn explain(&self, token: &str, channel: &str, key: Option<&str>) -> anyhow::Result<Value> {
        let mut request = self
            .http
            .get(format!("{}/access:explain", self.board_url))
            .bearer_auth(token)
            .query(&[("channel", channel)]);
        if let Some(key) = key {
            request = request.query(&[("connectorKey", key)]);
        }
        let response = request.send().await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(response.json().await?)
    }
}

fn set_sync(channel: &str, workload: &str, key: &str, enabled: bool) -> Value {
    json!({"setConnectorSync": {
        "channel": channel,
        "workloadId": workload,
        "key": key,
        "enabled": enabled
    }})
}

#[tokio::test]
async fn native_sync_requires_exact_opt_in_and_current_read_post() -> anyhow::Result<()> {
    let native = Native::start().await?;
    let machine = native.fixture.auth.machine_credential();
    let owner = &native.fixture.auth.owner;
    let before = native.explain(&machine, CHANNEL, Some("slack")).await?;
    assert_eq!(before["canSync"], false);
    for permission in ["PERMISSION_READ", "PERMISSION_POST"] {
        assert!(before["permissions"].as_array().unwrap().contains(&json!(permission)));
    }

    native
        .mutate(owner, set_sync(CHANNEL, "machine", "slack", true), StatusCode::OK)
        .await?;
    native
        .grant(
            "observer-board-manager",
            "*",
            json!({"person": "observer"}),
            &["PERMISSION_READ", "PERMISSION_MANAGE"],
        )
        .await?;
    for (token, visible) in [(owner, true), (&native.fixture.auth.observer, false)] {
        let audit: Value = native
            .http
            .post(format!("{}/events:read", native.board_url))
            .bearer_auth(token)
            .json(&json!({"filter":{"kinds":["connector.sync_changed"]},"limit":1}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(audit["events"][0]["kind"] == "connector.sync_changed", visible);
    }
    assert_eq!(native.explain(&machine, CHANNEL, Some("slack")).await?["canSync"], true);
    for (token, channel, key) in [
        (owner.clone(), CHANNEL, "slack"),
        (native.fixture.auth.observer.clone(), CHANNEL, "slack"),
        (native.fixture.auth.project_credential("preview"), CHANNEL, "slack"),
        (machine.clone(), CHANNEL, "other"),
        (machine.clone(), CHILD, "slack"),
        (machine.clone(), SIBLING, "slack"),
    ] {
        assert_eq!(
            native.explain(&token, channel, Some(key)).await?["canSync"],
            false,
            "sync must remain scoped to the opted-in workload, channel, and key"
        );
    }
    assert!(native.explain(&machine, CHANNEL, None).await?.get("canSync").is_none());

    native
        .mutate(owner, json!({"revokeGrantId": "machine-0"}), StatusCode::OK)
        .await?;
    native
        .grant(
            "machine-read",
            CHANNEL,
            json!({"workload": "machine"}),
            &["PERMISSION_READ"],
        )
        .await?;
    assert_eq!(
        native.explain(&machine, CHANNEL, Some("slack")).await?["canSync"],
        false
    );
    native
        .mutate(owner, json!({"revokeGrantId": "machine-read"}), StatusCode::OK)
        .await?;
    native
        .grant(
            "machine-post",
            CHANNEL,
            json!({"workload": "machine"}),
            &["PERMISSION_POST"],
        )
        .await?;
    assert_eq!(
        native.explain(&machine, CHANNEL, Some("slack")).await?["canSync"],
        false
    );
    native
        .mutate(owner, json!({"revokeGrantId": "machine-post"}), StatusCode::OK)
        .await?;
    native
        .grant(
            "machine-restored",
            CHANNEL,
            json!({"workload": "machine"}),
            &["PERMISSION_READ", "PERMISSION_POST"],
        )
        .await?;
    assert_eq!(native.explain(&machine, CHANNEL, Some("slack")).await?["canSync"], true);
    native
        .mutate(owner, set_sync(CHANNEL, "machine", "slack", false), StatusCode::OK)
        .await?;
    assert_eq!(
        native.explain(&machine, CHANNEL, Some("slack")).await?["canSync"],
        false
    );
    let after = native.explain(&machine, CHANNEL, None).await?;
    for permission in ["PERMISSION_READ", "PERMISSION_POST"] {
        assert!(after["permissions"].as_array().unwrap().contains(&json!(permission)));
    }
    Ok(())
}

#[tokio::test]
async fn native_sync_mutation_requires_person_manager_and_verified_exact_target() -> anyhow::Result<()> {
    let native = Native::start().await?;
    for token in [
        native.fixture.auth.observer.clone(),
        native.fixture.auth.machine_credential(),
    ] {
        for workload in ["machine", "unknown-workload"] {
            native
                .mutate(
                    &token,
                    set_sync(CHANNEL, workload, "slack", true),
                    StatusCode::FORBIDDEN,
                )
                .await?;
        }
    }
    for (channel, workload, key) in [
        (CHANNEL, "unknown-workload", "slack"),
        (CHANNEL, "owner", "slack"),
        ("*", "machine", "slack"),
        ("support/*", "machine", "slack"),
        (CHANNEL, "machine", ""),
    ] {
        native
            .mutate(
                &native.fixture.auth.owner,
                set_sync(channel, workload, key, true),
                StatusCode::BAD_REQUEST,
            )
            .await?;
    }
    Ok(())
}
