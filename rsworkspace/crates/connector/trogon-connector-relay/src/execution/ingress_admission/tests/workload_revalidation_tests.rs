use super::*;

fn workload_adapter(
    grant: &ConnectionGrantRef,
    terms: ConnectionGrantTerms,
) -> ConnectorIngressAdmission<FakeGrants, FakePermits, FakeConnections, FakeAudit> {
    adapter(
        FakeGrants(Ok(grant_read_for(ConnectionGrantLifecycle::Activated, grant, terms))),
        FakePermits(Ok(workload_permit_read(Some(workload_permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
}

fn request(grant: &ConnectionGrantRef) -> RevalidationRequest {
    let workload = WorkloadUse {
        grant_ref: grant.clone(),
        principal: workload_principal(),
        purpose: WorkloadPurpose::FileImport,
        file_import_id: Some(file_import_id()),
        provider_account: Some(provider_account("T123")),
    };
    let binding = AdmittedHttpBinding::new_file_import(proxy_binding(), grant.clone(), 1).unwrap();
    RevalidationRequest::new(
        TENANT.to_owned(),
        InvocationId {
            value: "invocation-1".to_owned(),
        },
        &binding,
    )
    .with_workload_use(Some(&workload))
    .with_request_facts(Some(HttpRequestFacts::new(
        "GET",
        "https://relay.example.invalid/v1/connection-proxy/issues",
    )))
}

#[tokio::test]
async fn workload_revalidation_requires_the_admitted_account_and_replica() {
    let grant = workload_grant_ref("grant-workload");
    let terms = workload_terms(&grant, &attested_key(31));
    let adapter = workload_adapter(&grant, terms.clone());
    let accepted = request(&grant);
    adapter.revalidate(accepted.clone()).await.expect("unchanged grant");

    let mut changed = terms.clone();
    let Some(connection_grant_terms::Holder::Workload(holder)) = changed.holder.as_mut() else {
        panic!("workload grant");
    };
    holder.provider_account = MessageField::some(provider_account("T456"));
    assert_eq!(
        workload_adapter(&grant, changed)
            .revalidate(accepted.clone())
            .await
            .unwrap_err(),
        IngressAdmissionError::NotPermitted
    );

    let mut changed = terms;
    let Some(connection_grant_terms::Holder::Workload(holder)) = changed.holder.as_mut() else {
        panic!("workload grant");
    };
    holder.principal.as_option_mut().unwrap().spiffe_id = "spiffe://example.test/files/replica-2".to_owned();
    assert!(
        workload_adapter(&grant, changed)
            .revalidate(accepted.clone())
            .await
            .is_err()
    );
    assert!(
        adapter
            .revalidate(accepted.clone().with_workload_use(None))
            .await
            .is_err()
    );
    assert!(adapter.revalidate(accepted.with_request_facts(None)).await.is_err());
}

#[tokio::test]
async fn workload_requires_bound_get_rules_at_every_grant_read() {
    let grant = workload_grant_ref("grant-workload");
    let key = attested_key(31);
    let signed = workload_request_context(&grant);
    let binding = AdmittedHttpBinding::new_file_import(proxy_binding(), grant.clone(), 1).expect("binding");
    let context = context_with(
        &binding,
        signed.invocation_id.as_option().unwrap(),
        signed.binding_ref.as_option().unwrap(),
        "GET",
        "https://relay.example.invalid/v1/connection-proxy/issues",
    )
    .with_file_import_id(signed.file_import_id.as_option().unwrap())
    .with_provider_account(signed.provider_account.as_option().unwrap());
    let rule = HttpRequestRule {
        host: proxy_binding().upstream,
        methods: vec![HttpMethod::Get.into()],
        path_prefix: "/issues".to_owned(),
    };
    let mut wrong_host = rule.clone();
    wrong_host.host.as_option_mut().unwrap().host = "other.example.invalid".to_owned();
    let mut wrong_method = rule.clone();
    wrong_method.methods.push(HttpMethod::HTTP_METHOD_POST.into());
    for rules in [
        None,
        Some(vec![]),
        Some(vec![rule.clone(), wrong_host]),
        Some(vec![wrong_method]),
    ] {
        let mut terms = workload_terms(&grant, &key);
        terms.authority_ceiling.as_option_mut().unwrap().http_requests = match rules {
            Some(rules) => MessageField::some(HttpRequestRestrictions { rules }),
            None => MessageField::none(),
        };
        let adapter = workload_adapter(&grant, terms.clone());
        assert!(adapter.admit(context).await.is_err());
        assert!(adapter.revalidate(request(&grant)).await.is_err());
        let resolver = ConnectorHttpGrantResolver::new(
            FakeGrants(Ok(grant_read_for(ConnectionGrantLifecycle::Activated, &grant, terms))),
            vec![proxy_binding()],
            ConfirmationKeyring::new(vec![attested_key(99)]).unwrap(),
        )
        .unwrap()
        .with_tenant(TENANT)
        .with_workload_keys(Arc::new(WorkloadKeys {
            principal: workload_principal(),
            keys: vec![key.clone()],
        }))
        .with_clock(Arc::new(FixedClock(1_000)));
        assert_eq!(
            resolver.resolve(&signed).await.unwrap_err(),
            HttpGrantError::BindingMismatch
        );
    }
}
