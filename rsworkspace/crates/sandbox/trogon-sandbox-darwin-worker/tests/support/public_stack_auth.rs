use super::nats_role_fixture;
use anyhow::{Context, Result, ensure};
use async_nats::{Client, HeaderMap, client::RequestErrorKind};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, SystemTime},
};
use tokio::process::{Child, Command};
use trogon_sandbox_auth::{ApiKeyRecord, BearerToken, NatsKvApiKeyStore};
use trogon_sandbox_contract::{GetAccountLimitsRequest, GetAccountLimitsResponse, ServiceAccountId, TenantId};
use trogon_sandbox_dev::{DevError, generate_api_key};
use trogon_sandbox_protocol::subjects::TENANT_LIMITS_REQUEST;
use trogon_std::env::{ReadEnv as _, SystemEnv};

pub async fn start(
    address: &str,
    client: &Client,
    tenant: &TenantId,
    signing_seed: &[u8; 32],
    terminal_trust_file: &Path,
    bin_dir: &Path,
) -> Result<(Child, BearerToken)> {
    let api_key = generate_api_key()?;
    register_api_key(client, tenant, &api_key).await?;
    let mut broker = Command::new(bin_dir.join("trogon-sandbox-broker"));
    nats_role_fixture::isolate(&mut broker)?;
    match (
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT"),
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_TOKEN"),
    ) {
        (Some(endpoint), Some(token)) => {
            broker
                .env("SANDBOX_AUTHZ_ENFORCE", "true")
                .env("SPICEDB_ENDPOINT", endpoint)
                .env("SPICEDB_TOKEN", token)
                .env("SANDBOX_SPICEDB_TENANT_RESOURCE_TYPE", "sandbox_tenant");
        }
        (None, None) => {
            broker.env("SANDBOX_AUTHZ_ENFORCE", "false");
        }
        _ => anyhow::bail!("the SpiceDB test fixture requires both an endpoint and a token"),
    }
    broker
        .kill_on_drop(true)
        .env(
            "NATS_URL",
            nats_role_fixture::url(address, nats_role_fixture::Role::Broker)?.as_str(),
        )
        .env("SANDBOX_INSECURE_DEV", "false")
        .env("SANDBOX_ENFORCE_IMAGE_ALLOWLIST", "true")
        .env("SANDBOX_TERMINAL_TRUST_FILE", terminal_trust_file)
        .env("SANDBOX_ALLOW_NO_TTL_LEASES", "true")
        .env("SANDBOX_ENFORCE_WORKER_REGISTRY", "true")
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .env("SANDBOX_QUOTA_BACKEND", "nats-kv")
        .env("SANDBOX_IDEMPOTENCY_BACKEND", "nats-kv")
        .env("SANDBOX_JETSTREAM_REPLICAS", "1")
        .env("SANDBOX_DISPATCH_SIGNING_KEY_ID", "worker-test")
        .env("SANDBOX_DISPATCH_SIGNING_KEY", STANDARD.encode(signing_seed));
    let broker = broker
        .spawn()
        .context("build trogon-sandbox-broker before the public SDK acceptance test")?;
    wait_for_broker(
        client,
        tenant,
        Duration::from_secs(60),
        Some(&api_key),
        BrokerProbe::AuthenticatedReadiness,
    )
    .await?;
    if SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT").is_some() {
        ensure!(
            matches!(
                wait_for_broker(
                    client,
                    tenant,
                    Duration::from_secs(5),
                    None,
                    BrokerProbe::ExpectedRefusal
                )
                .await,
                Err(DevError::BrokerRefused)
            ),
            "the authorization fixture must refuse an anonymous tenant request"
        );
        let ungranted_tenant = TenantId::new("transport-ungranted")?;
        let ungranted_key = generate_api_key()?;
        register_api_key(client, &ungranted_tenant, &ungranted_key).await?;
        ensure!(
            matches!(
                wait_for_broker(
                    client,
                    &ungranted_tenant,
                    Duration::from_secs(5),
                    Some(&ungranted_key),
                    BrokerProbe::ExpectedRefusal
                )
                .await,
                Err(DevError::BrokerRefused)
            ),
            "the authorization fixture must refuse a valid principal without a tenant grant"
        );
    }
    Ok((broker, api_key))
}

