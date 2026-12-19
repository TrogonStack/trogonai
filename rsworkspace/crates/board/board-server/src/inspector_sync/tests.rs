use super::*;
use board_domain::board::{Principal, PrincipalId};
use board_runtime::pull_watchers::SyncRegistration;

fn principal(value: &str) -> PrincipalId {
    PrincipalId::try_from(value.to_owned()).expect("valid principal")
}

fn registration(key: &str, platform: &str) -> SyncRegistration {
    SyncRegistration {
        key: key.to_owned(),
        platform: platform.to_owned(),
    }
}

fn metadata(key: &str, channel: Option<&str>, thread: &str, message: &str) -> ConnectorImportMetadata {
    ConnectorImportMetadata {
        key: board_domain::thread::ConnectorKey { value: key.to_owned() }.into(),
        origin: ConnectorOrigin {
            channel: channel.map(str::to_owned),
            thread: thread.to_owned(),
            message: message.to_owned(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

fn slack_metadata(key: &str, message: &str) -> ConnectorImportMetadata {
    metadata(
        key,
        Some(&format!("{key}:C0123ABC")),
        &format!("{key}:C0123ABC:1730000000.000001"),
        message,
    )
}

#[test]
fn imported_root_uses_registered_slack_ownership() {
    let workload = principal("machine");
    let owner = Principal::Workload(workload.clone());
    let registrations = [registration("slack-support", "slack")];
    let metadata = slack_metadata("slack-support", "1730000000.000001");

    let linked = slack_thread_from_registration(
        &metadata,
        "machine+slack-support:user:U0123ABC",
        &workload,
        &owner,
        &registrations,
    )
    .expect("registered Slack import should be linked");

    assert_eq!(linked.key, "slack-support");
    assert_eq!(linked.owner, workload);
    assert_eq!(
        linked.origin,
        SlackImportOrigin {
            channel: "slack-support:C0123ABC".to_owned(),
            thread: "slack-support:C0123ABC:1730000000.000001".to_owned(),
            message: "1730000000.000001".to_owned(),
        }
    );
}

#[test]
fn non_slack_registration_does_not_project_import_as_slack() {
    let workload = principal("machine");
    let owner = Principal::Workload(workload.clone());
    let registrations = [registration("slack-support", "github")];
    let metadata = slack_metadata("slack-support", "1730000000.000001");

    assert!(
        slack_thread_from_registration(
            &metadata,
            "machine+slack-support:user:U0123ABC",
            &workload,
            &owner,
            &registrations,
        )
        .is_none()
    );
}

#[test]
fn imported_root_rejects_unrelated_registration_and_author_owners() {
    let workload = principal("machine");
    let owner = Principal::Workload(workload.clone());
    let registrations = [registration("slack-support", "slack")];
    let metadata = slack_metadata("slack-support", "1730000000.000001");

    assert!(
        slack_thread_from_registration(
            &metadata,
            "machine+slack-support:user:U0123ABC",
            &workload,
            &Principal::Workload(principal("other-machine")),
            &registrations,
        )
        .is_none()
    );
    assert!(
        slack_thread_from_registration(
            &metadata,
            "other-machine+slack-support:user:U0123ABC",
            &workload,
            &owner,
            &registrations,
        )
        .is_none()
    );
}

#[test]
fn imported_message_origins_stay_within_the_linked_connector_thread() {
    let workload = principal("machine");
    let owner = Principal::Workload(workload.clone());
    let registrations = [registration("slack-support", "slack")];
    let root = slack_metadata("slack-support", "1730000000.000001");
    let linked = slack_thread_from_registration(
        &root,
        "machine+slack-support:user:U0123ABC",
        &workload,
        &owner,
        &registrations,
    )
    .expect("registered Slack import should be linked");

    let reply = slack_metadata("slack-support", "1730000000.000002");
    assert!(
        linked
            .message_origin(&reply, "machine+slack-support:user:U0123ABC")
            .is_some()
    );
    assert!(
        linked
            .message_origin(&reply, "other-machine+slack-support:user:U0123ABC")
            .is_none()
    );

    let other_thread = metadata(
        "slack-support",
        Some("slack-support:C0123ABC"),
        "slack-support:C0123ABC:1730000000.000009",
        "1730000000.000002",
    );
    assert!(
        linked
            .message_origin(&other_thread, "machine+slack-support:user:U0123ABC")
            .is_none()
    );
}
