use super::*;
use crate::constants::{
    TEAM_INPUT_AGENT_METHODS, TEAM_INPUT_SERVICE_NAME, TEAM_TOOL_PERMISSION_AGENT_METHODS,
    TEAM_TOOL_PERMISSION_PERSON_METHODS, TEAM_TOOL_PERMISSION_SERVICE_NAME,
};
use trogon_peer_nats::{PeerCaller, PeerTenant};

fn principal() -> anyhow::Result<PeerPrincipal> {
    Ok(PeerPrincipal::new(PeerTenant::new("demo")?, PeerCaller::new("remy")?))
}

fn account() -> anyhow::Result<PeerAccount> {
    Ok(PeerAccount::TenantAccount {
        tenant: PeerTenant::new("demo")?,
    })
}

#[test]
fn channel_grants_stay_scoped_to_channel_methods() -> anyhow::Result<()> {
    let subjects = channel_publish_subjects(&account()?, &principal()?)?;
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
    Ok(())
}

#[test]
fn work_and_job_grants_are_opt_in_and_service_scoped() -> anyhow::Result<()> {
    let work = work_publish_subjects(&account()?, &principal()?)?;
    let job = job_publish_subjects(&account()?, &principal()?)?;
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
    assert!(
        work.iter().any(|subject| subject.ends_with("ClaimPrivateWork")),
        "ClaimPrivateWork is an opt-in TeamWorkService grant"
    );
    assert!(
        work.iter().any(|subject| subject.ends_with("ClaimWork")),
        "ClaimWork remains available beside ClaimPrivateWork"
    );
    Ok(())
}

#[test]
fn private_worker_can_only_claim_through_private_admission() -> anyhow::Result<()> {
    let subjects = private_role_publish_subjects(&account()?, &principal()?)?;
    assert_eq!(subjects.len(), 4);
    for method in ["ListEligibleWork", "GetWork", "ClaimPrivateWork", "CompleteWork"] {
        assert!(subjects.contains(&format!("peer.v1.remy.TeamWorkService.{method}")));
    }
    Ok(())
}

#[test]
fn input_grants_are_opt_in_and_never_include_answer() -> anyhow::Result<()> {
    let subjects = input_publish_subjects(&account()?, &principal()?)?;
    assert_eq!(subjects.len(), TEAM_INPUT_AGENT_METHODS.len());
    for method in TEAM_INPUT_AGENT_METHODS {
        assert!(subjects.contains(&format!("peer.v1.remy.{TEAM_INPUT_SERVICE_NAME}.{method}")));
    }
    assert!(subjects.iter().all(|subject| subject.contains(TEAM_INPUT_SERVICE_NAME)));
    assert!(
        !subjects.iter().any(|subject| subject.ends_with(".AnswerSessionInput")),
        "workers must never receive AnswerSessionInput publish grants"
    );
    assert!(
        subjects.iter().any(|subject| subject.ends_with(".RequestSessionInput")),
        "workers may request session input"
    );
    assert!(
        subjects.iter().any(|subject| subject.ends_with(".GetSessionInput")),
        "workers may read session input"
    );
    Ok(())
}

#[test]
fn worker_and_console_only_share_the_read_method() {
    assert_eq!(TEAM_INPUT_AGENT_METHODS, ["RequestSessionInput", "GetSessionInput"]);
    assert_eq!(
        crate::TEAM_INPUT_PERSON_METHODS,
        ["GetSessionInput", "AnswerSessionInput"]
    );
}

#[test]
fn tool_permission_grants_are_exact_and_never_include_decide() -> anyhow::Result<()> {
    let subjects = tool_permission_publish_subjects(&account()?, &principal()?)?;
    assert_eq!(subjects.len(), TEAM_TOOL_PERMISSION_AGENT_METHODS.len());
    for method in TEAM_TOOL_PERMISSION_AGENT_METHODS {
        assert!(subjects.contains(&format!("peer.v1.remy.{TEAM_TOOL_PERMISSION_SERVICE_NAME}.{method}")));
    }
    assert!(
        subjects
            .iter()
            .all(|subject| subject.contains(TEAM_TOOL_PERMISSION_SERVICE_NAME))
    );
    assert!(
        !subjects
            .iter()
            .any(|subject| subject.ends_with(".DecideSessionToolPermission")),
        "workers must never receive DecideSessionToolPermission publish grants"
    );
    for forbidden in ["RequestSessionInput", "AnswerSessionInput", "ClaimWork"] {
        assert!(
            !subjects.iter().any(|subject| subject.ends_with(forbidden)),
            "tool permission grants stay scoped to TeamToolPermissionService"
        );
    }
    Ok(())
}

#[test]
fn tool_permission_worker_and_console_reject_the_wrong_actor_methods() {
    assert_eq!(
        TEAM_TOOL_PERMISSION_AGENT_METHODS,
        [
            "RequestSessionToolPermission",
            "GetSessionToolPermission",
            "ConsumeSessionToolPermission",
            "WithdrawSessionToolPermission",
        ]
    );
    assert_eq!(
        TEAM_TOOL_PERMISSION_PERSON_METHODS,
        ["GetSessionToolPermission", "DecideSessionToolPermission"]
    );
    assert!(
        !TEAM_TOOL_PERMISSION_AGENT_METHODS.contains(&"DecideSessionToolPermission"),
        "DecideSessionToolPermission is signed-person only"
    );
    for method in [
        "RequestSessionToolPermission",
        "ConsumeSessionToolPermission",
        "WithdrawSessionToolPermission",
    ] {
        assert!(
            !TEAM_TOOL_PERMISSION_PERSON_METHODS.contains(&method),
            "{method} stays connector-only"
        );
    }
}
