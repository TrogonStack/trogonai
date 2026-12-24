pub const VERCEL_POST_KEY_PREFIX: &str = "board.vercel.post.";
pub(crate) const DEFAULT_TASK_STATUS: crate::task::TaskStatus = crate::task::TaskStatus { state: None };
pub(crate) const CONNECTOR_KEY_MAX: usize = 64;
pub(crate) const EXTERNAL_CHANNEL_MAX: usize = 300;

pub(crate) const PICKER_IDS: &[&str] = &[
    "thumbs_up",
    "thumbs_down",
    "heart",
    "smile",
    "laugh",
    "check",
    "eyes",
    "clap",
    "party",
    "rocket",
    "100",
    "angry",
    "arrow_down",
    "arrow_left",
    "arrow_right",
    "arrow_up",
    "balloon",
    "beer",
    "bell",
    "black_circle",
    "blue_circle",
    "boom",
    "bug",
    "calendar",
    "chart_down",
    "chart_up",
    "clipboard",
    "clock",
    "cloud",
    "coffee",
    "confetti",
    "confused",
    "cool",
    "cry",
    "email",
    "exclamation",
    "facepalm",
    "file",
    "fire",
    "folder",
    "gear",
    "gift",
    "green_circle",
    "grimace",
    "hammer",
    "hourglass",
    "hug",
    "inbox",
    "info",
    "key",
    "lightbulb",
    "lightning",
    "link",
    "lock",
    "love_eyes",
    "medal",
    "megaphone",
    "memo",
    "mind_blown",
    "muscle",
    "neutral",
    "ok_hand",
    "outbox",
    "package",
    "pin",
    "pizza",
    "point_down",
    "point_left",
    "point_right",
    "point_up",
    "pray",
    "question",
    "rain",
    "rainbow",
    "raised_hands",
    "red_circle",
    "refresh",
    "relieved",
    "rolling_eyes",
    "rotating_light",
    "sad",
    "ship",
    "shrug",
    "sick",
    "sleeping",
    "snow",
    "sparkles",
    "speech_bubble",
    "star",
    "stop",
    "sun",
    "surprised",
    "thinking",
    "trophy",
    "unlock",
    "warning",
    "wave",
    "white_circle",
    "wink",
    "worried",
    "wrench",
    "x",
    "yellow_circle",
    "zany",
];

pub const GRAPH_ID: &str = "relationships";
pub(crate) const MAX_CHILDREN: usize = 100;
pub(crate) const MAX_SUB_LEVELS: usize = 8;

pub const MAX_FILES: usize = 8;
pub const MAX_FILE_BYTES: usize = 256 * 1024;
pub const MAX_UPLOAD_BYTES: usize = 512 * 1024;

pub const GRANT_RECIPIENT_LIMIT: usize = 32;

/// The longest session id a claim holder may record on a task.
pub(crate) const MAX_SESSION_BYTES: usize = 255;

/// Reference ids with this prefix are owned by GitHub automation. The
/// public workflow API must not let clients clear or replace them.
pub const GITHUB_AUTOMATION_REFERENCE_PREFIX: &str = "github-automation:";
pub const GITHUB_AUTOMATION_REFERENCE_KIND: &str = "github_automation";
