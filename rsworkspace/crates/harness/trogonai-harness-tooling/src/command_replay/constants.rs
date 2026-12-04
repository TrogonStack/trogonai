/// What framed replay bytes begin with.
pub const REPLAY_MAGIC: &[u8; 8] = b"TGRPLY01";

/// How many bytes each frame's header takes: one for the stream, eight for the
/// payload length.
pub const FRAME_HEADER_BYTES: usize = 9;

/// The largest payload one frame may carry.
pub const MAX_FRAME_PAYLOAD_BYTES: usize = 1024 * 1024;

/// The suffix every spooled replay is stored under.
pub const SPOOL_SUFFIX: &str = ".bin";

/// The longest replay handle a model-facing notice may carry.
pub const MAX_PUBLIC_HANDLE_BYTES: usize = 128;

pub(super) const MODEL_HANDLE_PREFIX: &str = "\n<command_output_handle>";

pub(super) const MODEL_HANDLE_SUFFIX: &str =
    "</command_output_handle>\nFull captured command output is available through read_tool_result with this handle.";

/// How many bytes a model output must reserve for a replay handle notice.
pub const MODEL_HANDLE_NOTICE_RESERVE_BYTES: usize =
    MODEL_HANDLE_PREFIX.len() + MAX_PUBLIC_HANDLE_BYTES + MODEL_HANDLE_SUFFIX.len();

/// Why a store with no session behind it refuses to save a command's output.
pub(super) const UNSAVED_REPLAY: &str = "there is no session to save command output in";
