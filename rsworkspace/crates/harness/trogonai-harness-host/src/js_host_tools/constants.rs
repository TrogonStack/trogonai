/// Largest payload the embedder bridge accepts in one write.
pub const BRIDGE_MAX_RESULT_BYTES: usize = 64 * 1024;

/// Largest cumulative encoded image payload accepted from one host tool answer.
pub const MAX_RESULT_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Largest base64 image payload accepted from one content block.
pub const MAX_ENCODED_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Most images accepted from one host tool answer.
pub const MAX_TOOL_IMAGES: usize = 8;
