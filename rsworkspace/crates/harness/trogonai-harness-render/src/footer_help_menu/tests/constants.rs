use super::*;

pub(super) static HELP_MENU_TEST_SPECS: [SlashSpec; 3] = [
    SlashSpec::new(SlashKind::Help, "/help").listed(SlashCatalogEntry::new(
        "/help",
        "show available slash commands",
        SlashPresentationCategory::General,
    )),
    SlashSpec::new(SlashKind::Status, "/status").listed(SlashCatalogEntry::new(
        "/status",
        "show runtime configuration",
        SlashPresentationCategory::General,
    )),
    SlashSpec::new(SlashKind::Paste, "/paste").listed(SlashCatalogEntry::new(
        "/paste",
        "attach an image from the clipboard when supported",
        SlashPresentationCategory::Media,
    )),
];
