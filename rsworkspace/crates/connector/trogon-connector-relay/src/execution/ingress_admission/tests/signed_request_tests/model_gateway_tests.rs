use super::*;

const RESPONSES: &str = "/v1/responses";
const MESSAGES: &str = "/v1/messages";
const COUNT: &str = "/v1/messages/count_tokens";
const SEED: u8 = 44;

fn principal() -> WorkloadPrincipal {
    WorkloadPrincipal {
        spiffe_id: "spiffe://example.test/gateway/replica-1".to_owned(),
        tenant: TENANT.to_owned(),
        project: CONNECTION_PROJECT.to_owned(),
        role: WorkloadRole::LlmGateway.into(),
        application_id: None,
    }
}

fn rules(paths: &[&str]) -> HttpRequestRestrictions {
    HttpRequestRestrictions {
        rules: paths
            .iter()
            .map(|path| HttpRequestRule {
                host: proxy_binding().upstream,
                methods: vec![HttpMethod::Post.into()],
                path_prefix: (*path).to_owned(),
            })
            .collect(),
    }
}

fn subject() -> PolicySubject {
    PolicySubject {
        subject: Some(policy_subject::Subject::Workload(WorkloadRole::LlmGateway.into())),
    }
}

fn gateway_terms(grant: &ConnectionGrantRef, paths: &[&str]) -> ConnectionGrantTerms {
    let mut terms = workload_terms(grant, &attested_key(SEED));
    terms.proxy_binding.as_option_mut().unwrap().transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    terms.admitting_permit_ref.as_option_mut().unwrap().subject = MessageField::some(subject());
    terms.authority_ceiling.as_option_mut().unwrap().http_requests = MessageField::some(rules(paths));
    terms.holder = Some(connection_grant_terms::Holder::Workload(Box::new(WorkloadHolder {
        principal: MessageField::some(principal()),
        purpose: WorkloadPurpose::ModelInference.into(),
        provider_account: MessageField::none(),
    })));
    terms
}

fn permission(paths: &[&str]) -> ConnectionPermissionRead {
    let mut policy = workload_permit_policy();
    let permit = &mut policy.permitted[0];
    permit.workload_purposes = vec![WorkloadPurpose::ModelInference.into()];
    permit.ceiling = MessageField::some(ConnectionCeiling {
        connector_id: MessageField::some(ConnectorId {
            value: CONNECTOR_ID.to_owned(),
        }),
        http_requests: MessageField::some(rules(paths)),
        ..Default::default()
    });
    permit_read_for_subject(Some(policy), subject())
}

fn keyring() -> ConfirmationKeyring {
    let signer = RelayConfirmationKey::from_seed([SEED; 32]).unwrap();
    ConfirmationKeyring::from_registered_jwks(TENANT, &[], [(principal(), signer.public_jwk().clone())]).unwrap()
}

fn resolver(grant: &ConnectionGrantRef, terms: ConnectionGrantTerms) -> ConnectorHttpGrantResolver<FakeGrants> {
    let bindings = vec![terms.proxy_binding.as_option().unwrap().clone()];
    ConnectorHttpGrantResolver::new(
        FakeGrants(Ok(grant_read_for(ConnectionGrantLifecycle::Activated, grant, terms))),
        bindings,
        keyring(),
    )
    .unwrap()
    .with_tenant(TENANT)
    .with_clock(Arc::new(FixedClock(1_000)))
}

#[test]
fn gateway_keys_are_scoped_to_one_tenant_and_cannot_be_session_keys() {
    let signer = RelayConfirmationKey::from_seed([SEED; 32]).unwrap();
    let jwk = signer.public_jwk();
    let gateway = [(principal(), jwk.clone())];
    assert!(ConfirmationKeyring::from_registered_jwks("other", &[], gateway.clone()).is_err());
    assert!(ConfirmationKeyring::from_registered_jwks(TENANT, &[], [(workload_principal(), jwk.clone())]).is_err());
    assert!(ConfirmationKeyring::from_registered_jwks(TENANT, std::slice::from_ref(jwk), gateway).is_err());
    let terms = gateway_terms(&workload_grant_ref("gateway"), &[MESSAGES]);
    assert!(keyring().key_for(&terms.confirmation_key_thumbprint).is_none());
}

