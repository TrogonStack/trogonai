/// Largest base64 image payload accepted from one MCP content block.
pub const MAX_ENCODED_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Largest cumulative encoded image payload accepted from one MCP result.
pub const MAX_RESULT_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Most images accepted from one MCP result.
pub const MAX_TOOL_IMAGES: usize = 8;
