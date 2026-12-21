use super::*;
use buffa::Message;
use nkeys::KeyPair;

#[test]
fn admission_binds_the_writer_method_person_and_reply_inbox() {
    let account = KeyPair::new_account().public_key();
    let subject = format!("{account}.model_access.v1.person.alice.ProviderEnrollmentService.EnrollApprovedCredential");
    let reply = format!("_INBOX.{account}.person.alice.connection.request");
    let admit = |subject: &str, reply: Option<&str>| Caller::parse(RequestMetadata { subject, reply });
    let caller = admit(&subject, Some(&reply)).unwrap();
    assert_eq!(caller.tenant.as_str(), account);
    assert_eq!(caller.person.id().as_str(), "alice");
    for other in [
        subject.replace("alice", "bob"),
        subject.replace(".person.", ".agent."),
        subject.replace(SERVICE, "ProviderCredentialService"),
        subject.replace(METHOD, "ListEligibleCredentials"),
        subject.replace(&account, &KeyPair::new_account().public_key()),
    ] {
        assert!(admit(&other, Some(&reply)).is_none());
    }
    assert!(admit(&subject, None).is_none());
    for other in [
        reply.replace("alice", "*"),
        reply.replace("person", "agent"),
        reply.replace("connection.", ""),
        reply.replace(&account, &KeyPair::new_account().public_key()),
    ] {
        assert!(admit(&subject, Some(&other)).is_none());
    }
}

#[test]
fn only_bounded_project_and_reference_requests_are_admitted() {
    let query = |project: &str, reference: &str| {
        let request = Request {
            parent_node_id: project.to_owned(),
            secret_ref: reference.to_owned(),
        };
        parse(&request.encode_to_vec(), ContentType::Protobuf)
    };
    let reference = "A".repeat(43);
    assert!(query("project-a", &reference).is_ok());
    for project in ["", &"a".repeat(257), &"é".repeat(129)] {
        assert!(query(project, &reference).is_err());
    }
    for invalid in ["", &"A".repeat(42), &"A".repeat(44), &"/".repeat(43)] {
        assert!(query("project-a", invalid).is_err());
    }
    assert!(parse(&[255], ContentType::Protobuf).is_err());
    assert!(parse(&[0; 4097], ContentType::Protobuf).is_err());
    assert_eq!(fault(Error::Denied).code().code(), Code::PERMISSION_DENIED);
    assert_eq!(fault(Error::Occupied).code().code(), Code::FAILED_PRECONDITION);
    assert_eq!(fault(Error::Unconfirmed).code().code(), Code::UNAVAILABLE);
}
