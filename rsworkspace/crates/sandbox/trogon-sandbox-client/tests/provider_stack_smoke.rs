//! Provider-agnostic lease, run and release against a live stack.
//!
//! `SANDBOX_SMOKE_PROVIDER` names the provider in its wire spelling (`daytona`, `modal`, `local_docker`, ...). The
//! test fails when it is unset, so a misconfigured scheduled job cannot pass by skipping. `SANDBOX_SMOKE_IMAGE`
//! overrides the image (default `alpine:3.20`). `SANDBOX_SMOKE_MEMORY_MIB` overrides the memory request (default 128).
//! Set `SANDBOX_SMOKE_DISK_SUSPEND=1` to check disk suspend and wake. See `stack_support` for how the lane finds NATS
//! and which tenant it leases under.

mod common;
mod stack_support;

use std::time::Duration;

use common::{MockBus, Reply, TestResult};
use trogon_sandbox_client::{ClientError, CommandOptions, SandboxClient};
use trogon_sandbox_contract::{
    DeleteLeaseResponse, GetOperationResponse, LeaseId, OperationId, OperationState, ProviderKind, SandboxSpec,
    SuspendLeaseResponse, SuspendLevel, SuspendRequestLevel, TenantId, WakeLeaseResponse,
};

#[tokio::test]
#[ignore = "requires a live stack and SANDBOX_SMOKE_PROVIDER naming the provider under test"]
async fn lease_run_and_release_on_the_named_provider() -> TestResult {
    let provider_name = stack_support::required_env("SANDBOX_SMOKE_PROVIDER")?;
    let provider: ProviderKind = serde_json::from_value(serde_json::Value::String(provider_name.clone()))
        .map_err(|error| format!("unknown provider {provider_name}: {error}"))?;
    let image = stack_support::env_or("SANDBOX_SMOKE_IMAGE", "alpine:3.20");
    let memory_mib = stack_support::env_or("SANDBOX_SMOKE_MEMORY_MIB", "128").parse()?;
    let tenant = stack_support::smoke_tenant()?;
    let request = stack_support::lease_request(
        tenant.clone(),
        provider,
        SandboxSpec::new(stack_support::spec_parts(
            stack_support::registry_image(&image),
            1,
            memory_mib,
        )?)?,
        300,
        &format!("live-{provider_name}"),
    )?;

    let client = stack_support::connect().await?;
    let granted = client.lease(&request, Duration::from_secs(180)).await?;

    let options = CommandOptions {
        timeout_seconds: 60,
        ..CommandOptions::default()
    };
    let exercised: TestResult = async {
        if granted.provider != provider {
            return Err("the broker granted a lease on a different provider".into());
        }

        let output = client
            .run_command(
                &granted.lease_id,
                vec!["echo".to_string(), "live-ok".to_string()],
                options.clone(),
            )
            .await?;
        if output.exit_code != 0 || !stack_support::stdout(&output).contains("live-ok") {
            return Err("sandbox did not return the expected command output".into());
        }

        if stack_support::var("SANDBOX_SMOKE_DISK_SUSPEND").as_deref() == Ok("1") {
            let lease_id = &granted.lease_id;
            let write = client
                .run_command(
                    lease_id,
                    stack_support::sh("printf disk-ok > \"$HOME/.trogon-disk-smoke\""),
                    options.clone(),
                )
                .await?;
            if write.exit_code != 0 {
                return Err("could not write the disk fixture".into());
            }
            let suspended = client
                .suspend_lease(tenant.clone(), lease_id, SuspendRequestLevel::Disk, Some(90))
                .await?;
            if !matches!(
                suspended,
                SuspendLeaseResponse::Suspended {
                    level: SuspendLevel::Disk,
                    ..
                }
            ) {
                return Err("the lease did not suspend to disk".into());
            }
            if !matches!(
                client.wake_lease(tenant.clone(), lease_id).await?,
                WakeLeaseResponse::Woken { .. }
            ) {
                return Err("the lease did not wake".into());
            }
            let read = client
                .run_command(lease_id, stack_support::sh("cat \"$HOME/.trogon-disk-smoke\""), options)
                .await?;
            if read.exit_code != 0 || stack_support::stdout(&read) != "disk-ok" {
                return Err("the disk fixture did not survive suspend and wake".into());
            }
        }
        Ok(())
    }
    .await;

    let cleanup = release(&client, tenant, &granted.lease_id).await;
    match (exercised, cleanup) {
        (Ok(()), cleanup) => cleanup,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => {
            Err(format!("Sandbox smoke failed ({error}). Release also failed ({cleanup}).").into())
        }
    }
}

#[tokio::test]
async fn release_retries_the_same_delete_when_the_broker_did_not_record_it() -> TestResult {
    let bus = MockBus::scripted(vec![
        Reply::Timeout,
        Reply::json(&GetOperationResponse::NotFound)?,
        Reply::json(&DeleteLeaseResponse::Deleted { operation_id: None })?,
    ]);
    let log = bus.log();
    release(&bus.into_client(), common::tenant()?, &common::lease_id()).await?;

    let calls = log.all();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].subject, calls[2].subject);
    assert_eq!(calls[0].json()?, calls[2].json()?);
    Ok(())
}

async fn release(client: &SandboxClient, tenant: TenantId, lease_id: &LeaseId) -> TestResult {
    let id = OperationId::new(stack_support::unique("live-delete"))?;
    match client
        .delete_lease_with_operation(tenant.clone(), lease_id, Some(id.clone()))
        .await
    {
        Ok(()) => return Ok(()),
        Err(ClientError::Timeout(_)) => {}
        Err(error) => return Err(error.into()),
    }
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            match client.get_operation(tenant.clone(), &id).await {
                Ok(operation) if operation.state == OperationState::Succeeded => return Ok(()),
                Ok(operation) if operation.state.is_terminal() => {
                    return Err(format!("Release did not succeed ({:?}).", operation.state).into());
                }
                Ok(_) => {}
                Err(ClientError::Denied(trogon_sandbox_contract::LeaseError::OperationNotFound { .. })) => match client
                    .delete_lease_with_operation(tenant.clone(), lease_id, Some(id.clone()))
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(ClientError::Timeout(_)) => {}
                    Err(error) => return Err(error.into()),
                },
                Err(error) => return Err(error.into()),
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await?
}
