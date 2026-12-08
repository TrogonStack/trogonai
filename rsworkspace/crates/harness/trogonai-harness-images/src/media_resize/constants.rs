/// Decoded images past this many pixels are rejected before any pixel
/// buffer is allocated, however the claimed width and height are split
/// between the two axes.
///
/// [`ModelFamily::Anthropic`] documents the widest per-side ceiling
/// in [`ProviderImageLimits`]'s table, 8000px, which is 64,000,000 pixels at
/// worst (a square canvas). This is set comfortably above that so a
/// legitimate oversized-but-decodable photo still reaches the downscale path
/// below rather than being withheld at the decoder, while a canvas claiming
/// something like 65535x65535 (over four billion pixels) is rejected
/// outright, long before this module tries to shrink it.
///
/// [`ModelFamily::Anthropic`]: trogonai_harness_types::ModelFamily::Anthropic
/// [`ProviderImageLimits`]: trogonai_harness_types::ProviderImageLimits
pub(super) const MAX_DECODED_PIXELS: u64 = 120_000_000;

/// Bytes one decoded pixel occupies in the worst case this module decodes
/// into: four channels (RGBA) at one byte each.
pub(super) const WORST_CASE_BYTES_PER_PIXEL: u64 = 4;

/// How much over the raw pixel buffer's exact size `max_alloc` leaves for
/// the decoder's own scratch space, such as row buffers and intermediate
/// color conversions, rather than only the output buffer.
pub(super) const DECODE_SCRATCH_MULTIPLIER: u64 = 2;

/// Most encodes tried before an image that still will not fit is withheld;
/// the first starts from [`starting_scale`], and each retry halves it.
pub(super) const MAX_DOWNSCALE_ATTEMPTS: u32 = 4;

/// Encoded bytes track pixel count, which shrinks with the square of the
/// scale; this margin leaves room for a re-encode that compresses worse
/// than the original did, so the first attempt is the one that fits.
pub(super) const BYTE_ESTIMATE_MARGIN: f64 = 0.9;
