//! Fixed limits and text the terminal component shares.

/// The terminal bell: the one byte a guest can put into the room.
pub(crate) const BELL: &[u8] = b"\x07";

pub(crate) const MAX_PROGRESS_EVENTS: usize = 64;

pub(crate) const MAX_STORED_HISTORY_TURNS: usize = 100_000;

pub(crate) const MAX_MODEL_NAME_BYTES: usize = 256;

pub(crate) const MAX_SESSION_BYTES: usize = 16 * 1024 * 1024;

pub(crate) const MAX_SESSION_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// Config-store id under which the accepted model is persisted.
pub(crate) const MODEL_CONFIG_ID: &str = "model";

pub(crate) const MODE_CONFIG_ID: &str = "mode";

pub(crate) const REFUSED: &str = "this session cannot do that";

pub(crate) const HELP: &str = "\
commands: /help /quit /clear /new /reset /resume /model /models /permissions /mcp /image /usage
anything else is refused";

/// The tools the terminal offers over the host's MCP broker: searching the
/// catalogue, selecting a tool to call, and running a code-mode program that
/// calls them. The selected tools themselves are offered by the shared loop,
/// from what was selected.
pub(crate) const MCP_META_TOOLS: [&str; 3] = [
    "mcp_search_tools",
    "mcp_select_tool",
    trogonai_harness_types::script_tool::SCRIPT_TOOL_NAME,
];

pub(crate) const PREFIX: &str = "trogonai-artifact:";

/// The most bytes of a server or tool name the listing quotes back.
pub(crate) const NAME_ECHO_LIMIT: usize = 128;

/// Subcommands the native `/mcp` offers that this guest cannot.
pub(crate) const HOST_ONLY_SUBCOMMANDS: [&str; 8] = [
    "add", "remove", "auth", "logout", "path", "reload", "resource", "prompt",
];

pub(crate) const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";

/// The most changes a turn holds staged with the host at once.
pub(crate) const MAX_PENDING: usize = 16;

/// How many provider events the stream bridge queues before the host stream waits for the reader.
pub(crate) const EVENT_BACKLOG: usize = 1024;
