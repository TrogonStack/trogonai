#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use a2a_auth_callout::{SubjectAclContext, SubjectAclTemplate};

#[test]
fn caller_template_materializes_only_rpc_publish_and_private_reply_access() {
    let template: SubjectAclTemplate = serde_json::from_str(include_str!("../caller-acl.json")).unwrap();
    let grant = template
        .materialize(&SubjectAclContext {
            caller: Some("person1"),
            ..Default::default()
        })
        .unwrap();
    let publish: Vec<_> = grant.publish_allow.iter().map(|p| p.as_str()).collect();
    let subscribe: Vec<_> = grant.subscribe_allow.iter().map(|p| p.as_str()).collect();
    assert_eq!(publish, ["trogonai.board.v1alpha1.*"]);
    assert_eq!(subscribe, ["_INBOX.person1.>"]);
    assert!(template.materialize(&SubjectAclContext::default()).is_err());
}
