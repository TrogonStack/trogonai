#[test]
fn backend_failure_is_not_an_expected_policy_refusal() {
    let response = super::GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Backend {
        message: "synthetic backend failure".to_owned(),
    });
    assert!(matches!(
        super::classify_broker_response(response),
        Err(super::DevError::BrokerBackend)
    ));
}

#[test]
fn only_unauthorized_is_expected_policy_refusal() {
    let response = super::GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Unauthorized {
        reason: "synthetic refusal".to_owned(),
    });
    assert!(matches!(
        super::classify_broker_response(response),
        Err(super::DevError::BrokerRefused)
    ));
}

#[tokio::test]
async fn broker_readiness_and_refusal_contract_over_nats() -> anyhow::Result<()> {
    fn backend() -> super::GetAccountLimitsResponse {
        super::GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Backend {
            message: "synthetic backend failure".to_owned(),
        })
    }

    fn limits() -> super::GetAccountLimitsResponse {
        super::GetAccountLimitsResponse::Limits {
            limits: trogon_sandbox_contract::AccountLimits {
                active_leases: 0,
                max_active_leases: 1,
                cpu_seconds_used: 0,
                cpu_seconds_cap: 1,
                wall_seconds_used: 0,
                wall_seconds_cap: 1,
                max_cpu_seconds_per_request: 1,
                max_memory_mib_per_request: 128,
                per_tag: None,
            },
        }
    }

    async fn broker_probe(
        client: &super::Client,
        responses: Vec<super::GetAccountLimitsResponse>,
        timeout: std::time::Duration,
        probe: super::BrokerProbe,
        response_delay: std::time::Duration,
    ) -> anyhow::Result<(Result<(), super::DevError>, usize)> {
        let mut requests = client.subscribe(super::TENANT_LIMITS_REQUEST).await?;
        trogon_nats::test_support::confirm_subscribed(client).await?;
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = count.clone();
        let responder = client.clone();
        let tenant = super::TenantId::new("fixture-regression")?;
        let token = super::generate_api_key()?;
        let task = tokio::spawn(async move {
            while let Some(message) = futures::StreamExt::next(&mut requests).await {
                let index = observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let response = &responses[index.min(responses.len() - 1)];
                tokio::time::sleep(response_delay).await;
                responder
                    .publish(
                        message
                            .reply
                            .ok_or_else(|| anyhow::anyhow!("fixture request missing reply"))?,
                        serde_json::to_vec(response)?.into(),
                    )
                    .await?;
            }
            anyhow::Ok(())
        });
        let result = super::wait_for_broker(client, &tenant, timeout, Some(&token), probe).await;
        task.abort();
        match task.await {
            Ok(result) => result?,
            Err(error) if error.is_cancelled() => {}
            Err(error) => return Err(error.into()),
        }
        Ok((result, count.load(std::sync::atomic::Ordering::SeqCst)))
    }

    let server = trogon_nats::test_support::JetStreamTestServer::start().await;
    let client = server.client().await;
    let (result, count) = broker_probe(
        &client,
        vec![backend(), limits()],
        std::time::Duration::from_secs(2),
        super::BrokerProbe::AuthenticatedReadiness,
        std::time::Duration::ZERO,
    )
    .await?;
    assert!(result.is_ok(), "transient backend response prevented readiness");
    assert_eq!(count, 2);

    for response_delay in [std::time::Duration::ZERO, std::time::Duration::from_millis(300)] {
        let started = std::time::Instant::now();
        let (result, count) = broker_probe(
            &client,
            vec![backend()],
            std::time::Duration::from_millis(250),
            super::BrokerProbe::AuthenticatedReadiness,
            response_delay,
        )
        .await?;
        assert!(matches!(result, Err(super::DevError::BrokerDeadline)));
        assert!(count <= 3);
        assert!(started.elapsed() >= std::time::Duration::from_millis(250));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    let (result, count) = broker_probe(
        &client,
        vec![backend(), limits()],
        std::time::Duration::from_secs(2),
        super::BrokerProbe::ExpectedRefusal,
        std::time::Duration::ZERO,
    )
    .await?;
    assert!(matches!(result, Err(super::DevError::BrokerBackend)));
    assert_eq!(count, 1);
    for probe in [
        super::BrokerProbe::AuthenticatedReadiness,
        super::BrokerProbe::ExpectedRefusal,
    ] {
        let refusal = super::GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Unauthorized {
            reason: "synthetic refusal".to_owned(),
        });
        let (result, count) = broker_probe(
            &client,
            vec![refusal, limits()],
            std::time::Duration::from_secs(2),
            probe,
            std::time::Duration::ZERO,
        )
        .await?;
        assert!(matches!(result, Err(super::DevError::BrokerRefused)));
        assert_eq!(count, 1);
    }
    Ok(())
}
