use super::*;
use async_nats::jetstream::{self, Context};
use trogon_decider_nats::{ensure_bucket, ensure_stream};
use trogon_decider_runtime::EventDecodeOutcome;
use trogon_secrets_service::broker::executor_authority::history::ExecutorRegistrationEvent;
use trogonai_proto::secrets::credentials::v1alpha1::credential_subject::Subject;
use zeroize::Zeroizing;

pub(super) struct BrokerTransport {
    pub broker: Client,
    pub executor: Client,
    pub restore: Client,
    pub servers: Option<(TlsTestServer, TlsTestServer)>,
}

pub(super) struct BrokerSetup {
    pub transport: BrokerTransport,
    pub openbao: OpenBaoFixture,
    pub secret: SecretRef,
    pub owner: CredentialOwnerId,
    pub issuer: String,
    pub resource: Option<String>,
    pub authorization: BrokerAuthorization,
    pub token_endpoint: Option<TokenEndpoint>,
    pub client_id: Option<String>,
    pub grant_suffix: Option<String>,
}

pub(super) enum BrokerAuthorization {
    Enroll(Box<TokenSetPlaintext>),
    Restart,
    UseChatGpt(SystemTime),
}

impl BrokerAuthorization {
    pub(super) fn reopens(&self) -> bool {
        !matches!(self, Self::Enroll(_))
    }

    // A restart inherits its executor deadline. Only an independently
    // authorized ChatGPT operation can start another lease on an existing grant.
    fn executor_deadline(
        &self,
        previous: Option<&ExecutorRegistrationEvent>,
        target: FixtureTarget,
        tenants: &FixtureTenants,
        epoch: u64,
        now: SystemTime,
    ) -> Result<SystemTime, ()> {
        if let Some(event) = previous {
            let prior = event.registration();
            if prior.tenant_id != tenants.tenant
                || prior.tenant_account != tenants.account
                || prior.principal_id.value != SERVICE
                || prior.project_scope != executor_scope()
            {
                return Err(());
            }
        }
        let latest = now.checked_add(target.lifetime()).ok_or(())?;
        if matches!(self, Self::Enroll(_)) {
            return Ok(latest);
        }
        let Some(ExecutorRegistrationEvent::Issued(prior)) = previous else {
            return Err(());
        };
        if prior.recovery_fence != epoch {
            return Err(());
        }
        let valid = |deadline| now < deadline && deadline <= latest;
        if let Self::UseChatGpt(until) = self {
            if !matches!(target, FixtureTarget::ChatGpt) || !valid(*until) {
                return Err(());
            }
            return Ok(*until);
        }
        valid(prior.expires_at).then_some(prior.expires_at).ok_or(())
    }
}

