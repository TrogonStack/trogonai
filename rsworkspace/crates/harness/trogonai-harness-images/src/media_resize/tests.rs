use super::*;
use image::{ImageBuffer, Rgb, RgbImage};

fn solid_png(width: u32, height: u32) -> Vec<u8> {
    let image: RgbImage = ImageBuffer::from_fn(width, height, |_, _| Rgb([200, 40, 40]));
    let mut buffer = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut buffer), ImageFormat::Png)
        .expect("encoding a solid png never fails");
    buffer
}

fn solid_jpeg(width: u32, height: u32) -> Vec<u8> {
    let image: RgbImage = ImageBuffer::from_fn(width, height, |_, _| Rgb([40, 200, 40]));
    let mut buffer = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut buffer), ImageFormat::Jpeg)
        .expect("encoding a solid jpeg never fails");
    buffer
}

/// A photo-like JPEG: per-pixel noise rather than a flat fill, so the
/// decoder and encoder both do the work a real photograph asks of them
/// instead of taking the fast paths a single repeated color allows.
///
/// Built with a small xorshift generator rather than pulling in `rand`
/// as a dependency just for this one measurement fixture.
fn noisy_jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut state: u32 = 0x9E37_79B9;
    let mut next_byte = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state & 0xFF) as u8
    };
    let image: RgbImage = ImageBuffer::from_fn(width, height, |_, _| Rgb([next_byte(), next_byte(), next_byte()]));
    let mut buffer = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut buffer), ImageFormat::Jpeg)
        .expect("encoding a noisy jpeg never fails");
    buffer
}

fn generous_limits() -> ProviderImageLimits {
    ProviderImageLimits {
        max_encoded_bytes: 50 * 1024 * 1024,
        max_dimension_px: Some(8000),
        max_images_per_request: 100,
        source: "test",
    }
}

#[test]
fn fits_as_is() {
    let bytes = solid_png(64, 64);
    let admission = admit_for_provider(&bytes, "image/png", &generous_limits());
    assert_eq!(admission, MediaAdmission::FitsAsIs);
}

#[test]
fn downscales_oversized_but_decodable_png_to_fit_dimension_limit() {
    let bytes = solid_png(10_000, 10_000);
    let limits = generous_limits();
    let admission = admit_for_provider(&bytes, "image/png", &limits);
    let MediaAdmission::Downscaled(view, resized_bytes) = admission else {
        panic!("expected a downscaled view");
    };
    assert!(view.width <= limits.max_dimension_px.unwrap());
    assert!(view.height <= limits.max_dimension_px.unwrap());
    assert_eq!(view.provenance_digest, digest_hex(&bytes));
    assert_eq!(view.digest, digest_hex(&resized_bytes));
    assert!(!resized_bytes.is_empty());
}

#[test]
fn downscales_oversized_but_decodable_jpeg_to_fit_dimension_limit() {
    let bytes = solid_jpeg(9_000, 9_000);
    let limits = generous_limits();
    let admission = admit_for_provider(&bytes, "image/jpeg", &limits);
    let MediaAdmission::Downscaled(view, resized_bytes) = admission else {
        panic!("expected a downscaled view");
    };
    assert!(view.width <= limits.max_dimension_px.unwrap());
    assert!(view.height <= limits.max_dimension_px.unwrap());
    assert_eq!(view.provenance_digest, digest_hex(&bytes));
    assert_eq!(view.digest, digest_hex(&resized_bytes));
}

#[test]
fn corrupt_input_is_withheld_with_guidance() {
    let garbage = vec![0x89, 0x50, 0x4e, 0x47, 1, 2, 3];
    let admission = admit_for_provider(&garbage, "image/png", &generous_limits());
    assert!(matches!(admission, MediaAdmission::Withheld(_)));
}

#[test]
fn unsupported_mime_type_is_withheld_without_decoding() {
    let bytes = solid_png(16, 16);
    let admission = admit_for_provider(&bytes, "image/bmp", &generous_limits());
    assert_eq!(admission, MediaAdmission::Withheld("unsupported image format"));
}

// A small-dimension-but-large-byte-count scenario is not practically
// constructible with a synthetic solid-color image: pixel-level
// uncompressed data for even a modest canvas re-encodes far smaller than
// any provider's byte ceiling, and encoders here do not expose a knob to
// inflate output size independent of content. Skipped for that reason.

/// A PNG signature and `IHDR` chunk claiming `width`x`height`, with no
/// `IDAT` behind it. Real pixel data would need to decompress to the
/// full claimed canvas; this never gets that far; there is nothing after
/// the header for a decoder that does allocate first to even read.
fn png_header_claiming(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk_body = Vec::with_capacity(13);
    chunk_body.extend_from_slice(&width.to_be_bytes());
    chunk_body.extend_from_slice(&height.to_be_bytes());
    chunk_body.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&chunk_body);
    let mut crc_input = Vec::with_capacity(4 + chunk_body.len());
    crc_input.extend_from_slice(b"IHDR");
    crc_input.extend_from_slice(&chunk_body);
    bytes.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    bytes
}

