use serde::{Deserialize, Serialize};

/// What a lease's egress proxy answers to a verdict sent for a held request.
///
/// `unknown` means no request is held under that id any more: it was settled, its ticket expired, or it never
/// existed. The verdict changed nothing. `malformed` means the verdict did not parse; the request it named was
/// refused.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum HeldVerdictReply {
    Applied,
    Unknown,
    Malformed,
}
