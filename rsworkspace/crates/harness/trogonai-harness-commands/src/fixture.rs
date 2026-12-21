//! Registries the tests read, standing in for the ones the product builds.

use crate::spec::{
    SlashCatalogEntry, SlashKind, SlashPresentationCategory, SlashRegistry, SlashSpec, TopLevelExample, TopLevelFlag,
    TopLevelHelpEntry, TopLevelHelpGroup, TopLevelKind, TopLevelRegistry, TopLevelResource, TopLevelSpec,
};

pub(crate) static SLASH_SPECS: [SlashSpec; 10] = [
    SlashSpec::new(SlashKind::Quit, "/quit")
        .with_aliases(&["/exit"])
        .listed(SlashCatalogEntry::new(
            "/quit",
            "Leave trogonai",
            SlashPresentationCategory::Session,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::Help, "/help")
        .listed(SlashCatalogEntry::new(
            "/help",
            "Show what the commands are",
            SlashPresentationCategory::General,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::Model, "/model")
        .listed(SlashCatalogEntry::new(
            "/model [query]",
            "Choose the model",
            SlashPresentationCategory::Model,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Models, "/models").listed(SlashCatalogEntry::new(
        "/models",
        "List the models on offer",
        SlashPresentationCategory::Model,
    )),
    SlashSpec::new(SlashKind::Images, "/images")
        .listed(SlashCatalogEntry::new(
            "/images",
            "Work with the attached images",
            SlashPresentationCategory::Media,
        ))
        .accepting_payload(),
    SlashSpec::new(SlashKind::Image, "/image")
        .with_aliases(&["/img"])
        .listed(SlashCatalogEntry::new(
            "/image <path>",
            "Attach an image",
            SlashPresentationCategory::Media,
        ))
        .accepting_payload(),
    SlashSpec::new(SlashKind::Allowlist, "/allowlist")
        .listed(SlashCatalogEntry::new(
            "/allowlist",
            "Change what runs without asking",
            SlashPresentationCategory::Security,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Notifications, "/sound")
        .listed(SlashCatalogEntry::new(
            "/sound",
            "Change when trogonai makes a sound",
            SlashPresentationCategory::Appearance,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Version, "/version").listed(SlashCatalogEntry::new(
        "/version",
        "Report which trogonai this is",
        SlashPresentationCategory::Product,
    )),
    SlashSpec::new(SlashKind::Skills, "/skills")
        .with_aliases(&["/plugins"])
        .hiding_aliases_in_completion()
        .accepting_payload(),
];

pub(crate) fn slash_registry() -> SlashRegistry<'static> {
    SlashRegistry::new(&SLASH_SPECS)
}

static TOP_LEVEL_SPECS: [TopLevelSpec; 4] = [
    TopLevelSpec::new(
        TopLevelKind::Help,
        "help",
        "help [command]",
        "Show what trogonai can do.",
    )
    .with_aliases(&["--help", "-h"]),
    TopLevelSpec::new(
        TopLevelKind::Ask,
        "ask",
        "ask <prompt>",
        "Run one noninteractive request and print the answer.",
    ),
    TopLevelSpec::new(
        TopLevelKind::Credits,
        "credits",
        "credits",
        "Show the AI Gateway credit balance.",
    )
    .with_aliases(&["balance"]),
    TopLevelSpec::new(TopLevelKind::Doctor, "doctor", "doctor", "Check the installation.").hidden_from_top_level_help(),
];

static TOP_LEVEL_HELP_GROUPS: [TopLevelHelpGroup; 2] = [
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Ask, "ask <prompt>"),
        TopLevelHelpEntry::command(TopLevelKind::Credits, "credits|balance"),
        TopLevelHelpEntry::command(TopLevelKind::Doctor, "doctor"),
    ]),
    TopLevelHelpGroup::new(&[TopLevelHelpEntry::line(
        "resume [last|<id>]",
        "Carry on where you left off.",
    )]),
];

static TOP_LEVEL_FLAGS: [TopLevelFlag; 2] = [
    TopLevelFlag::new("-c, --continue", "Carry on the last session."),
    TopLevelFlag::new("--add-dir <path>", "Add a directory to the workspace."),
];

static TOP_LEVEL_EXAMPLES: [TopLevelExample; 1] = [TopLevelExample::new(
    "trogonai-agent ask \"Explain the changes in this repository\"",
    "Ask one question and stop.",
)];

static TOP_LEVEL_NOTES: [&str; 1] = ["Run `/help` inside an interactive session for slash commands."];

static TOP_LEVEL_RESOURCES: [TopLevelResource; 2] = [
    TopLevelResource::link("Documentation:", "https://example.test"),
    TopLevelResource::new("Report a problem:", "run `/feedback` inside TrogonAI Agent"),
];

pub(crate) fn top_level_registry() -> TopLevelRegistry {
    TopLevelRegistry {
        specs: &TOP_LEVEL_SPECS,
        description: "Fast, native coding agent for the terminal.",
        interactive_hint: "TrogonAI Agent starts an interactive session by default.",
        help_groups: &TOP_LEVEL_HELP_GROUPS,
        flags: &TOP_LEVEL_FLAGS,
        examples: &TOP_LEVEL_EXAMPLES,
        notes: &TOP_LEVEL_NOTES,
        resources: &TOP_LEVEL_RESOURCES,
    }
}
