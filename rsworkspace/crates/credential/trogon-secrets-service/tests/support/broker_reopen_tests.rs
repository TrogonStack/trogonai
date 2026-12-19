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
            let result = BrokerAuthorization::Restart.executor_deadline(Some(&issued), target, &tenants, EPOCH, now());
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
