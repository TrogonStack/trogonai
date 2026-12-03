use super::*;

#[tokio::test]
async fn reconnect_preserves_explicit_software_emulation() -> TestResult {
    use trogon_sandbox_contract::{GuestArchitecture, GuestExecutionMode, GuestOs, GuestTarget};
    let guest = GuestTarget {
        os: GuestOs::Darwin,
        architecture: GuestArchitecture::Arm64,
        execution_mode: Some(GuestExecutionMode::Emulated),
        accelerator: None,
    };
    let mut request = make_request(vec![ProviderKind::DarwinVm])?;
    request.name = Some(LeaseName::new("software-only")?);
    let core = make_core(mock_provider_response()?)?;
    let mut record = running_source_record(&request.tenant, &LeaseId::new("software-runtime"))?;
    record.spec = with_spec_parts(record.spec, |parts| parts.platform.guest = Some(guest))?;
    record.provider = ProviderKind::DarwinVm;
    core.active_leases.put(&record).await?;
    core.named_leases
        .set(&request.tenant, "software-only", &record.lease_id)
        .await?;
    for desired in [
        None,
        Some(GuestTarget {
            execution_mode: None,
            ..guest
        }),
        Some(GuestTarget {
            execution_mode: Some(GuestExecutionMode::Native),
            ..guest
        }),
        Some(GuestTarget {
            execution_mode: Some(GuestExecutionMode::Wasm),
            ..guest
        }),
        Some(guest),
    ] {
        let req = edit_request_spec(request.clone(), |parts| parts.platform.guest = desired)?;
        let response = core.handle_lease_request(req).await;
        if desired == Some(guest) {
            assert!(matches!(response, LeaseResponse::Granted(grant) if grant.lease_id == record.lease_id));
        } else {
            assert!(matches!(
                response,
                LeaseResponse::Denied(LeaseError::InvalidSpec { .. })
            ));
        }
    }
    Ok(())
}
