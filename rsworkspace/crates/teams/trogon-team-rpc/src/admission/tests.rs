use grpc_nats_micro::RequestMetadata;
use trogon_decider_runtime::PrincipalKind;
use trogon_nats::NatsToken;
use trogon_team::TeamError;
use trogon_team_service::TeamServiceError;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::teams::{AddMemberRequest, AddMemberResponse};

use super::{Method, execute, fault};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const ROUTE: &str = "acme.teams.v1.person.quinn.TeamService.GetTeam";
const INBOX: &str = "_INBOX.acme.person.quinn.client.message";

#[test]
fn each_method_derives_the_actor_only_from_its_own_route() -> TestResult {
    let tenant = NatsToken::new("acme")?;
    for method in Method::ALL {
        let subject = format!("acme.teams.v1.person.quinn.TeamService.{}", method.terminal());
        let metadata = RequestMetadata {
            subject: &subject,
            reply: Some(INBOX),
        };
        let caller = method.caller(&tenant, metadata).ok_or("valid route rejected")?;
        assert_eq!(caller.tenant().value, "acme");
        assert_eq!(caller.principal().kind(), PrincipalKind::Person);
        assert_eq!(caller.principal().id().as_str(), "quinn");
        assert!(caller.principal().claims().is_empty());
        assert!(caller.principal().directed_principal().is_none());
        let matching = Method::ALL
            .iter()
            .filter(|other| other.caller(&tenant, metadata).is_some());
        assert_eq!(matching.count(), 1);
    }
    Ok(())
}

#[test]
fn foreign_tenants_and_invalid_principals_fail_even_with_a_matching_inbox() -> TestResult {
    let tenant = NatsToken::new("acme")?;
    for (scope, kind, id) in [
        ("other", "person", "quinn"),
        ("acme", "admin", "quinn"),
        ("acme", "person", "~invalid"),
        ("acme", "person", "*"),
        ("acme", "person", "quinn.another"),
        ("acme", "person", ""),
    ] {
        let subject = format!("{scope}.teams.v1.{kind}.{id}.TeamService.GetTeam");
        let reply = format!("_INBOX.{scope}.{kind}.{id}.client.message");
        let metadata = RequestMetadata {
            subject: &subject,
            reply: Some(&reply),
        };
        assert!(Method::GetTeam.caller(&tenant, metadata).is_none());
    }
    for subject in [
        "acme.teams.v2.person.quinn.TeamService.GetTeam",
        "acme.teams.v1.person.quinn.OtherService.GetTeam",
        "acme.teams.v1.person.quinn.TeamService.GetTeam.extra",
    ] {
        let metadata = RequestMetadata {
            subject,
            reply: Some(INBOX),
        };
        assert!(Method::GetTeam.caller(&tenant, metadata).is_none());
    }
    Ok(())
}

#[test]
fn requests_cannot_redirect_the_reply_or_trigger_an_unanswered_command() -> TestResult {
    let tenant = NatsToken::new("acme")?;
    let long_reply = format!("{INBOX}{}", "x".repeat(256));
    for reply in [
        None,
        Some("_INBOX.other.person.quinn.client.message"),
        Some("_INBOX.acme.agent.quinn.client.message"),
        Some("_INBOX.acme.person.remy.client.message"),
        Some("_INBOX.acme.person.quinn.client.*"),
        Some("_INBOX.acme.person.quinn..message"),
        Some("_INBOX.acme.person.quinn.client.message.extra"),
        Some(long_reply.as_str()),
        Some(ROUTE),
    ] {
        let metadata = RequestMetadata {
            subject: "acme.teams.v1.person.quinn.TeamService.RemoveMember",
            reply,
        };
        assert!(Method::RemoveMember.caller(&tenant, metadata).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn malformed_commands_never_reach_the_service() {
    let outcome =
        execute::<AddMemberRequest, AddMemberResponse, _>(&[0xff], |_| async { Err(TeamServiceError::Denied) }).await;
    assert!(matches!(outcome, Err(error) if error.code().code() == Code::INVALID_ARGUMENT));
}

#[test]
fn stale_writes_require_a_new_read_and_are_distinct_from_access_denials() {
    for (error, expected) in [
        (TeamServiceError::Membership(TeamError::StaleRevision), Code::ABORTED),
        (TeamServiceError::Conflict, Code::ABORTED),
        (TeamServiceError::Denied, Code::PERMISSION_DENIED),
        (TeamServiceError::AgentUnavailable, Code::FAILED_PRECONDITION),
        (TeamServiceError::Unavailable, Code::UNAVAILABLE),
        (TeamServiceError::InvalidHistory, Code::INTERNAL),
    ] {
        assert_eq!(fault(error).code().code(), expected);
    }
}
