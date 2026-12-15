use super::{SettingDescriptor, SettingValueKind, boolean};

/// The complete generic mutation and run-override allowlist.
pub const SETTINGS: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: "context",
        legacy: None,
        project: true,
        kind: SettingValueKind::Boolean,
    },
    SettingDescriptor {
        key: "max_agent_steps",
        legacy: None,
        project: true,
        kind: SettingValueKind::Unsigned { minimum: 0 },
    },
    SettingDescriptor {
        key: "max_subagent_steps",
        legacy: None,
        project: true,
        kind: SettingValueKind::Unsigned { minimum: 0 },
    },
    SettingDescriptor {
        key: "max_turn_tokens",
        legacy: None,
        project: true,
        kind: SettingValueKind::Unsigned { minimum: 0 },
    },
    SettingDescriptor {
        key: "max_running_subagents",
        legacy: None,
        project: true,
        kind: SettingValueKind::Unsigned { minimum: 0 },
    },
    SettingDescriptor {
        key: "max_session_tokens",
        legacy: None,
        project: true,
        kind: SettingValueKind::Unsigned { minimum: 0 },
    },
    SettingDescriptor {
        key: "subagent_worktrees",
        legacy: None,
        project: true,
        kind: SettingValueKind::Boolean,
    },
    SettingDescriptor {
        key: "project_notes",
        legacy: None,
        project: true,
        kind: SettingValueKind::Boolean,
    },
    SettingDescriptor {
        key: "session_history",
        legacy: None,
        project: true,
        kind: SettingValueKind::Boolean,
    },
    SettingDescriptor {
        key: "notes_review",
        legacy: None,
        project: true,
        kind: SettingValueKind::Boolean,
    },
    SettingDescriptor {
        key: "prompt_cache_keepalive",
        legacy: None,
        project: true,
        kind: SettingValueKind::Boolean,
    },
    SettingDescriptor {
        key: "max_tool_result_bytes",
        legacy: None,
        project: true,
        kind: SettingValueKind::Unsigned {
            minimum: trogonai_harness_tooling::OutputLimit::MIN_CONFIGURED_BYTES as u64,
        },
    },
    boolean("slash_menu_categories", None),
    boolean("collapse_tool_calls", None),
    boolean("session_titles", None),
    boolean("auto_upgrade", None),
    boolean("startup_scrollback", None),
    boolean("prompt_history.enabled", None),
    boolean("status_line.context", Some("statusLine.context")),
    boolean("status_line.session", Some("statusLine.session")),
    boolean("status_line.workspace", Some("statusLine.workspace")),
    boolean("status_line.plan", Some("statusLine.plan")),
    boolean("sound.turn_end", Some("notifications.turn_end")),
    boolean("sound.attention_required", Some("notifications.attention_required")),
    boolean("sound.max", Some("notifications.max")),
    SettingDescriptor {
        key: "theme",
        legacy: None,
        project: false,
        kind: SettingValueKind::Theme,
    },
    SettingDescriptor {
        key: "update_channel",
        legacy: None,
        project: false,
        kind: SettingValueKind::Channel,
    },
];
