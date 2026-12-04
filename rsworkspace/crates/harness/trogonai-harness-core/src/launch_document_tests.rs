use super::*;

fn launch_of(bytes: &[u8]) -> AppliedInteractiveLaunch {
    decode(bytes).expect("a valid document").launch
}

#[test]
fn a_default_launch_round_trips_through_an_empty_object() {
    let bytes = encode(&LaunchDocument::default());
    assert_eq!(bytes, b"{}");
    assert_eq!(decode(&bytes).expect("empty object decodes"), LaunchDocument::default());
}

#[test]
fn every_launch_modifier_survives_a_round_trip() {
    let document = LaunchDocument {
        launch: AppliedInteractiveLaunch {
            requested_resume: Some(LaunchResumeTarget::Id("session-7".to_owned())),
            upgrade_relaunch: true,
            record_requested: true,
            additional_directories: vec![PathBuf::from("/srv/one"), PathBuf::from("../two")],
            saved_directories_suppressed: true,
            provider_named: false,
        },
        model: Some(ModelId::new("provider/launch-model").expect("a model id")),
        permission_mode: Some(PermissionMode::Ask),
    };
    assert_eq!(decode(&encode(&document)).expect("round trip"), document);
}

#[test]
fn the_model_is_a_model_id_or_nothing() {
    assert_eq!(
        decode(br#"{"model":" rust/provider-model "}"#)
            .expect("a padded model id")
            .model,
        Some(ModelId::new("rust/provider-model").expect("a model id"))
    );
    assert_eq!(decode(b"{}").expect("no model").model, None);
    for bytes in [
        &br#"{"model":""}"#[..],
        br#"{"model":"   "}"#,
        br#"{"model":7}"#,
        br#"{"model":null}"#,
    ] {
        assert_eq!(
            decode(bytes),
            Err(LaunchDocumentError::InvalidField("model".to_owned())),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn the_permission_mode_is_typed_or_absent() {
    assert_eq!(
        decode(br#"{"permissionMode":"yolo"}"#)
            .expect("a named permission mode")
            .permission_mode,
        Some(PermissionMode::Yolo)
    );
    assert_eq!(decode(b"{}").expect("no mode").permission_mode, None);
    for bytes in [
        &br#"{"permissionMode":""}"#[..],
        br#"{"permissionMode":"code"}"#,
        br#"{"permissionMode":7}"#,
        br#"{"permissionMode":null}"#,
    ] {
        assert_eq!(
            decode(bytes),
            Err(LaunchDocumentError::InvalidField("permissionMode".to_owned())),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn the_resume_shorthands_are_the_two_named_targets() {
    assert_eq!(
        launch_of(br#"{"resume":"pick"}"#).requested_resume,
        Some(LaunchResumeTarget::Pick)
    );
    assert_eq!(
        launch_of(br#"{"resume":"last"}"#).requested_resume,
        Some(LaunchResumeTarget::Last)
    );
    assert_eq!(
        decode(br#"{"resume":"latest"}"#),
        Err(LaunchDocumentError::InvalidField("resume".to_owned()))
    );
    assert_eq!(
        decode(br#"{"resume":{"id":""}}"#),
        Err(LaunchDocumentError::InvalidField("resume".to_owned()))
    );
    assert_eq!(
        decode(br#"{"resume":{"id":"s","extra":true}}"#),
        Err(LaunchDocumentError::InvalidField("resume".to_owned()))
    );
}

#[test]
fn a_document_that_is_not_an_object_is_refused() {
    assert_eq!(decode(b""), Err(LaunchDocumentError::NotAnObject));
    assert_eq!(decode(b"[]"), Err(LaunchDocumentError::NotAnObject));
    assert_eq!(decode(b"not json"), Err(LaunchDocumentError::NotAnObject));
}

#[test]
fn a_misspelled_key_does_not_silently_launch_a_fresh_session() {
    assert_eq!(
        decode(br#"{"resumme":"last"}"#),
        Err(LaunchDocumentError::UnknownField("resumme".to_owned()))
    );
}

#[test]
fn fields_with_the_wrong_shape_are_refused() {
    assert_eq!(
        decode(br#"{"record":"yes"}"#),
        Err(LaunchDocumentError::InvalidField("record".to_owned()))
    );
    assert_eq!(
        decode(br#"{"additionalDirectories":"/one"}"#),
        Err(LaunchDocumentError::InvalidField("additionalDirectories".to_owned()))
    );
    assert_eq!(
        decode(br#"{"additionalDirectories":[""]}"#),
        Err(LaunchDocumentError::InvalidField("additionalDirectories".to_owned()))
    );
}
