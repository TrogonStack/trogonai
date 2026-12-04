/// The most bytes a child's name may take.
pub const MAX_NAME_BYTES: usize = 128;

/// The most bytes a persistent child agent may be called.
pub const MAX_AGENT_NAME_BYTES: usize = 64;

/// The most bytes of persistent instructions one child may carry.
pub const MAX_INSTRUCTIONS_BYTES: usize = 64 * 1024;

/// The most bytes a model name may take.
pub const MAX_MODEL_BYTES: usize = 256;

/// The most bytes a child's opening prompt may take.
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;

/// The most bytes one message to a child may take.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// The most bytes of the root user's own words a child turn may carry.
pub const MAX_ROOT_USER_EVIDENCE_BYTES: usize = 8 * 1024;

/// The most bytes a model failure diagnostic may take.
///
/// Kept under its historical public name until callers migrate to
/// `trogonai_harness_types::ModelFailureDiagnostic::MAX_BYTES`. It no longer constrains
/// [`crate::CancellationReason`].
pub const MAX_CANCELLATION_REASON_BYTES: usize = 256;

/// The most bytes an operation id may take.
pub const MAX_OPERATION_ID_BYTES: usize = 128;

/// The most tools, rules or grants in one ordinary admission list.
pub const MAX_ADMISSION_ITEMS: usize = 256;

/// The most bytes one admission list entry may take.
pub const MAX_ADMISSION_ITEM_BYTES: usize = 4096;

/// The most milestones one notification policy may name.
pub const MAX_MILESTONES: usize = 32;

/// The most stop conditions one notification policy may carry.
pub const MAX_STOP_CONDITIONS: usize = 8;

/// How many entries a page holds when nobody says.
pub const DEFAULT_PAGE_LIMIT: usize = 50;

/// The most entries one page may hold.
pub const MAX_PAGE_LIMIT: usize = 100;

/// The longest an inspection may wait for a child to settle.
pub const MAX_INSPECT_WAIT_MS: u64 = 60_000;

/// The most MCP tool identities a child may inherit across servers.
pub const MAX_ADMISSION_MCP_TOOLS: usize = 64 * 1024;

/// The most MCP servers a child may inherit.
pub const MAX_ADMISSION_MCP_SERVERS: usize = 256;

/// The total bytes of MCP aliases and captured identity strings a child may inherit.
pub const MAX_ADMISSION_MCP_BYTES: usize = 8 * 1024 * 1024;