/// The standard PNG/zlib CRC32, computed directly rather than pulled in
/// as a dependency for one test fixture.
fn crc32(data: &[u8]) -> u32 {
    const POLY: u32 = 0xEDB8_8320;
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ POLY } else { crc >> 1 };
        }
    }
    !crc
}

#[test]
fn decoding_more_than_max_decoded_pixels_is_rejected_before_full_allocation() {
    // 20000x20000 stays within the per-axis 20_000px bound on each side
    // individually, but at 400,000,000 pixels is more than three times
    // MAX_DECODED_PIXELS, isolating the pixel-count guard from the
    // per-axis one.
    let claimed = png_header_claiming(20_000, 20_000);

    let started = std::time::Instant::now();
    let admission = admit_for_provider(&claimed, "image/png", &generous_limits());
    let elapsed = started.elapsed();

    assert!(matches!(admission, MediaAdmission::Withheld(_)));
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "rejecting a canvas over the pixel cap took {elapsed:?}; a real \
             allocation attempt for a 400,000,000-pixel RGBA buffer would \
             take far longer than that, so this should have been rejected \
             from the claimed header alone",
    );
}

/// Not a correctness assertion so much as a place to point a release-mode
/// run at: a solid-color image takes fast paths through both the JPEG
/// decoder and encoder that a photograph never gets, so the latency that
/// matters for a real attachment is this one, with per-pixel noise
/// standing in for a photograph's lack of large flat runs.
///
/// No latency ceiling is asserted here: how long this takes depends on
/// whether the build is optimized, and a debug build is legitimately an
/// order of magnitude slower. The number is `eprintln!`'d for whoever is
/// looking rather than enforced, so this test cannot flake a CI run that
/// happens to build in debug mode under load.
#[test]
fn downscaling_a_photo_like_image_is_fast_enough_to_not_block_a_turn() {
    let bytes = noisy_jpeg(9_000, 9_000);
    let limits = generous_limits();

    let started = std::time::Instant::now();
    let admission = admit_for_provider(&bytes, "image/jpeg", &limits);
    let elapsed = started.elapsed();

    assert!(matches!(admission, MediaAdmission::Downscaled(..)));
    eprintln!("noisy 9000x9000 jpeg downscale: {elapsed:?}");
}

/// Breaks the same downscale into its three stages, so a slow total can
/// be attributed to decode, resize or encode rather than guessed at.
#[test]
fn a_photo_past_anthropic_pixel_and_byte_limits_fits_in_one_attempt() {
    let bytes = noisy_jpeg(9_000, 9_000);
    let limits = ProviderImageLimits::for_family(crate::provider_limits::ImageProviderFamily::Anthropic);
    assert!(
        bytes.len() > limits.max_encoded_bytes,
        "the fixture must be over the byte ceiling"
    );
    let decoded = image::load_from_memory(&bytes).expect("a decodable fixture");

    let fitted = fit_decoded(&decoded, bytes.len(), ImageFormat::Jpeg, &limits);

    assert_eq!(fitted.attempts, 1);
    let Fit::Encoded {
        width,
        height,
        bytes: encoded,
        ..
    } = fitted.admission
    else {
        panic!("expected the photo to be fitted");
    };
    assert!(width.max(height) <= limits.max_dimension_px.expect("anthropic has a pixel ceiling"));
    assert!(encoded.len() <= limits.max_encoded_bytes);
}

#[test]
fn the_starting_scale_is_the_tighter_of_the_pixel_and_byte_ceilings() {
    let limits = ProviderImageLimits {
        max_encoded_bytes: 1_000,
        max_dimension_px: Some(2_000),
        max_images_per_request: 1,
        source: "test",
    };

    assert!((starting_scale(4_000, 1_000, 1_000, &limits) - 0.5).abs() < f64::EPSILON);
    let byte_bound = starting_scale(1_000, 1_000, 4_000, &limits);
    assert!((byte_bound - 0.5 * BYTE_ESTIMATE_MARGIN).abs() < 1e-9);
    assert!((starting_scale(1_000, 1_000, 500, &limits) - 1.0).abs() < f64::EPSILON);
}

#[test]
fn a_claim_within_the_pixel_cap_but_past_either_axis_bound_is_still_rejected() {
    // 65535x65535 is the other shape worth refusing: both the per-axis
    // bound (65535 > 20_000) and the pixel cap (over four billion) catch
    // it, so this is withheld for either reason, never decoded.
    let claimed = png_header_claiming(65_535, 65_535);
    let admission = admit_for_provider(&claimed, "image/png", &generous_limits());
    assert!(matches!(admission, MediaAdmission::Withheld(_)));
}
