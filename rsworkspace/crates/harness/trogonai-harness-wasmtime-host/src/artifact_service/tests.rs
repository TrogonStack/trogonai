//! Unit tests.

use super::*;
use crate::terminal::trogonstack::trogonai::artifacts::{EmbeddedResource, ResourceLink};

fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
    bytes.extend_from_slice(&3_u32.to_be_bytes());
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes
}

#[test]
fn release_removes_only_the_scopes_owned_artifact() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let reference = service
        .put(
            scope,
            Payload::Binary(BinaryContent {
                media_type: "image/png".to_owned(),
                data: png(),
            }),
            Lifetime::Session,
        )
        .expect("put");
    let resource = service.open(scope, &reference).expect("open");
    service.release(scope, &reference).expect("release");
    assert!(matches!(service.read(resource, 0, 64), Err(ArtifactError::NotFound)));
}

#[test]
fn image_load_verifies_media_digest_and_dimensions() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let reference = service
        .put(
            scope,
            Payload::Binary(BinaryContent {
                media_type: "image/png".to_owned(),
                data: png(),
            }),
            Lifetime::Session,
        )
        .expect("put");
    let (_, width, height) = service.image(scope, &reference).expect("image");
    assert_eq!((width, height), (3, 2));

    let mut forged = reference;
    forged.sha256[0] ^= 0xff;
    assert!(matches!(service.image(scope, &forged), Err(ArtifactError::Conflict)));
}

#[test]
fn capturing_an_image_keeps_verified_bytes_until_the_last_owner_releases_them() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let (reference, width, height) = service.capture_image(scope, png()).expect("capture");
    assert_eq!((width, height), (3, 2));
    assert_eq!(reference.media_type, "image/png");
    service.release(scope, &reference).expect("release");
    assert!(matches!(service.image(scope, &reference), Err(ArtifactError::NotFound)));
    assert!(matches!(
        service.capture_image(scope, b"not an image".to_vec()),
        Err(ArtifactError::InvalidFormat)
    ));
}

#[test]
fn invocation_artifacts_expire_when_the_last_scope_closes() {
    let service = ArtifactService::default();
    let first_scope = service.current_scope().expect("first scope");
    let second_scope = service.current_scope().expect("second scope");
    let reference = service
        .put(
            first_scope,
            Payload::Binary(BinaryContent {
                media_type: "application/octet-stream".to_owned(),
                data: b"invocation".to_vec(),
            }),
            Lifetime::Invocation,
        )
        .expect("put");

    service.drop_scope(first_scope);
    let resource = service
        .open(second_scope, &reference)
        .expect("artifact remains while a scope is live");
    service.drop_artifact(resource);
    service.drop_scope(second_scope);

    let later_scope = service.current_scope().expect("later scope");
    assert!(matches!(
        service.open(later_scope, &reference),
        Err(ArtifactError::NotFound)
    ));
}

#[test]
fn session_artifacts_survive_scope_resource_turnover() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let reference = service
        .put(
            scope,
            Payload::Binary(BinaryContent {
                media_type: "application/octet-stream".to_owned(),
                data: b"session".to_vec(),
            }),
            Lifetime::Session,
        )
        .expect("put");
    service.drop_scope(scope);

    let resumed_scope = service.current_scope().expect("resumed scope");
    let resource = service
        .open(resumed_scope, &reference)
        .expect("session artifact remains in the host service");
    let chunk = service.read(resource, 0, 64).expect("read");
    assert_eq!(chunk.bytes, b"session");
    assert!(chunk.end);
}

#[test]
fn references_from_another_host_scope_are_denied() {
    let owner = ArtifactService::default();
    let owner_scope = owner.current_scope().expect("owner scope");
    let reference = owner
        .put(
            owner_scope,
            Payload::Binary(BinaryContent {
                media_type: "application/octet-stream".to_owned(),
                data: b"private".to_vec(),
            }),
            Lifetime::Session,
        )
        .expect("put");
    let other = ArtifactService::default();
    let other_scope = other.current_scope().expect("other scope");

    assert!(matches!(
        other.open(other_scope, &reference),
        Err(ArtifactError::Denied)
    ));
    assert!(matches!(
        other.retain(other_scope, &reference),
        Err(ArtifactError::Denied)
    ));
    assert!(matches!(
        other.release(other_scope, &reference),
        Err(ArtifactError::Denied)
    ));
}
fn binary_payload(bytes: Vec<u8>) -> Payload {
    Payload::Binary(BinaryContent {
        media_type: "application/octet-stream".to_owned(),
        data: bytes,
    })
}

