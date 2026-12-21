use super::*;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

#[test]
fn tool_images_validate_data_and_declared_media_type() {
    assert!(validate_image(PNG, "image/png").is_ok());
    assert_eq!(validate_image(PNG, "image/jpeg"), Err(ImageDataError::InvalidImage));
    assert_eq!(
        validate_image("not base64", "image/png"),
        Err(ImageDataError::InvalidImage)
    );
}

#[test]
fn opening_bytes_name_the_format_a_file_really_is() {
    assert_eq!(
        detect_media_type_from_bytes(b"\x89PNG\r\n\x1a\ntrogonai-image-marker"),
        Some("image/png")
    );
    assert_eq!(
        detect_media_type_from_bytes(b"\xff\xd8\xfftrogonai-jpeg-marker"),
        Some("image/jpeg")
    );
    assert_eq!(detect_media_type_from_bytes(b"GIF89arest"), Some("image/gif"));
    assert_eq!(detect_media_type_from_bytes(b"RIFFQ7m2WEBPrest"), Some("image/webp"));
    assert_eq!(detect_media_type_from_bytes(b"nothing"), None);
}

#[test]
fn a_header_shorter_than_the_magic_it_would_match_is_not_that_format() {
    assert_eq!(detect_media_type_from_bytes(b"\x89PNG"), None);
    assert_eq!(detect_media_type_from_bytes(b"RIFFQ7m2"), None);
}

#[test]
fn the_conservative_request_image_count_is_what_one_result_may_carry() {
    assert_eq!(
        trogonai_harness_types::ProviderImageLimits::conservative_fallback().max_images_per_request,
        MAX_TOOL_IMAGES
    );
}
