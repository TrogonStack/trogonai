use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-small";

#[test]
fn a_pure_image_inline_input_resolves_to_a_prompt_image() {
    let pending_images = Rc::new(RefCell::new(BTreeMap::new()));
    let inline = wit::InlineImage {
        media_type: "image/png".to_owned(),
        bytes: PNG.to_vec(),
    };

    let image = resolve_inline_image(inline, &pending_images).expect("a well-formed inline image resolves");

    assert_eq!(image.bytes, PNG);
    assert_eq!(image.media_type, "image/png");
    let sha256_hex = ContentHash::of(PNG).to_string();
    assert_eq!(pending_images.borrow().get(&sha256_hex), Some(&PNG.to_vec()));
}

#[test]
fn an_inline_image_with_no_bytes_is_rejected_with_actionable_guidance() {
    let pending_images = Rc::new(RefCell::new(BTreeMap::new()));
    let inline = wit::InlineImage {
        media_type: "image/png".to_owned(),
        bytes: Vec::new(),
    };

    let error = resolve_inline_image(inline, &pending_images).expect_err("empty bytes are never a valid image");

    assert_eq!(error, "the image has no bytes");
    assert!(pending_images.borrow().is_empty());
}

#[test]
fn an_inline_image_over_the_bounded_transport_limit_is_rejected() {
    let pending_images = Rc::new(RefCell::new(BTreeMap::new()));
    let mut bytes = PNG.to_vec();
    bytes.resize(MAX_EMBEDDED_IMAGE_BYTES + 1, 0);
    let inline = wit::InlineImage {
        media_type: "image/png".to_owned(),
        bytes,
    };

    let error = resolve_inline_image(inline, &pending_images).expect_err("bytes past the bound are never accepted");

    assert_eq!(error, "the image exceeds the bounded embedded transport limit");
}

#[test]
fn an_inline_image_declaring_an_unsupported_media_type_is_rejected() {
    let pending_images = Rc::new(RefCell::new(BTreeMap::new()));
    let inline = wit::InlineImage {
        media_type: "image/bmp".to_owned(),
        bytes: PNG.to_vec(),
    };

    let error = resolve_inline_image(inline, &pending_images)
        .expect_err("trogonai-agent only carries media types it can project to providers");

    assert_eq!(error, "the image's media type is not one trogonai supports");
}

#[test]
fn an_inline_image_whose_bytes_do_not_match_its_declared_media_type_is_corrupt() {
    let pending_images = Rc::new(RefCell::new(BTreeMap::new()));
    let inline = wit::InlineImage {
        media_type: "image/png".to_owned(),
        bytes: b"this is not a png".to_vec(),
    };

    let error = resolve_inline_image(inline, &pending_images)
        .expect_err("content that does not match its declared type is corrupt");

    assert_eq!(
        error,
        "the image's bytes are corrupt or do not match its declared media type"
    );
}

#[test]
fn an_artifact_image_whose_bytes_do_not_match_its_declared_digest_is_rejected() {
    let error = validate_embedded_image(PNG, "image/png", Some(&[0_u8; 32]))
        .expect_err("a digest mismatch is never trusted, host-declared or not");

    assert_eq!(error, ImageValidationError::DigestMismatch);
    assert_eq!(error.guidance(), "the image's bytes do not match its declared digest");
}

#[test]
fn an_artifact_image_whose_digest_matches_validates_with_its_canonical_media_type() {
    let sha256 = *ContentHash::of(PNG).as_bytes();

    let media_type = validate_embedded_image(PNG, "image/png", Some(&sha256))
        .expect("matching bytes, declared type, and digest all validate");

    assert_eq!(media_type, "image/png");
}
