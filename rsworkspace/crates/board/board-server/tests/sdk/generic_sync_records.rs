use anyhow::Context;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};

use super::vercel_schemas_tests::Fixture;

const CHANNEL: &str = "support/generic-sync";
const KEY: &str = "generic-records";

struct Connector {
    fixture: Fixture,
    http: Client,
    token: String,
    mutate_url: String,
}

impl Connector {
    async fn start() -> anyhow::Result<Self> {
        let fixture = Fixture::start().await?;
        let origin = fixture.mount.strip_suffix("/compat/vercel").context("native origin")?;
        let connector = Self {
            mutate_url: format!("{origin}/v1/boards/{}:mutate", fixture.board),
            token: fixture.auth.machine_credential(),
            fixture,
            http: Client::new(),
        };
        connector.mutate(json!({"createChannel":CHANNEL})).await?;
        for (id, grantee, permissions) in [
            (
                "generic-manager",
                json!({"person":"owner"}),
                vec!["PERMISSION_READ", "PERMISSION_POST", "PERMISSION_MANAGE"],
            ),
            (
                "generic-worker",
                json!({"workload":"machine"}),
                vec!["PERMISSION_READ", "PERMISSION_POST"],
            ),
        ] {
            connector
                .mutate(json!({"grant":{
                    "id":id,"pattern":CHANNEL,"grantee":grantee,"permissions":permissions
                }}))
                .await?;
        }
        connector.opt_in(true).await?;
        Ok(connector)
    }

    async fn mutate(&self, body: Value) -> anyhow::Result<()> {
        self.http
            .post(&self.mutate_url)
            .bearer_auth(&self.fixture.auth.owner)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    async fn opt_in(&self, enabled: bool) -> anyhow::Result<()> {
        self.mutate(json!({"setConnectorSync":{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":enabled
        }}))
        .await
    }

    fn register(&self, token: &str, key: &str, platform: &str) -> RequestBuilder {
        self.http
            .post(format!("{}/watchers", self.fixture.mount))
            .bearer_auth(token)
            .json(&json!({"watch":{},"sync":[{"key":key,"platform":platform}]}))
    }
}

#[tokio::test]
async fn generic_platform_registration_keeps_exact_workload_opt_in_and_current_authority() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    for platform in ["github", "linear", "another-provider"] {
        let response = connector.register(&connector.token, KEY, platform).send().await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "an opted-in workload may register a generic platform: {}",
            response.text().await?
        );
        let registrations: Value = connector
            .http
            .get(format!("{}/watchers", connector.fixture.mount))
            .bearer_auth(&connector.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(
            registrations["watchers"][0]["sync"],
            json!([{"key":KEY,"platform":platform}])
        );
    }
    for request in [
        connector.register(&connector.fixture.auth.owner, KEY, "github"),
        connector.register(&connector.fixture.auth.project_credential("preview"), KEY, "github"),
        connector.register(&connector.token, "another-key", "github"),
        connector
            .register(&connector.token, KEY, "github")
            .header("x-board-can", format!("{CHANNEL}=all")),
    ] {
        assert_eq!(request.send().await?.status(), StatusCode::FORBIDDEN);
    }
    for platform in [String::new(), "x".repeat(65)] {
        assert_eq!(
            connector
                .register(&connector.token, KEY, &platform)
                .send()
                .await?
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    connector.opt_in(false).await?;
    assert_eq!(
        connector
            .register(&connector.token, KEY, "github")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}
