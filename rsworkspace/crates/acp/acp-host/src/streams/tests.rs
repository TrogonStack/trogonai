use super::*;
use acp_nats::nats::AcpStream;
use trogon_nats::jetstream::MockJetStreamContext;

#[tokio::test]
async fn only_the_streams_the_agent_traffic_needs_are_created() {
    let js = MockJetStreamContext::new();
    let prefix = AcpPrefix::new("acp").expect("prefix");

    provision(&js, &prefix).await.expect("provision");

    let names: Vec<String> = js.created_streams().into_iter().map(|config| config.name).collect();
    assert_eq!(
        names,
        [
            AcpStream::Commands.stream_name(&prefix),
            AcpStream::Responses.stream_name(&prefix),
            AcpStream::ClientOps.stream_name(&prefix),
        ]
    );
}

#[test]
fn no_host_stream_captures_a_core_request_subject() {
    use acp_nats::nats::client_ops;
    use acp_nats::{AcpSessionId, ExtMethodName};

    let prefix = AcpPrefix::new("acp").expect("prefix");
    let session = AcpSessionId::new("s1").expect("session");
    let ext = ExtMethodName::new("vendor.call").expect("ext name");
    let requests = [
        format!("{}.v1.global.agent.initialize", prefix.as_str()),
        format!("{}.v1.global.agent.session.new", prefix.as_str()),
        client_ops::SessionRequestPermissionSubject::new(&prefix, &session).to_string(),
        client_ops::FsReadTextFileSubject::new(&prefix, &session).to_string(),
        client_ops::FsWriteTextFileSubject::new(&prefix, &session).to_string(),
        client_ops::TerminalCreateSubject::new(&prefix, &session).to_string(),
        client_ops::TerminalOutputSubject::new(&prefix, &session).to_string(),
        client_ops::ElicitationCreateSubject::new(&prefix, &session).to_string(),
        client_ops::ExtSubject::new(&prefix, &session, &ext).to_string(),
    ];
    for stream in HOST_STREAMS {
        for pattern in stream.subject_patterns(&prefix) {
            for request in &requests {
                assert!(
                    !captures(&pattern, request),
                    "{stream} captures {request}, which is also used for core request/reply"
                );
            }
        }
    }
}

/// Whether the NATS subject `pattern` matches `subject`.
fn captures(pattern: &str, subject: &str) -> bool {
    let mut subject = subject.split('.');
    for token in pattern.split('.') {
        match (token, subject.next()) {
            (">", Some(_)) => return true,
            ("*", Some(_)) => {}
            (literal, Some(part)) if literal == part => {}
            _ => return false,
        }
    }
    subject.next().is_none()
}
