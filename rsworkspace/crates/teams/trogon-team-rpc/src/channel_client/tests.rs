use super::*;
use trogon_peer_nats::{PeerCaller, PeerTenant};

fn principal() -> PeerPrincipal {
    PeerPrincipal::new(PeerTenant::new("demo").unwrap(), PeerCaller::new("remy").unwrap())
}

fn account() -> PeerAccount {
    PeerAccount::TenantAccount {
        tenant: PeerTenant::new("demo").unwrap(),
    }
}

#[test]
fn channel_grants_stay_scoped_to_channel_methods() {
    let subjects = channel_publish_subjects(&account(), &principal()).unwrap();
    assert_eq!(subjects.len(), TEAM_CHANNEL_AGENT_METHODS.len());
    assert!(subjects.iter().any(|subject| subject.ends_with(".ListChannels")));
    assert!(
        !subjects
            .iter()
            .any(|subject| subject.ends_with(".CreateChannel") || subject.ends_with(".ArchiveChannel"))
    );
    for method in TEAM_CHANNEL_AGENT_METHODS {
        assert!(subjects.iter().any(|subject| subject.ends_with(method)));
    }
    assert!(
        subjects
            .iter()
            .all(|subject| subject.contains(TEAM_CHANNEL_SERVICE_NAME))
    );
}

#[test]
fn work_and_job_grants_are_opt_in_and_service_scoped() {
    let work = work_publish_subjects(&account(), &principal()).unwrap();
    let job = job_publish_subjects(&account(), &principal()).unwrap();
    assert_eq!(work.len(), TEAM_WORK_AGENT_METHODS.len());
    assert_eq!(job.len(), TEAM_JOB_AGENT_METHODS.len());
    for method in TEAM_WORK_AGENT_METHODS {
        assert!(work.iter().any(|subject| subject.ends_with(method)));
    }
    for method in TEAM_JOB_AGENT_METHODS {
        assert!(job.iter().any(|subject| subject.ends_with(method)));
    }
    assert!(work.iter().all(|subject| subject.contains(TEAM_WORK_SERVICE_NAME)));
    assert!(job.iter().all(|subject| subject.contains(TEAM_JOB_SERVICE_NAME)));
    assert!(work.iter().all(|subject| !subject.contains(TEAM_CHANNEL_SERVICE_NAME)));
    assert!(job.iter().all(|subject| !subject.contains(TEAM_CHANNEL_SERVICE_NAME)));
    assert!(
        work.iter().any(|subject| subject.ends_with("ListEligibleWork")),
        "ListEligibleWork stays an opt-in TeamWorkService grant"
    );
}