#[test]
fn retained_artifact_count_refuses_empty_payloads_and_recovers_after_release() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let artifacts = (0..1_024)
        .map(|_| {
            service
                .put(scope, binary_payload(Vec::new()), Lifetime::Session)
                .expect("artifact within host count ceiling")
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        service.put(scope, binary_payload(Vec::new()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    assert!(matches!(
        service.put(u32::MAX, binary_payload(Vec::new()), Lifetime::Session),
        Err(ArtifactError::Denied)
    ));
    let existing = service
        .open(scope, &artifacts[1])
        .expect("existing reference remains usable");
    assert!(service.read(existing, 0, 1).expect("existing bytes").bytes.is_empty());
    service.release(scope, &artifacts[0]).expect("release one artifact");
    let replacement = service
        .put(scope, binary_payload(Vec::new()), Lifetime::Session)
        .expect("release restores count capacity");
    assert_ne!(replacement.id.value, artifacts[0].id.value);
    assert!(matches!(
        service.put(scope, binary_payload(Vec::new()), Lifetime::Invocation),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn retained_artifact_bytes_follow_ownership_release_and_invocation_cleanup() {
    let service = ArtifactService::default();
    let first_scope = service.current_scope().expect("first scope");
    let second_scope = service.current_scope().expect("second scope");
    let mut artifacts = Vec::new();
    for index in 0..8 {
        let lifetime = if index < 4 {
            Lifetime::Session
        } else {
            Lifetime::Invocation
        };
        artifacts.push(
            service
                .put(first_scope, binary_payload(vec![7; 8 * 1024 * 1024]), lifetime)
                .expect("payload within aggregate byte ceiling"),
        );
    }
    assert!(matches!(
        service.put(first_scope, binary_payload(vec![1]), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    let handle = service
        .open(first_scope, &artifacts[1])
        .expect("retained session artifact");
    assert_eq!(service.read(handle, 0, 1).expect("preserved bytes").bytes, vec![7]);
    service.drop_artifact(handle);
    assert!(matches!(
        service.put(first_scope, binary_payload(vec![1]), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service
        .release(first_scope, &artifacts[0])
        .expect("explicit release restores bytes");
    service
        .put(first_scope, binary_payload(vec![8; 8 * 1024 * 1024]), Lifetime::Session)
        .expect("exact released bytes can be replaced");
    service.drop_scope(first_scope);
    assert!(matches!(
        service.put(second_scope, binary_payload(vec![1]), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service.drop_scope(second_scope);
    let resumed_scope = service.current_scope().expect("resumed scope");
    assert!(service.open(resumed_scope, &artifacts[1]).is_ok());
    assert!(matches!(
        service.open(resumed_scope, &artifacts[4]),
        Err(ArtifactError::NotFound)
    ));
    for _ in 0..4 {
        service
            .put(
                resumed_scope,
                binary_payload(vec![9; 8 * 1024 * 1024]),
                Lifetime::Session,
            )
            .expect("last scope drop returns only invocation bytes");
    }
    assert!(matches!(
        service.put(resumed_scope, binary_payload(vec![1]), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn resetting_artifact_service_releases_retained_count_and_invalidates_old_scope() {
    let mut service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    for _ in 0..1_024 {
        service
            .put(scope, binary_payload(Vec::new()), Lifetime::Session)
            .expect("fill count ceiling");
    }
    assert!(matches!(
        service.put(scope, binary_payload(Vec::new()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service.reset();
    assert!(matches!(
        service.put(scope, binary_payload(Vec::new()), Lifetime::Session),
        Err(ArtifactError::Denied)
    ));
    let scope = service.current_scope().expect("new scope");
    for _ in 0..1_024 {
        service
            .put(scope, binary_payload(Vec::new()), Lifetime::Session)
            .expect("reset restores entire count budget");
    }
    assert!(matches!(
        service.put(scope, binary_payload(Vec::new()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn scope_admission_is_bounded_without_evicting_existing_owners() {
    let service = ArtifactService::default();
    let scopes = (0..64)
        .map(|_| service.current_scope().expect("scope within ceiling"))
        .collect::<Vec<_>>();
    let reference = service
        .put(scopes[0], binary_payload(b"retained".to_vec()), Lifetime::Session)
        .expect("existing artifact");
    assert!(matches!(service.current_scope(), Err(ArtifactError::TooLarge)));
    let resource = service
        .open(scopes[1], &reference)
        .expect("existing owner remains usable");
    assert_eq!(
        service.read(resource, 0, 64).expect("retained bytes").bytes,
        b"retained"
    );
    service.drop_scope(scopes[0]);
    let replacement = service.current_scope().expect("drop restores one scope slot");
    assert_ne!(replacement, scopes[0]);
    assert!(matches!(
        service.open(scopes[0], &reference),
        Err(ArtifactError::Denied)
    ));
    assert!(matches!(service.current_scope(), Err(ArtifactError::TooLarge)));
}

#[test]
fn open_handle_admission_preserves_reference_errors_and_recovers_after_release() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let reference = service
        .put(scope, binary_payload(b"retained".to_vec()), Lifetime::Session)
        .expect("artifact");
    let other = service
        .put(scope, binary_payload(b"other".to_vec()), Lifetime::Session)
        .expect("other artifact");
    let handles = (0..1_024)
        .map(|_| service.open(scope, &reference).expect("handle within ceiling"))
        .collect::<Vec<_>>();
    assert!(matches!(service.open(scope, &reference), Err(ArtifactError::TooLarge)));
    assert!(matches!(service.open(u32::MAX, &reference), Err(ArtifactError::Denied)));
    let mut foreign = reference.clone();
    foreign.scope_id.value.push_str("-other");
    assert!(matches!(service.open(scope, &foreign), Err(ArtifactError::Denied)));
    let mut forged = reference.clone();
    forged.sha256[0] ^= 0xff;
    assert!(matches!(service.open(scope, &forged), Err(ArtifactError::Conflict)));
    let mut absent = reference.clone();
    absent.id.value.push_str("-absent");
    assert!(matches!(service.open(scope, &absent), Err(ArtifactError::NotFound)));
    assert_eq!(
        service.read(handles[1], 0, 64).expect("existing handle").bytes,
        b"retained"
    );
    service.drop_artifact(handles[0]);
    service.open(scope, &other).expect("handle drop restores one slot");
    assert!(matches!(service.open(scope, &other), Err(ArtifactError::TooLarge)));
    service
        .release(scope, &reference)
        .expect("release removes its outstanding handles");
    assert!(matches!(service.read(handles[1], 0, 64), Err(ArtifactError::NotFound)));
    for _ in 0..1_023 {
        service
            .open(scope, &other)
            .expect("release restores every removed handle slot");
    }
    assert!(matches!(service.open(scope, &other), Err(ArtifactError::TooLarge)));
}

#[test]
fn invocation_cleanup_returns_handle_slots_without_discarding_session_owners() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let session = service
        .put(scope, binary_payload(b"session".to_vec()), Lifetime::Session)
        .expect("session artifact");
    let invocation = service
        .put(scope, binary_payload(b"invocation".to_vec()), Lifetime::Invocation)
        .expect("invocation artifact");
    let session_handle = service.open(scope, &session).expect("session handle");
    for _ in 0..1_023 {
        service
            .open(scope, &invocation)
            .expect("invocation handle within ceiling");
    }
    assert!(matches!(service.open(scope, &session), Err(ArtifactError::TooLarge)));
    service.drop_scope(scope);
    let next_scope = service.current_scope().expect("next scope");
    assert_eq!(
        service
            .read(session_handle, 0, 64)
            .expect("session owner survives")
            .bytes,
        b"session"
    );
    assert!(matches!(
        service.open(next_scope, &invocation),
        Err(ArtifactError::NotFound)
    ));
    for _ in 0..1_023 {
        service
            .open(next_scope, &session)
            .expect("only invocation handles were reclaimed");
    }
    assert!(matches!(
        service.open(next_scope, &session),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn reset_restores_scope_and_handle_capacity_and_invalidates_prior_resources() {
    let mut service = ArtifactService::default();
    let scopes = (0..64)
        .map(|_| service.current_scope().expect("scope within ceiling"))
        .collect::<Vec<_>>();
    let reference = service
        .put(scopes[0], binary_payload(Vec::new()), Lifetime::Session)
        .expect("artifact");
    let handles = (0..1_024)
        .map(|_| service.open(scopes[0], &reference).expect("handle within ceiling"))
        .collect::<Vec<_>>();
    assert!(matches!(service.current_scope(), Err(ArtifactError::TooLarge)));
    assert!(matches!(
        service.open(scopes[0], &reference),
        Err(ArtifactError::TooLarge)
    ));
    service.reset();
    assert!(service.info(handles[0]).is_none());
    assert!(matches!(
        service.open(scopes[0], &reference),
        Err(ArtifactError::Denied)
    ));
    let scopes = (0..64)
        .map(|_| service.current_scope().expect("reset scope capacity"))
        .collect::<Vec<_>>();
    assert!(matches!(
        service.open(scopes[0], &reference),
        Err(ArtifactError::Denied)
    ));
    let reference = service
        .put(scopes[0], binary_payload(Vec::new()), Lifetime::Session)
        .expect("fresh artifact");
    for _ in 0..1_024 {
        service.open(scopes[0], &reference).expect("reset handle capacity");
    }
    assert!(matches!(service.current_scope(), Err(ArtifactError::TooLarge)));
    assert!(matches!(
        service.open(scopes[0], &reference),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn failed_image_measurement_does_not_consume_retained_artifact_capacity() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let control = service
        .put(scope, binary_payload(b"existing".to_vec()), Lifetime::Session)
        .expect("existing artifact");
    let malformed = [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        b"GIF89a".to_vec(),
        b"\xff\xd8\xff".to_vec(),
        b"RIFFQ7m2WEBP".to_vec(),
    ];
    for attempt in 0..1_024 {
        assert!(
            matches!(
                service.capture_image(scope, malformed[attempt % malformed.len()].clone()),
                Err(ArtifactError::InvalidFormat)
            ),
            "failed measurement {attempt} must remain a format refusal"
        );
    }
    let resource = service.open(scope, &control).expect("control artifact remains owned");
    assert_eq!(service.read(resource, 0, 64).expect("control bytes").bytes, b"existing");
    for _ in 0..1_022 {
        service
            .put(scope, binary_payload(Vec::new()), Lifetime::Session)
            .expect("failed captures must leave every free slot available");
    }
    let (reference, width, height) = service
        .capture_image(scope, png())
        .expect("valid capture takes the last retained slot");
    assert_eq!((width, height), (3, 2));
    assert_eq!(
        service
            .image(scope, &reference)
            .expect("valid retained image")
            .0
            .id
            .value,
        reference.id.value
    );
    assert!(matches!(
        service.capture_image(scope, png()),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn image_capture_keeps_scope_and_capacity_refusals_before_measurement_errors() {
    let service = ArtifactService::default();
    let malformed = b"\x89PNG\r\n\x1a\n".to_vec();
    assert!(matches!(
        service.capture_image(u32::MAX, malformed.clone()),
        Err(ArtifactError::Denied)
    ));
    let scope = service.current_scope().expect("scope");
    for _ in 0..1_024 {
        service
            .put(scope, binary_payload(Vec::new()), Lifetime::Session)
            .expect("fill retained slots");
    }
    assert!(matches!(
        service.capture_image(scope, malformed),
        Err(ArtifactError::TooLarge)
    ));
}

fn metadata_payload(media_type: String) -> Payload {
    Payload::Binary(BinaryContent {
        media_type,
        data: Vec::new(),
    })
}

#[test]
fn media_type_metadata_admission_counts_utf8_bytes_and_preserves_scope_errors() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let boundary = "é".repeat(512);
    let reference = service
        .put(scope, metadata_payload(boundary.clone()), Lifetime::Session)
        .expect("exact metadata byte limit");
    assert_eq!(reference.media_type, boundary);
    assert!(matches!(
        service.put(scope, metadata_payload("é".repeat(513)), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    assert!(matches!(
        service.put(scope, metadata_payload("x".repeat(1_025)), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    assert!(matches!(
        service.put(u32::MAX, metadata_payload("x".repeat(1_025)), Lifetime::Session),
        Err(ArtifactError::Denied)
    ));
    let handle = service
        .open(scope, &reference)
        .expect("boundary reference remains owned");
    assert_eq!(service.info(handle).expect("reference").media_type, boundary);
    assert!(service.read(handle, 0, 1).expect("empty payload").bytes.is_empty());
}

#[test]
fn retained_metadata_refuses_empty_payloads_and_recovers_only_when_ownership_ends() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let references = (0..256)
        .map(|_| {
            service
                .put(scope, metadata_payload("m".repeat(1_024)), Lifetime::Session)
                .expect("metadata within aggregate limit")
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    assert!(matches!(
        service.put(u32::MAX, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::Denied)
    ));
    let handle = service.open(scope, &references[1]).expect("existing artifact");
    assert!(service.read(handle, 0, 1).expect("preserved payload").bytes.is_empty());
    service.drop_artifact(handle);
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service.release(scope, &references[0]).expect("release metadata owner");
    service
        .put(scope, metadata_payload("n".repeat(1_024)), Lifetime::Session)
        .expect("exact released metadata can be replaced");
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    assert!(service.open(scope, &references[1]).is_ok());
}

#[test]
fn last_scope_cleanup_restores_only_invocation_metadata_capacity() {
    let service = ArtifactService::default();
    let first_scope = service.current_scope().expect("first scope");
    let second_scope = service.current_scope().expect("second scope");
    let mut session = None;
    let mut invocation = None;
    for index in 0..256 {
        let lifetime = if index < 128 {
            Lifetime::Session
        } else {
            Lifetime::Invocation
        };
        let reference = service
            .put(first_scope, metadata_payload("m".repeat(1_024)), lifetime)
            .expect("metadata within aggregate limit");
        if index == 0 {
            session = Some(reference);
        } else if index == 128 {
            invocation = Some(reference);
        }
    }
    let session = session.expect("session artifact");
    let invocation = invocation.expect("invocation artifact");
    service.drop_scope(first_scope);
    assert!(matches!(
        service.put(second_scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service.drop_scope(second_scope);
    let scope = service.current_scope().expect("resumed scope");
    assert!(service.open(scope, &session).is_ok());
    assert!(matches!(service.open(scope, &invocation), Err(ArtifactError::NotFound)));
    for _ in 0..128 {
        service
            .put(scope, metadata_payload("n".repeat(1_024)), Lifetime::Session)
            .expect("only invocation metadata was reclaimed");
    }
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn reset_restores_the_entire_retained_metadata_budget() {
    let mut service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let mut prior = None;
    for _ in 0..256 {
        prior = Some(
            service
                .put(scope, metadata_payload("m".repeat(1_024)), Lifetime::Session)
                .expect("fill metadata budget"),
        );
    }
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service.reset();
    let scope = service.current_scope().expect("new scope");
    assert!(matches!(
        service.open(scope, &prior.expect("prior reference")),
        Err(ArtifactError::Denied)
    ));
    for _ in 0..256 {
        service
            .put(scope, metadata_payload("n".repeat(1_024)), Lifetime::Session)
            .expect("reset metadata budget");
    }
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn rich_content_media_type_counts_toward_the_same_metadata_budget() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let references = (0..256)
        .map(|_| {
            service
                .put(scope, metadata_payload("m".repeat(1_024)), Lifetime::Session)
                .expect("fill metadata budget")
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        service.put(scope, Payload::RichContent(Vec::new()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
    service.release(scope, &references[0]).expect("free metadata");
    let rich = service
        .put(scope, Payload::RichContent(Vec::new()), Lifetime::Session)
        .expect("fixed media type fits the released metadata");
    assert!(!rich.media_type.is_empty() && rich.media_type.len() < 1_024);
    assert!(matches!(
        service.put(
            scope,
            metadata_payload("m".repeat(1_024 - rich.media_type.len() + 1)),
            Lifetime::Session
        ),
        Err(ArtifactError::TooLarge)
    ));
    service
        .put(
            scope,
            metadata_payload("m".repeat(1_024 - rich.media_type.len())),
            Lifetime::Session,
        )
        .expect("exact remaining metadata capacity");
    assert!(matches!(
        service.put(scope, metadata_payload("m".to_owned()), Lifetime::Session),
        Err(ArtifactError::TooLarge)
    ));
}

#[test]
fn admitted_media_type_references_do_not_keep_unused_input_capacity() {
    let service = ArtifactService::default();
    let scope = service.current_scope().expect("scope");
    let mut media_type = String::with_capacity(1024 * 1024);
    media_type.push_str("application/octet-stream");
    let reference = service
        .put(scope, metadata_payload(media_type), Lifetime::Session)
        .expect("small metadata value");
    assert_eq!(reference.media_type, "application/octet-stream");
    assert!(reference.media_type.capacity() <= 1_024);
    let handle = service.open(scope, &reference).expect("owned reference");
    assert!(service.info(handle).expect("stored reference").media_type.capacity() <= 1_024);
}

mod search_work_tests;

#[test]
fn rich_content_serializes_to_the_bytes_the_json_macro_produced() {
    let content = vec![
        Content {
            value: ContentValue::Text("hi".to_owned()),
            annotations_json: None,
            metadata_json: Some("{}".to_owned()),
        },
        Content {
            value: ContentValue::Json("[1]".to_owned()),
            annotations_json: Some("{\"a\":1}".to_owned()),
            metadata_json: None,
        },
        Content {
            value: ContentValue::Image(BinaryContent {
                media_type: "image/png".to_owned(),
                data: vec![1, 2, 3],
            }),
            annotations_json: None,
            metadata_json: None,
        },
        Content {
            value: ContentValue::Audio(BinaryContent {
                media_type: "audio/wav".to_owned(),
                data: vec![4, 5],
            }),
            annotations_json: None,
            metadata_json: None,
        },
        Content {
            value: ContentValue::ResourceLink(ResourceLink {
                uri: "file:///a".to_owned(),
                name: "a".to_owned(),
                title: Some("A".to_owned()),
                description: None,
                media_type: Some("text/plain".to_owned()),
                size: Some(7),
                icons_json: None,
            }),
            annotations_json: None,
            metadata_json: None,
        },
        Content {
            value: ContentValue::Embedded(EmbeddedResource {
                uri: "file:///b".to_owned(),
                media_type: None,
                data: vec![1, 2, 3],
                text: true,
            }),
            annotations_json: None,
            metadata_json: None,
        },
    ];
    let (format, media_type, bytes) = encode_payload(Payload::RichContent(content)).expect("encodes");
    assert!(matches!(format, Format::TrogonaiRichContentV1));
    assert_eq!(media_type, "application/vnd.trogonstack.trogonai-rich-content+json");
    assert_eq!(
        String::from_utf8(bytes).expect("utf8"),
        concat!(
            r#"{"type":"trogonai-rich-content-v1","content":["#,
            r#"{"value":{"type":"text","text":"hi"},"annotations":null,"metadata":"{}"},"#,
            r#"{"value":{"type":"json","json":"[1]"},"annotations":"{\"a\":1}","metadata":null},"#,
            r#"{"value":{"type":"image","mediaType":"image/png","data":"AQID"},"annotations":null,"metadata":null},"#,
            r#"{"value":{"type":"audio","mediaType":"audio/wav","data":"BAU="},"annotations":null,"metadata":null},"#,
            r#"{"value":{"type":"resource-link","uri":"file:///a","name":"a","title":"A","description":null,"mediaType":"text/plain","size":7,"icons":null},"annotations":null,"metadata":null},"#,
            r#"{"value":{"type":"embedded-resource","uri":"file:///b","mediaType":null,"data":"AQID","text":true},"annotations":null,"metadata":null}"#,
            r#"]}"#,
        )
    );
}
