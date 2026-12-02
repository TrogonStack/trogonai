mod support;

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use support::{Boxed, TestResult, request};
use trogon_sandbox_contract::{LeaseId, RunCommandRequest};
use trogon_sandbox_instabox_worker::{
    InstaboxApi, InstaboxApiKey, InstaboxConfig, InstaboxConfigParts, InstaboxEndpoint, InstaboxProvider,
    InstaboxTemplate,
};
use trogon_sandbox_protocol::Provider;
use trogon_std::env::{ReadEnv, SystemEnv};

fn variable(name: &str) -> Boxed<String> {
    Ok(SystemEnv.var(name).map_err(|_| format!("{name} must be set"))?)
}

fn state_dir() -> PathBuf {
    SystemEnv
        .var("TROGON_SANDBOX_INSTABOX_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("trogon-sandbox-instabox-live"))
}

fn provider(template: String) -> Boxed<InstaboxProvider> {
    let api = InstaboxApi::new(
        InstaboxEndpoint::parse("https://api.instabox.sh")?,
        InstaboxApiKey::new(&variable("INSTABOX_API_KEY")?)?,
    )?;
    let config = InstaboxConfig::new(InstaboxConfigParts {
        template: InstaboxTemplate::new(template)?,
        state_dir: state_dir(),
        boot_timeout: Duration::from_secs(300),
        max_leases: 1,
    })?;
    Ok(InstaboxProvider::new(api, config)?)
}

#[tokio::test]
#[ignore = "needs a real InstaBox account: set TROGON_SANDBOX_INSTABOX_LIVE_TEST=1, INSTABOX_API_KEY and TROGON_SANDBOX_INSTABOX_TEMPLATE; set TROGON_SANDBOX_INSTABOX_LIVE_RECOVER_ONLY=1 to clean up a previous run"]
async fn lease_run_and_release_against_the_real_api() -> TestResult {
    if SystemEnv.var("TROGON_SANDBOX_INSTABOX_LIVE_TEST").as_deref() != Ok("1") {
        return Ok(());
    }
    let template = variable("TROGON_SANDBOX_INSTABOX_TEMPLATE")?;
    let provider = provider(template.clone())?;
    // A previous run with this state directory may have been cancelled after
    // creating its machine, so recover before doing anything else.
    provider.recover().await?;
    if SystemEnv.var("TROGON_SANDBOX_INSTABOX_LIVE_RECOVER_ONLY").as_deref() == Ok("1") {
        return Ok(());
    }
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
