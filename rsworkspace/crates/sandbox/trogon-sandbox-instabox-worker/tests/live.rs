mod support;

use std::env::VarError;
use std::path::PathBuf;
use std::time::Duration;

use support::{Boxed, TestResult, request};
use trogon_sandbox_contract::{
    CancelIntent, CommandExecution, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId,
    OciImageRef, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    RunCommandRequest, SandboxImage, SandboxSpec,
};
use trogon_sandbox_instabox_worker::{
    InstaboxApi, InstaboxApiKey, InstaboxConfig, InstaboxConfigParts, InstaboxEndpoint, InstaboxProvider,
    InstaboxTemplate,
};
use trogon_std::env::{ReadEnv, SystemEnv};

fn variable(name: &str) -> Boxed<String> {
    match SystemEnv.var(name) {
        Ok(value) => Ok(value),
        Err(error @ VarError::NotPresent) => {
            Err(anyhow::Error::new(error).context(format!("{name} must be set")).into())
        }
        Err(VarError::NotUnicode(_)) => Err(format!("{name} must contain valid Unicode").into()),
    }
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
    if SystemEnv.var("TROGON_SANDBOX_INSTABOX_LIVE_RECOVER_ONLY").as_deref() == Ok("1") {
        provider.shutdown().await?;
        return Ok(());
    }
    // A previous run with this state directory may have been cancelled after
    // creating its machine, so recover before doing anything else.
    provider.recover().await?;
    let mut request = request()?;
    let mut spec = request.spec.into_parts();
    spec.image = SandboxImage::Registry {
        reference: OciImageRef {
            registry: String::new(),
            repository: template,
            tag: None,
            digest: None,
        },
        pull_secret: None,
    };
    request.spec = SandboxSpec::new(spec)?;
    let lease = LeaseId::new("live-1");
    let target = DispatchTarget {
        worker_id: provider.dispatch_ledger().worker_id().clone(),
        attempt_id: DispatchAttemptId::new(uuid::Uuid::new_v4().simple().to_string())?,
        epoch: Some(LeaseEpoch::FIRST),
    };
    provider
        .lease_dispatch(&ProviderDispatchPayload {
            lease_id: lease.clone(),
            request,
            correlation_id: None,
            resolved_drives: Vec::new(),
            target: Some(target.clone()),
        })
        .await?;
    let run = RunCommandRequest {
        lease_id: lease.clone(),
        command: vec!["echo".into(), "hi".into()],
        cwd: None,
        env: Default::default(),
        timeout_seconds: 30,
        stream_output: Default::default(),
        run_as_user: None,
        output_retention: Default::default(),
        max_output_bytes: None,
        redact_values: Default::default(),
        launch_key: None,
        require_launch_cancellation: Default::default(),
        execution: CommandExecution::Attached,
    };
    let output = provider.run_command(&run).await;
    let cleanup = provider
        .cleanup_dispatch(&ProviderCleanupRequest {
            identity: LeaseAttemptIdentity {
                lease_id: lease,
                provider: ProviderKind::Instabox,
                target,
            },
            intent: CancelIntent::Purge,
        })
        .await;
    if let ProviderCleanupResponse::Failed { message, .. } = cleanup {
        return Err(message.into());
    }
    assert_eq!(output?.stdout, b"hi\n");
    Ok(())
}