async fn register_api_key(client: &Client, tenant: &TenantId, token: &BearerToken) -> Result<(), DevError> {
    let store = NatsKvApiKeyStore::new(async_nats::jetstream::new(client.clone()))
        .await
        .map_err(DevError::RegisterApiKey)?;
    let record = ApiKeyRecord::new(
        tenant.clone(),
        ServiceAccountId::new("dev"),
        "trogon-sandbox-dev",
        SystemTime::now(),
    );
    let bytes = serde_json::to_vec(&record).map_err(DevError::EncodeApiKey)?;
    store
        .kv()
        .put(token.hash().as_str(), bytes.into())
        .await
        .map_err(DevError::StoreApiKey)?;
    Ok(())
}

#[derive(Clone, Copy)]
enum BrokerProbe {
    AuthenticatedReadiness,
    ExpectedRefusal,
}

async fn wait_for_broker(
    client: &Client,
    tenant: &TenantId,
    timeout: Duration,
    token: Option<&BearerToken>,
    probe: BrokerProbe,
) -> Result<(), DevError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut headers = HeaderMap::new();
    if let Some(token) = token {
        headers.insert("Authorization", format!("Bearer {}", token.expose_secret()).as_str());
    }
    let payload: Bytes = serde_json::to_vec(&GetAccountLimitsRequest { tenant: tenant.clone() })
        .map_err(DevError::EncodeBrokerRequest)?
        .into();
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(DevError::BrokerDeadline);
        }
        let reply = tokio::time::timeout_at(
            deadline,
            client.request_with_headers(TENANT_LIMITS_REQUEST, headers.clone(), payload.clone()),
        )
        .await
        .map_err(|_| DevError::BrokerDeadline)?;
        match reply {
            Ok(reply) => {
                let response = serde_json::from_slice::<GetAccountLimitsResponse>(&reply.payload)
                    .map_err(DevError::InvalidBrokerResponse)?;
                if !matches!(
                    (probe, &response),
                    (
                        BrokerProbe::AuthenticatedReadiness,
                        GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Backend { .. })
                    )
                ) {
                    return classify_broker_response(response);
                }
                tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(100))).await;
            }
            Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(100))).await;
            }
            Err(error) => return Err(DevError::BrokerRequest(error)),
        }
    }
}

pub async fn preflight_only(dir: &Path) -> Result<()> {
    ensure!(
        nats_role_fixture::enabled()?,
        "auth preflight requires configured NATS roles"
    );
    ensure!(
        SystemEnv.var_os("TROGON_SANDBOX_TEST_SPICEDB_ENDPOINT").is_some(),
        "auth preflight requires SpiceDB"
    );
    let server = nats_role_fixture::start(dir).await?;
    super::capture_fixture_custody(&server).await?;
    super::qualify_fixture(&server).await?;
    let client = server.client().await;
    let tenant = TenantId::new("transport")?;
    let bin_dir = SystemEnv
        .var_os("TROGON_SANDBOX_TEST_BIN_DIR")
        .context("auth preflight requires pinned binaries")?;
    let mut seed = [0; 32];
    getrandom::fill(&mut seed)?;
    let (_, public_key) = trogon_sandbox_protocol::DispatchSigner::generate_keypair_b64();
    let trust = dir.join("auth-preflight-trust.json");
    std::fs::write(
        &trust,
        serde_json::to_vec(&json!({"deployment":"worker-test","workers":{"transport-worker":[public_key]}}))?,
    )?;
    let (mut broker, _) = start(server.address(), &client, &tenant, &seed, &trust, Path::new(&bin_dir)).await?;
    broker.kill().await?;
    Ok(())
}

fn classify_broker_response(response: GetAccountLimitsResponse) -> Result<(), DevError> {
    match response {
        GetAccountLimitsResponse::Limits { .. } => Ok(()),
        GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Unauthorized { .. }) => {
            Err(DevError::BrokerRefused)
        }
        GetAccountLimitsResponse::Denied(_) => Err(DevError::BrokerBackend),
    }
}

#[cfg(test)]
#[path = "public_stack_auth/tests.rs"]
mod regression_tests;