async fn bucket(js: &Context, name: &str, reopen: bool) -> Result<jetstream::kv::Store, ()> {
    if reopen {
        let bucket = js.get_key_value(name).await.map_err(|_| ())?;
        let config = &bucket.stream.cached_info().config;
        if config.max_messages_per_subject != 1
            || config.storage != jetstream::stream::StorageType::File
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || !config.max_age.is_zero()
            || config.allow_message_ttl
        {
            return Err(());
        }
        return Ok(bucket);
    }
    ensure_bucket(
        js,
        jetstream::kv::Config {
            bucket: name.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .map_err(|_| ())
}

pub(super) struct ExecutorHistory {
    pub fence: RestoreFence,
    pub owner: JetStreamExecutorRegistrationOwner,
    pub revision: u64,
    pub epoch: u64,
    pub expires_at: SystemTime,
}

pub(super) async fn executor_history(
    js: &Context,
    restore: &Context,
    authorization: &BrokerAuthorization,
    target: FixtureTarget,
    tenants: &FixtureTenants,
) -> Result<ExecutorHistory, ()> {
    let reopen = authorization.reopens();
    const EXECUTORS: &str = "BROKER_TEST_EXECUTORS";
    const SNAPSHOTS: &str = "BROKER_TEST_EXECUTOR_SNAPSHOTS";
    let events = if reopen {
        js.get_stream(EXECUTORS).await.map_err(|_| ())?
    } else {
        ensure_stream(js, executor_registration_stream_config(EXECUTORS))
            .await
            .map_err(|_| ())?
    };
    let last = events.cached_info().state.last_sequence;
    // Each demo account is dedicated to one executor. The registration
    // revision survives withdrawal and is independent of stream positions.
    let previous = if last == 0 {
        if reopen {
            return Err(());
        }
        let authority = bucket(restore, RESTORE_FENCE_BUCKET, false).await?;
        RestoreFence::new(authority).advance().await.map_err(|_| ())?;
        None
    } else {
        let tail = trogon_decider_nats::read_stream_range(&events, last, last)
            .await
            .map_err(|_| ())?;
        let [event] = tail.as_slice() else {
            return Err(());
        };
        let EventDecodeOutcome::Decoded(event) = event.decode::<ExecutorRegistrationEvent>().map_err(|_| ())? else {
            return Err(());
        };
        Some(event)
    };
    let fence = RestoreFence::open(restore).await.map_err(|_| ())?;
    bucket(js, SNAPSHOTS, reopen).await?;
    let owner = JetStreamExecutorRegistrationOwner::open(js, EXECUTORS, SNAPSHOTS, fence.clone())
        .await
        .map_err(|_| ())?;
    let epoch = fence.current().await.map_err(|_| ())?;
    let expires_at = authorization.executor_deadline(previous.as_ref(), target, tenants, epoch, SystemTime::now())?;
    Ok(ExecutorHistory {
        fence,
        owner,
        epoch,
        expires_at,
        revision: previous.map_or(0, |event| event.registration().registration_revision),
    })
}

pub(super) struct Reopened {
    pub authority: GrantedAuthority,
    pub version: u64,
}

pub(super) async fn bind(
    js: &Context,
    history: &History,
    connection: &str,
    secret: &SecretRef,
    initial: &TokenSetRef,
    reopen: bool,
) -> Result<(LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>, Option<Reopened>), ()> {
    const OWNERS: &str = "BROKER_TEST_TOKEN_SET_OWNERS";
    bucket(js, OWNERS, reopen).await?;
    let owners = LiveTokenSetOwnerRegistry::open(js, OWNERS).await.map_err(|_| ())?;
    let snapshot = history.load(secret).await.map_err(|_| ())?;
    if !reopen {
        if snapshot.present().is_some() {
            return Err(());
        }
        let owner = LiveTokenSetOwnerReservation::new(tenant_node(), parent(), secret.clone(), initial.clone())
            .map_err(|_| ())?;
        owners.reserve(owner).await.map_err(|_| ())?;
        return Ok((owners, None));
    }
    let credential = snapshot.present().ok_or(())?;
    let current = history.admit_refresh(secret).await.map_err(|_| ())?;
    let Some(Subject::ConnectionRef(subject)) = credential.subject.subject.as_ref() else {
        return Err(());
    };
    let bundle = credential.bundle.as_option().ok_or(())?;
    if subject.connection_id.value != connection
        || subject.resource_parent.as_option() != Some(&project())
        || current.current_version.secret.as_option() != Some(secret)
        || current.bundle_generation == 0
        || current.bundle_generation != current.current_version.version
        || bundle.secret_version_ref.as_option() != Some(&current.current_version)
    {
        return Err(());
    }
    let store_ref = owners
        .resolver(history)
        .resolve(&TenantBoundSecretVersion {
            tenant_id: tenant_node(),
            resource_parent: parent(),
            secret_version: current.current_version,
        })
        .await
        .map_err(|_| ())?;
    if store_ref.locator() != initial.locator() {
        return Err(());
    }
    let authority = bundle.granted_authority.as_option().cloned().ok_or(())?;
    Ok((
        owners,
        Some(Reopened {
            authority,
            version: store_ref.version().get(),
        }),
    ))
}

async fn require_key(http: &reqwest::Client, bao: &OpenBaoFixture, name: &str, reopen: bool) -> Result<(), ()> {
    static PROVISION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = PROVISION.lock().await;
    let endpoint = format!("{}/v1", bao.address);
    let get = |path: &str| {
        http.get(format!("{endpoint}/{path}"))
            .header("X-Vault-Token", bao.admin.as_str())
    };
    let post = |path: &str| {
        http.post(format!("{endpoint}/{path}"))
            .header("X-Vault-Token", bao.admin.as_str())
    };
    let config = get("token-set-test/config/keys").send().await.map_err(|_| ())?;
    if config.status() == reqwest::StatusCode::NOT_FOUND && !reopen {
        post("sys/mounts/token-set-test")
            .json(&serde_json::json!({"type":"transit"}))
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?;
        post("token-set-test/config/keys")
            .json(&serde_json::json!({"disable_upsert":true}))
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?;
    } else {
        let config = config
            .error_for_status()
            .map_err(|_| ())?
            .json::<serde_json::Value>()
            .await
            .map_err(|_| ())?;
        if config["data"]["disable_upsert"] != true {
            return Err(());
        }
    }
    let path = format!("token-set-test/keys/{name}");
    if reopen {
        let key = get(&path)
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?
            .json::<serde_json::Value>()
            .await
            .map_err(|_| ())?;
        if key["data"]["type"] != "aes256-gcm96" || key["data"]["name"] != name {
            return Err(());
        }
    } else {
        post(&path)
            .json(&serde_json::json!({"type":"aes256-gcm96"}))
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?;
    }
    Ok(())
}

pub(super) async fn scoped_tokens(
    http: &reqwest::Client,
    bao: &OpenBaoFixture,
    initial: &TokenSetRef,
    lifetime: Duration,
    version: Option<u64>,
    durable: bool,
) -> Result<(Zeroizing<String>, Zeroizing<String>, String), ()> {
    use openbao_fixture::scoped_token_with_admin;
    let data = bao.store.token_set_data_path(initial.locator());
    let metadata = bao.store.token_set_metadata_path(initial.locator());
    let TokenSetLocator::Live { secret_ref, .. } = initial.locator() else {
        return Err(());
    };
    let key = if durable {
        format!("demo-{secret_ref}")
    } else {
        "sealing".to_owned()
    };
    require_key(http, bao, &key, version.is_some()).await?;
    if let Some(revision) = version {
        let info = http
            .get(format!("{}/v1/{metadata}", bao.address))
            .header("X-Vault-Token", bao.admin.as_str())
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())?
            .json::<serde_json::Value>()
            .await
            .map_err(|_| ())?;
        let current = &info["data"]["versions"][revision.to_string()];
        if info["data"]["current_version"] != revision
            || current["destroyed"] != false
            || current["deletion_time"] != ""
        {
            return Err(());
        }
    }
    let transit = scoped_token_with_admin(
        http,
        &bao.address,
        &bao.admin,
        lifetime,
        &format!("{key}-transit"),
        &format!(
            r#"
        path "token-set-test/config/keys" {{ capabilities = ["read"] }}
        path "token-set-test/encrypt/{key}" {{ capabilities = ["update"] }}
        path "token-set-test/decrypt/{key}" {{ capabilities = ["update"] }}
    "#
        ),
    )
    .await?;
    let store = scoped_token_with_admin(
        http,
        &bao.address,
        &bao.admin,
        lifetime,
        &format!("{key}-store"),
        &format!(
            r#"
        path "{data}" {{ capabilities = ["create", "read", "update"] }}
        path "{metadata}" {{ capabilities = ["create", "read", "update"] }}
        path "{}" {{ capabilities = ["update"] }}
    "#,
            data.replacen("/data/", "/destroy/", 1)
        ),
    )
    .await?;
    Ok((transit, store, key))
}

#[cfg(test)]
mod executor_lifetime {
    use super::*;

    const EPOCH: u64 = 3;

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(100_000)
    }

    fn prior() -> (FixtureTenants, AuthoritativeExecutorRegistration) {
        let tenants = FixtureTenants {
            tenant: tenant_node(),
            account: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        };
        let registration = AuthoritativeExecutorRegistration {
            tenant_id: tenants.tenant.clone(),
            tenant_account: tenants.account.clone(),
            principal_id: PrincipalId {
                value: SERVICE.to_owned(),
            },
            registration_revision: 7,
            recovery_fence: EPOCH,
            reply_xkey: RequesterXkey::parse(&XKey::new().public_key()).unwrap(),
            project_scope: executor_scope(),
            issued_at: now() - Duration::from_secs(3600),
            expires_at: now() - Duration::from_secs(1),
        };
        (tenants, registration)
    }

    #[test]
    fn restart_preserves_deadline_and_never_extends_expired_access() {
        let (tenants, mut previous) = prior();
        for target in [FixtureTarget::ChatGpt, FixtureTarget::OpenRouter] {
            let live = now() + Duration::from_secs(120);
            for (expires_at, expected) in [
                (now() - Duration::from_secs(1), Err(())),
                (now(), Err(())),
                (live, Ok(live)),
            ] {
                previous.expires_at = expires_at;
                let issued = ExecutorRegistrationEvent::Issued(previous.clone());
                let result =
                    BrokerAuthorization::Restart.executor_deadline(Some(&issued), target, &tenants, EPOCH, now());
                assert_eq!(result, expected);
            }
        }
    }

    #[test]
    fn only_authorized_use_can_replace_an_expired_chatgpt_executor_after_idle_time() {
        let (tenants, previous) = prior();
        let current = now() + Duration::from_secs(24 * 3600);
        let until = current + Duration::from_secs(300);
        let issued = ExecutorRegistrationEvent::Issued(previous);
        let deadline = |auth: BrokerAuthorization, at| {
            auth.executor_deadline(Some(&issued), FixtureTarget::ChatGpt, &tenants, EPOCH, at)
        };
        assert_eq!(deadline(BrokerAuthorization::Restart, current), Err(()));
        let authorized = BrokerAuthorization::UseChatGpt(until);
        assert!(authorized.reopens());
        assert_eq!(deadline(authorized, current), Ok(until));
        assert_eq!(deadline(BrokerAuthorization::UseChatGpt(until), until), Err(()));
    }

    #[test]
    fn authorized_use_requires_a_bounded_chatgpt_executor_deadline() {
        let (tenants, previous) = prior();
        let issued = ExecutorRegistrationEvent::Issued(previous);
        let max = now() + Duration::from_secs(8 * 3600);
        for until in [now() + Duration::from_secs(120), max] {
            let auth = BrokerAuthorization::UseChatGpt(until);
            assert_eq!(
                auth.executor_deadline(Some(&issued), FixtureTarget::ChatGpt, &tenants, EPOCH, now()),
                Ok(until)
            );
            assert!(
                auth.executor_deadline(Some(&issued), FixtureTarget::OpenRouter, &tenants, EPOCH, now())
                    .is_err()
            );
        }
        for until in [now() - Duration::from_secs(1), now(), max + Duration::from_nanos(1)] {
            assert!(
                BrokerAuthorization::UseChatGpt(until)
                    .executor_deadline(Some(&issued), FixtureTarget::ChatGpt, &tenants, EPOCH, now())
                    .is_err()
            );
        }
    }

    #[test]
    fn authorized_use_can_shorten_the_existing_executor_lease() {
        let (tenants, mut previous) = prior();
        previous.expires_at = now() + Duration::from_secs(3600);
        let issued = ExecutorRegistrationEvent::Issued(previous);
        let until = now() + Duration::from_secs(60);
        let auth = BrokerAuthorization::UseChatGpt(until);
        assert_eq!(
            auth.executor_deadline(Some(&issued), FixtureTarget::ChatGpt, &tenants, EPOCH, now()),
            Ok(until)
        );
    }

    #[test]
    fn authorized_use_refuses_missing_withdrawn_or_mismatched_executor_history() {
        let (tenants, previous) = prior();
        let auth = BrokerAuthorization::UseChatGpt(now() + Duration::from_secs(60));
        let check = |event: Option<&ExecutorRegistrationEvent>| {
            auth.executor_deadline(event, FixtureTarget::ChatGpt, &tenants, EPOCH, now())
        };
        assert!(check(None).is_err());
        assert!(check(Some(&ExecutorRegistrationEvent::Withdrawn(previous.clone()))).is_err());
        for mismatch in [
            AuthoritativeExecutorRegistration {
                recovery_fence: EPOCH - 1,
                ..previous.clone()
            },
            AuthoritativeExecutorRegistration {
                tenant_id: NodeId {
                    value: "other".to_owned(),
                },
                ..previous.clone()
            },
            AuthoritativeExecutorRegistration {
                tenant_account: prior().0.account,
                ..previous.clone()
            },
            AuthoritativeExecutorRegistration {
                principal_id: PrincipalId {
                    value: "other".to_owned(),
                },
                ..previous.clone()
            },
            AuthoritativeExecutorRegistration {
                project_scope: ExecutorProjectScope::AllProjects,
                ..previous
            },
        ] {
            assert!(check(Some(&ExecutorRegistrationEvent::Issued(mismatch))).is_err());
        }
    }
}