#[tokio::test]
async fn only_the_registered_gateway_replica_can_use_its_model_grant() {
    let grant = workload_grant_ref("gateway");
    let terms = gateway_terms(&grant, &[MESSAGES]);
    let mut request = workload_request_context(&grant);
    let valid = resolver(&grant, terms.clone());
    assert!(valid.resolve(&request).await.is_err());
    request.file_import_id = MessageField::none();
    assert!(valid.resolve(&request).await.is_err());
    request.provider_account = MessageField::none();
    valid.resolve(&request).await.unwrap();
    for other in [
        WorkloadPrincipal {
            spiffe_id: "spiffe://example.test/gateway/other".into(),
            ..principal()
        },
        WorkloadPrincipal {
            project: "other".into(),
            ..principal()
        },
        WorkloadPrincipal {
            role: WorkloadRole::Files.into(),
            ..principal()
        },
    ] {
        let mut changed = terms.clone();
        let Some(connection_grant_terms::Holder::Workload(holder)) = changed.holder.as_mut() else {
            panic!("workload grant");
        };
        holder.principal = MessageField::some(other);
        assert!(resolver(&grant, changed).resolve(&request).await.is_err());
    }
    let mut wrong_key = terms;
    wrong_key.confirmation_key_thumbprint = MessageField::some(digest());
    assert!(resolver(&grant, wrong_key).resolve(&request).await.is_err());
}

