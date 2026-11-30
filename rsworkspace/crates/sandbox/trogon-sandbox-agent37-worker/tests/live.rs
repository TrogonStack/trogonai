mod support;

use std::time::Duration;

use serde_json::json;
use support::{Boxed, TestResult, request};
use trogon_sandbox_agent37_worker::{
    Agent37Api, Agent37ApiKey, Agent37Config, Agent37ConfigParts, Agent37Endpoint, Agent37Provider, Agent37Template,
};
use trogon_sandbox_contract::{LeaseId, RunCommandRequest};
use trogon_sandbox_protocol::Provider;
use trogon_std::env::{ReadEnv, SystemEnv};

fn variable(name: &str) -> Boxed<String> {
    Ok(SystemEnv.var(name).map_err(|_| format!("{name} must be set"))?)
}

#[tokio::test]
#[ignore = "needs a real Agent37 account: set TROGON_SANDBOX_AGENT37_LIVE_TEST=1 and AGENT37_API_KEY"]
async fn lease_run_and_release_against_the_real_api() -> TestResult {
    if SystemEnv.var("TROGON_SANDBOX_AGENT37_LIVE_TEST").as_deref() != Ok("1") {
        return Ok(());
    }
    let template = variable("TROGON_SANDBOX_AGENT37_TEMPLATE")?;
    let api = Agent37Api::new(
        Agent37Endpoint::parse("https://api.agent37.com")?,
        Agent37ApiKey::new(&variable("AGENT37_API_KEY")?)?,
    )?;
    let dir = tempfile::tempdir()?;
    let config = Agent37Config::new(Agent37ConfigParts {
        template: Agent37Template::new(template.clone())?,
        state_dir: dir.path().join("state"),
        boot_timeout: Duration::from_secs(300),
        max_leases: 1,
    })?;
    let provider = Agent37Provider::new(api, config)?;
    let mut wire = serde_json::to_value(request()?)?;
    wire["spec"]["image"]["reference"]["repository"] = json!(template);
    let lease = LeaseId::new("live-1");
    provider.lease(&serde_json::from_value(wire)?, &lease).await?;
    let run: RunCommandRequest =
        serde_json::from_value(json!({"lease_id": lease.as_str(), "command": ["echo", "hi"], "timeout_seconds": 30}))?;
    let output = provider.run_command(&run).await;
    provider.cancel(&lease).await?;
    assert_eq!(output?.stdout, b"hi\n");
    Ok(())
}
