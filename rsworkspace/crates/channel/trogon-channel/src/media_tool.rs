//! The contract between a bridge, which offers the media tool to every
//! session it opens, and the tool server the agent runs for it: what the
//! server and its tool are called, and which variables tell it whose files it
//! may open and where its settings are. Here because both sides depend on this
//! crate and must agree.

mod constants;

pub use constants::{ENV_CHANNEL_PREFIX, ENV_MEDIA_ACCOUNT, ENV_MEDIA_CONFIG, MEDIA_TOOL_SERVER, OPEN_ATTACHMENT_TOOL};