#[tokio::test]
async fn signed_model_requests_require_live_person_delegation_and_each_exact_path() {
    let grant = workload_grant_ref("gateway");
    for path in [MESSAGES, COUNT, RESPONSES] {
        let paths: &[&str] = if path == RESPONSES {
            &[RESPONSES]
        } else {
            &[MESSAGES, COUNT]
        };
        let terms = gateway_terms(&grant, paths);
        let relay = HttpAdmission::with_resolver(
            DeciderJournal::new(InMemoryStore::new()),
            TENANT,
            resolver(&grant, terms.clone()),
        )
        .unwrap()
        .with_clock(Arc::new(FixedClock(1_000)));
        let mut post = fetch(&grant);
        post.method = "POST".to_owned();
        post.content_type = "application/json".to_owned();
        if path == RESPONSES {
            post.path_and_query = path.to_owned();
            post.headers = vec![("accept".into(), "text/event-stream".into())];
            post.body = br#"{"model":"gpt-6.3-astra","input":"hello","stream":true}"#.to_vec();
        } else {
            post.path_and_query = format!("{path}?beta=true");
            post.headers = vec![
                ("accept".into(), "application/json".into()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
            post.body = br#"{"model":"m","messages":[{"role":"user","content":"hello"}]}"#.to_vec();
        }
        let wrong = sign(&post, SEED + 1);
        assert!(relay.admit(&request(&wrong), 7).await.is_err());
        let signed = sign(&post, SEED);
        let claimed = relay.admit(&request(&signed), 7).await.unwrap();
        let binding = claimed.binding();
        assert_eq!(binding.workload_purpose(), Some(WorkloadPurpose::ModelInference));
        let context = context_with(
            binding,
            claimed.invocation_id(),
            claimed.binding_ref(),
            "POST",
            signed.url(),
        );
        let audit = FakeAudit::default();
        let authority = |terms, permit, connection| {
            adapter(
                FakeGrants(Ok(grant_read_for(ConnectionGrantLifecycle::Activated, &grant, terms))),
                FakePermits(Ok(permit)),
                FakeConnections(Ok(Some(connection))),
                audit.clone(),
            )
        };
        let owner = person_owned_connection(Some("owner"));
        let live = authority(terms.clone(), permission(&[path]), owner.clone());
        let admission = live.admit(context).await.unwrap();
        let acceptance = live.record_acceptance(context, &admission).await.unwrap();
        let invocation = claimed
            .admit_invocation(
                admission.authorized_use().clone(),
                admission.credential_use().clone(),
                admission.correlation_id().clone(),
                admission.purpose().clone(),
                acceptance,
            )
            .unwrap();
        let mut revalidate = RevalidationRequest::for_test(
            TENANT.into(),
            grant.clone(),
            claimed.invocation_id().clone(),
            binding.binding_id().clone(),
            1,
        )
        .with_workload_use(invocation.workload_use())
        .with_request_facts(Some(HttpRequestFacts::new("POST", signed.url())));
        revalidate.model_grant_revision = binding.model_grant_revision();
        live.revalidate(revalidate.clone()).await.unwrap();
        let other = if path == MESSAGES { COUNT } else { MESSAGES };
        for denied in [
            authority(terms.clone(), permission(&[path]), live_connection()),
            authority(terms.clone(), permission(&[other]), owner.clone()),
            authority(gateway_terms(&grant, &[other]), permission(&[path]), owner.clone()),
        ] {
            assert!(denied.admit(context).await.is_err());
            assert!(denied.revalidate(revalidate.clone()).await.is_err());
        }
        revalidate.model_grant_revision = Some(2);
        assert!(live.revalidate(revalidate).await.is_err());
        let facts = audit.facts.lock().unwrap();
        let (key, _, fact) = facts.first().unwrap();
        key.validate_fact(fact).unwrap();
        assert_eq!(fact.delegation.owner.value, "owner");
        assert!(matches!(key.authorization(), AuditAuthorization::ModelInference(usage)
            if usage.principal.as_option() == Some(&principal()) && usage.purpose.as_known() == Some(WorkloadPurpose::ModelInference)));
    }
}

#[test]
fn discovery_grant_never_combines_with_inference_or_allows_a_prefix() {
    let grant = workload_grant_ref("gateway");
    let mut terms = gateway_terms(&grant, &["/v1/models"]);
    assert!(!valid_model_grant_terms(&terms));
    let rules = &mut terms
        .authority_ceiling
        .get_or_insert_default()
        .http_requests
        .get_or_insert_default()
        .rules;
    rules[0].methods = vec![HttpMethod::Get.into()];
    assert!(valid_model_grant_terms(&terms));
    for path in [MESSAGES, COUNT, RESPONSES] {
        let mut combined = terms.clone();
        combined
            .authority_ceiling
            .get_or_insert_default()
            .http_requests
            .get_or_insert_default()
            .rules
            .extend(self::rules(&[path]).rules);
        assert!(!valid_model_grant_terms(&combined));
    }
    for path in ["/v1", "/v1/models/", "/v1/models/other", RESPONSES] {
        let mut changed = terms.clone();
        changed
            .authority_ceiling
            .get_or_insert_default()
            .http_requests
            .get_or_insert_default()
            .rules[0]
            .path_prefix = path.into();
        assert!(!valid_model_grant_terms(&changed));
    }
}

#[test]
fn openrouter_key_check_requires_its_own_exact_https_destination_and_get_only_grant() {
    let grant = workload_grant_ref("key");
    let mut terms = gateway_terms(&grant, &["/api/v1/key"]);
    let rules = &mut terms
        .authority_ceiling
        .get_or_insert_default()
        .http_requests
        .get_or_insert_default()
        .rules;
    rules[0].methods = vec![HttpMethod::Get.into()];
    assert!(!valid_model_grant_terms(&terms));
    let set_host = |terms: &mut ConnectionGrantTerms, host: &str, port| {
        let binding = terms.proxy_binding.get_or_insert_default();
        binding.upstream = EgressHost {
            host: host.into(),
            port,
        }
        .into();
        terms
            .authority_ceiling
            .get_or_insert_default()
            .http_requests
            .get_or_insert_default()
            .rules[0]
            .host = binding.upstream.clone();
    };
    set_host(&mut terms, "openrouter.ai", 443);
    assert!(valid_model_grant_terms(&terms));
    let allowed = |terms: &ConnectionGrantTerms, method: &str, path: &str| {
        model_request_allowed(
            &terms.authority_ceiling.http_requests,
            method,
            &terms.proxy_binding.upstream,
            path,
        )
    };
    assert!(allowed(&terms, "GET", "/api/v1/key"));
    for (method, path) in [
        ("POST", "/api/v1/key"),
        ("GET", "/api/v1/keys"),
        ("GET", "/api/v1/key/extra"),
        ("GET", "/v1/models"),
        ("POST", "/v1/responses"),
    ] {
        assert!(!allowed(&terms, method, path));
    }
    for (host, port) in [("api.openai.com", 443), ("openrouter.ai", 80)] {
        let mut changed = terms.clone();
        set_host(&mut changed, host, port);
        assert!(!valid_model_grant_terms(&changed));
        assert!(!allowed(&changed, "GET", "/api/v1/key"));
    }
    let rules = &mut terms
        .authority_ceiling
        .get_or_insert_default()
        .http_requests
        .get_or_insert_default()
        .rules;
    let mut models = rules[0].clone();
    models.path_prefix = "/v1/models".into();
    rules.push(models);
    assert!(!valid_model_grant_terms(&terms));
    assert!(!allowed(&terms, "GET", "/api/v1/key"));
}
