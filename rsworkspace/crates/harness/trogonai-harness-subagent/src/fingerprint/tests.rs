use super::*;
use crate::command::{CommandInput, CreateInput, LifecycleInput, MessageInput, MessageSendInput};
use crate::configuration::ChildAccess;
use crate::lifecycle::{LifecycleAction, Mode};
use crate::name::SubagentName;
use trogonai_harness_contracts::permission::PermissionMode;

fn command(input: CommandInput) -> Command {
    Command::validated(input).expect("the test builds valid commands")
}

fn creating(permission_mode: Option<PermissionMode>) -> Command {
    command(CommandInput {
        create: Some(CreateInput {
            name: Some("reviewer".to_owned()),
            mode: Some(Mode::Persistent),
            permission_mode,
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
}

fn creating_with(access: Option<crate::configuration::ChildAccess>) -> Command {
    command(CommandInput {
        create: Some(CreateInput {
            name: Some("reviewer".to_owned()),
            mode: Some(Mode::Persistent),
            access,
            ..CreateInput::default()
        }),
        ..CommandInput::default()
    })
}

#[test]
fn a_create_that_names_no_access_fingerprints_as_it_did_before_access_existed() {
    let omitted = creating_with(None);
    let Command::Create(create) = &omitted else {
        unreachable!("a create was built");
    };
    // The request hash exactly as it was taken before access existed.
    let input = OperationRequestFingerprintInput::new(&omitted, "root", "c1");
    let mut before = ContentHasher::new();
    before.update(REQUEST_DOMAIN);
    hash_preamble(&mut before, &input);
    before.update(b"create\0");
    hash_string(&mut before, create.configuration.name.as_str());
    hash_optional_string(&mut before, None);
    hash_optional_effort(&mut before, None);
    hash_string(&mut before, create.configuration.permission_mode.label());
    hash_notifications(&mut before, &create.configuration.notifications);
    hash_string(&mut before, create.mode.label());
    hash_optional_string(&mut before, None);

    let taken = RequestFingerprint::of(&input);
    assert_eq!(taken.as_hash(), before.finish());
    assert_eq!(
        taken,
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(
            &creating_with(Some(ChildAccess::Full)),
            "root",
            "c1"
        ))
    );
    let read_only = creating_with(Some(ChildAccess::ReadOnly));
    let read_only_input = OperationRequestFingerprintInput::new(&read_only, "root", "c1");
    assert_ne!(taken, RequestFingerprint::of(&read_only_input));
    assert!(
        RequestFingerprint::legacy_implicit_auto_create(&read_only_input).is_none(),
        "nothing committed before access existed can have been read-only"
    );
}

#[test]
fn the_same_ask_by_the_same_actor_fingerprints_alike() {
    let first = creating(None);
    let second = creating(None);
    assert_eq!(
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(&first, "root", "child-1")),
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(&second, "root", "child-1"))
    );
}

#[test]
fn a_different_actor_or_target_is_a_different_ask() {
    let asked = creating(None);
    let baseline = RequestFingerprint::of(&OperationRequestFingerprintInput::new(&asked, "root", "c1"));
    assert_ne!(
        baseline,
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(&asked, "other", "c1"))
    );
    assert_ne!(
        baseline,
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(&asked, "root", "c2"))
    );
    assert_ne!(
        baseline,
        RequestFingerprint::of(&OperationRequestFingerprintInput {
            source_id: Some("root"),
            ..OperationRequestFingerprintInput::new(&asked, "root", "c1")
        })
    );
}

#[test]
fn two_fields_that_run_together_are_still_two_fields() {
    let one = command(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: "ab".to_owned(),
                content: "c".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    });
    let other = command(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: "a".to_owned(),
                content: "bc".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    });
    assert_ne!(
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(&one, "root", "c1")),
        RequestFingerprint::of(&OperationRequestFingerprintInput::new(&other, "root", "c1"))
    );
}

#[test]
fn what_was_done_is_not_what_was_asked() {
    let asked = creating(None);
    let request = OperationRequestFingerprintInput::new(&asked, "root", "c1");
    let effect = OperationFingerprint::of(&OperationFingerprintInput {
        request,
        bootstrap_configuration: None,
    });
    assert_ne!(effect.as_hash(), RequestFingerprint::of(&request).as_hash());

    let configuration = Configuration::new(SubagentName::new("reviewer").expect("a name is a name"));
    assert_ne!(
        effect,
        OperationFingerprint::of(&OperationFingerprintInput {
            request,
            bootstrap_configuration: Some(&configuration),
        })
    );
}

#[test]
fn the_legacy_create_identity_is_only_for_a_create_that_named_no_mode() {
    let implicit = creating(None);
    let request = OperationRequestFingerprintInput::new(&implicit, "root", "c1");
    let legacy = RequestFingerprint::legacy_implicit_auto_create(&request).expect("a create with no mode");
    assert_ne!(legacy, RequestFingerprint::of(&request));

    let explicit = creating(Some(PermissionMode::Yolo));
    assert_eq!(
        RequestFingerprint::legacy_implicit_auto_create(&OperationRequestFingerprintInput::new(
            &explicit, "root", "c1"
        )),
        None
    );

    let other = command(CommandInput {
        lifecycle: Some(LifecycleInput {
            id: "c1".to_owned(),
            action: LifecycleAction::Cancel,
        }),
        ..CommandInput::default()
    });
    assert_eq!(
        RequestFingerprint::legacy_implicit_auto_create(&OperationRequestFingerprintInput::new(&other, "root", "c1")),
        None
    );
}
