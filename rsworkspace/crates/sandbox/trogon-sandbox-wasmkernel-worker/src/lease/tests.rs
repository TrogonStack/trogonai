use std::collections::BTreeMap;

use trogon_sandbox_contract::{DispatchAttemptId, DispatchTarget, LeaseEpoch, LeaseId, WorkerId};

use super::*;
use crate::constants::PROVIDER;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The signature check in front of the worker refuses some of these as well. The lease must not count on it.
#[test]
fn a_lease_is_named_by_its_whole_assignment_only() -> TestResult {
    let own = VerbScope {
        tenant: TenantId::new("acme")?,
        lease_id: LeaseId::new("lease"),
        worker_id: Some(WorkerId::new("worker")?),
        attempt_id: Some(DispatchAttemptId::new("attempt")?),
        epoch: Some(LeaseEpoch::FIRST),
    };
    let identity = LeaseAttemptIdentity {
        lease_id: own.lease_id.clone(),
        provider: PROVIDER,
        target: DispatchTarget {
            worker_id: WorkerId::new("worker")?,
            attempt_id: DispatchAttemptId::new("attempt")?,
            epoch: own.epoch,
        },
    };
    let spec = AdmittedSpec {
        who: Who::User,
        working_dir: None,
        env: BTreeMap::new(),
    };
    let lease = Lease::new(identity, own.tenant.clone(), spec, CancellationToken::new(), 16);
    assert!(lease.is_named_by(&own));
    let strangers = [
        VerbScope {
            tenant: TenantId::new("other")?,
            ..own.clone()
        },
        VerbScope {
            lease_id: LeaseId::new("other"),
            ..own.clone()
        },
        VerbScope {
            worker_id: Some(WorkerId::new("other")?),
            ..own.clone()
        },
        VerbScope {
            attempt_id: Some(DispatchAttemptId::new("other")?),
            ..own.clone()
        },
        VerbScope {
            worker_id: None,
            attempt_id: None,
            ..own.clone()
        },
        VerbScope { epoch: None, ..own },
    ];
    for stranger in strangers {
        assert!(!lease.is_named_by(&stranger), "{stranger:?}");
    }
    Ok(())
}
