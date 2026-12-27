use trogon_decider_runtime::InMemoryStore;
use trogonai_proto::connections::catalog::v1alpha1::{ApiDestination, api_destination};
use trogonai_proto::connections::connections::v1alpha1::Authentication;

use super::signed_request_tests::{request, sign};
use super::*;
use crate::{DeciderJournal, HttpAdmission, RelayFetch};

fn storage_redirect_terms(grant: &ConnectionGrantRef, key: &AttestedConfirmationKey) -> ConnectionGrantTerms {
    let mut terms = workload_terms(grant, key);
    let binding = terms.proxy_binding.as_option_mut().unwrap();
    binding.credential_role = MessageField::none();
    binding.upstream.as_option_mut().unwrap().host = "storage.example.invalid".to_owned();
    let rule = &mut terms
        .authority_ceiling
        .as_option_mut()
        .unwrap()
        .http_requests
        .as_option_mut()
        .unwrap()
        .rules[0];
    rule.host = binding.upstream.clone();
    rule.path_prefix = "/assets".to_owned();
    let Some(connection_grant_terms::Holder::Workload(holder)) = terms.holder.as_mut() else {
        panic!("workload holder");
    };
    holder.provider_account = MessageField::none();
    terms
}

fn storage_profile() -> ProxyProfile {
    let terms = storage_redirect_terms(&workload_grant_ref("grant-storage"), &attested_key(41));
    let binding = terms.proxy_binding.as_option().unwrap();
    ProxyProfile {
        transport_profile: binding.transport_profile,
        api_destinations: vec![ApiDestination {
            id: binding.api_destination_id.clone(),
            upstream: binding.upstream.clone(),
            authentication: Some(api_destination::Authentication::Anonymous(Box::default())),
            file_import_rules: terms.authority_ceiling.as_option().unwrap().http_requests.clone(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn storage_redirect_live_connection() -> LiveConnection {
    LiveConnection {
        authentication: LiveHttpAuthentication::NoProviderCredential(Box::new(storage_profile())),
        ..live_connection()
    }
}

fn resolver(
    grant: &ConnectionGrantRef,
    terms: ConnectionGrantTerms,
    key: &AttestedConfirmationKey,
) -> ConnectorHttpGrantResolver<FakeGrants> {
    let binding = terms.proxy_binding.as_option().unwrap().clone();
    ConnectorHttpGrantResolver::new(
        FakeGrants(Ok(grant_read_for(ConnectionGrantLifecycle::Activated, grant, terms))),
        vec![binding],
        ConfirmationKeyring::new(vec![attested_key(99)]).unwrap(),
    )
    .unwrap()
    .with_tenant(TENANT)
    .with_workload_keys(Arc::new(WorkloadKeys {
        principal: workload_principal(),
        keys: vec![key.clone()],
    }))
    .with_clock(Arc::new(FixedClock(1_000)))
}

#[test]
fn none_requires_an_explicit_release_method_and_no_account_or_bindings() {
    let mut configuration = ConnectionConfiguration::default();
    let definition = ConnectorDefinition {
        authentication_methods: vec![AuthenticationMethod::None.into()],
        proxy: storage_profile().into(),
        ..Default::default()
    };
    let empty = AuthorizationRecord::default();
    assert!(live_authentication(&configuration, &empty, Some(&definition)).is_err());
    configuration.authentication = MessageField::some(Authentication {
        method: Some(authentication::Method::None(Box::default())),
    });
    assert!(matches!(
        live_authentication(&configuration, &empty, Some(&definition)).unwrap(),
        LiveHttpAuthentication::NoProviderCredential(_)
    ));
    assert!(live_authentication(&configuration, &empty, Some(&ConnectorDefinition::default())).is_err());
    for record in [
        AuthorizationRecord {
            bindings: vec![Default::default()],
            ..Default::default()
        },
        AuthorizationRecord {
            provider_account: MessageField::some(Default::default()),
            ..Default::default()
        },
        AuthorizationRecord {
            account_claim_id: MessageField::some(Default::default()),
            ..Default::default()
        },
    ] {
        assert!(live_authentication(&configuration, &record, Some(&definition)).is_err());
    }
    configuration.authentication.as_option_mut().unwrap().method =
        Some(authentication::Method::ApiCredential(Box::default()));
    assert!(matches!(
        live_authentication(&configuration, &empty, Some(&definition)).unwrap(),
        LiveHttpAuthentication::Credentialed(_)
    ));
}

#[tokio::test]
async fn roleless_grants_refuse_session_accounts_and_empty_role_names() {
    let grant = workload_grant_ref("grant-storage");
    let key = attested_key(41);
    let mut signed = workload_request_context(&grant);
    let mut storage = storage_redirect_terms(&grant, &key);
    assert_eq!(
        resolver(&grant, storage.clone(), &key)
            .resolve(&signed)
            .await
            .unwrap_err(),
        HttpGrantError::ProviderAccountMismatch
    );
    signed.provider_account = MessageField::none();
    storage.proxy_binding.as_option_mut().unwrap().credential_role = MessageField::some(CredentialRoleName::default());
    assert!(resolver(&grant, storage, &key).resolve(&signed).await.is_err());

    let mut session = terms();
    session.proxy_binding.as_option_mut().unwrap().credential_role = MessageField::none();
    assert_eq!(
        resolver(&grant_ref(), session, &key)
            .resolve(&request_context())
            .await
            .unwrap_err(),
        HttpGrantError::BindingMismatch
    );
}

#[tokio::test]
async fn storage_redirect_import_admits_audits_and_revalidates_only_the_pinned_connection() {
    let grant = workload_grant_ref("grant-storage");
    let key = attested_key(41);
    let terms = storage_redirect_terms(&grant, &key);
    let relay = HttpAdmission::with_resolver(
        DeciderJournal::new(InMemoryStore::new()),
        TENANT,
        resolver(&grant, terms.clone(), &key),
    )
    .unwrap()
    .with_clock(Arc::new(FixedClock(1_000)));
    let fetch = RelayFetch::get(
        grant.clone(),
        ProxyBindingId {
            value: BINDING_ID.to_owned(),
        },
        InvocationId {
            value: "storage-invocation".to_owned(),
        },
        "/assets/file?dl=1",
        1_000,
        1_030,
    )
    .with_file_import_id(file_import_id());
    let signed = sign(&fetch, 41);
    let claimed = relay.admit(&request(&signed), 7).await.unwrap();
    let binding = claimed.binding();
    assert!(binding.is_storage_redirect());
    assert!(claimed.provider_account().is_none());
    let invocation = claimed.invocation_id();
    let uri = signed.url();
    let context = context_with(binding, invocation, claimed.binding_ref(), signed.method(), uri)
        .with_file_import_id(claimed.file_import_id().unwrap());
    let audit = FakeAudit::default();
    let admission_for = |live, policy| {
        adapter(
            FakeGrants(Ok(grant_read_for(
                ConnectionGrantLifecycle::Activated,
                &grant,
                terms.clone(),
            ))),
            FakePermits(Ok(workload_permit_read(Some(policy)))),
            FakeConnections(Ok(Some(live))),
            audit.clone(),
        )
    };
    let valid = admission_for(storage_redirect_live_connection(), workload_permit_policy());
    let accepted = valid.admit(context).await.unwrap();
    let workload = accepted.workload_use().unwrap();
    assert_eq!(workload.provider_account, None);
    valid.record_acceptance(context, &accepted).await.unwrap();
    {
        let facts = audit.facts.lock().unwrap();
        let (_, _, fact) = facts.first().unwrap();
        let Some(connection_audit_fact::Authorization::Workload(audited)) = fact.authorization.as_ref() else {
            panic!("workload audit");
        };
        assert_eq!(audited.file_import_id.as_option(), Some(&file_import_id()));
        assert!(audited.provider_account.is_unset());
    }

    let revalidation = |binding| {
        RevalidationRequest::new(TENANT.to_owned(), invocation.clone(), binding)
            .with_workload_use(Some(workload))
            .with_request_facts(Some(HttpRequestFacts::new("GET", uri)))
    };
    let changed = AdmittedHttpBinding::new_file_import(proxy_binding(), grant.clone(), 1).unwrap();
    assert_eq!(
        valid.revalidate(revalidation(&changed)).await.unwrap_err(),
        IngressAdmissionError::GrantMismatch
    );
    let pinned = revalidation(binding);
    valid.revalidate(pinned.clone()).await.unwrap();

    let mut credentialed = live_connection();
    credentialed.authentication = LiveHttpAuthentication::Credentialed(Vec::new());
    let mut narrowed = storage_profile();
    narrowed.api_destinations[0]
        .file_import_rules
        .as_option_mut()
        .unwrap()
        .rules[0]
        .path_prefix = "/other".to_owned();
    for denied in [
        admission_for(credentialed, workload_permit_policy()),
        admission_for(
            LiveConnection {
                authentication: LiveHttpAuthentication::NoProviderCredential(Box::new(narrowed)),
                ..live_connection()
            },
            workload_permit_policy(),
        ),
        admission_for(storage_redirect_live_connection(), under_project_permit_policy()),
    ] {
        assert!(denied.admit(context).await.is_err());
        assert!(denied.revalidate(pinned.clone()).await.is_err());
    }
}
