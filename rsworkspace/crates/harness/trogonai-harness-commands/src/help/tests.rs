use super::*;
use crate::fixture::{slash_registry, top_level_registry};
use crate::spec::{OptionDoc, TopLevelSpec};

fn default_width() -> Option<NonZeroUsize> {
    NonZeroUsize::new(TOP_LEVEL_HELP_DEFAULT_WIDTH)
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(escape) = rest.find('\x1b') {
        out.push_str(&rest[..escape]);
        let tail = &rest[escape..];
        let end = tail.find('m').map_or(tail.len(), |index| index + 1);
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn top_level_help_is_a_complete_navigation_page() {
    let text = render_top_level_help(top_level_registry(), default_width(), "9.8.7");
    assert!(text.starts_with("TrogonAI Agent v9.8.7\nFast, native coding agent for the terminal.\n"));
    assert!(text.contains("TrogonAI Agent starts an interactive session by default."));
    assert!(text.contains("trogonai-agent <command> [...flags] [...args]"));
    assert!(text.contains("\nCommands:\n"));
    assert!(text.contains("ask <prompt>"));
    assert!(text.contains("Run one noninteractive request"));
    assert!(text.contains("credits|balance"));
    assert!(text.contains("\nFlags:\n"));
    assert!(text.contains("-c, --continue"));
    assert!(text.contains("\nExamples:\n"));
    assert!(text.contains("trogonai-agent ask \"Explain the changes in this repository\""));
    assert!(text.contains("Run `/help` inside an interactive session for slash commands."));
    assert!(text.contains("Documentation:     https://example.test"));
    assert!(text.contains("\nReport a problem:  run `/feedback` inside TrogonAI Agent\n"));
    assert!(!text.contains('\x1b'));
}

#[test]
fn a_hidden_command_stays_off_the_page_and_off_the_left_column() {
    let text = render_top_level_help(top_level_registry(), default_width(), "9.8.7");
    assert!(!text.contains("doctor"));
    for line in text.lines().filter(|line| line.contains("ask <prompt>")) {
        assert!(line.starts_with("  ask <prompt>  "));
    }
}

#[test]
fn an_entry_with_no_command_of_its_own_carries_its_own_summary() {
    let text = render_top_level_help(top_level_registry(), default_width(), "9.8.7");
    assert!(
        text.lines()
            .any(|line| line.contains("resume [last|<id>]") && line.contains("Carry on where you left off."))
    );
}

#[test]
fn styling_adds_escapes_without_changing_the_visible_page() {
    let plain = render_top_level_help(top_level_registry(), default_width(), "9.8.7");
    let terminal = render_top_level_help_with_style(top_level_registry(), default_width(), "9.8.7", HelpStyle::Ansi);
    assert!(terminal.starts_with("\x1b[1mTrogonAI Agent\x1b[0m"));
    assert!(terminal.contains("\x1b[4mhttps://example.test\x1b[0m"));
    assert_eq!(strip_ansi(&terminal), plain);
    for line in terminal.lines() {
        assert_eq!(line.matches("\x1b[0m").count(), line.matches("\x1b[").count() / 2);
    }
}

#[test]
fn every_line_fits_the_width_it_was_asked_for() {
    for columns in [40usize, 60, 80, 120] {
        let text = render_top_level_help(top_level_registry(), NonZeroUsize::new(columns), "9.8.7");
        for line in text.lines() {
            assert!(
                visible_width(line) <= columns,
                "line {line:?} overflows {columns} columns"
            );
        }
    }
}

#[test]
fn no_width_is_the_default_width() {
    assert_eq!(
        render_top_level_help(top_level_registry(), None, "9.8.7"),
        render_top_level_help(top_level_registry(), default_width(), "9.8.7")
    );
}

#[test]
fn per_command_help_renders_header_usage_options_and_details() {
    static OPTIONS: [OptionDoc; 2] = [
        OptionDoc::new("--json", "Print machine-readable output."),
        OptionDoc::new("--model <id>", "Answer with one particular model."),
    ];
    static DETAILS: [&str; 1] = ["The prompt is read from stdin when it is not given."];
    static SPECS: [TopLevelSpec; 1] = [TopLevelSpec::new(
        TopLevelKind::Ask,
        "ask",
        "ask <prompt>",
        "Run one noninteractive request and print the answer.",
    )
    .with_options(&OPTIONS)
    .with_details(&DETAILS)];

    let registry = TopLevelRegistry {
        specs: &SPECS,
        ..top_level_registry()
    };
    let text = render_top_level_command_help(registry, TopLevelKind::Ask).expect("the registry has ask");
    assert_eq!(
        text,
        concat!(
            "trogonai-agent ask\n\n",
            "Run one noninteractive request and print the answer.\n\n",
            "Usage:\n",
            "  trogonai-agent ask <prompt>\n\n",
            "Options:\n",
            "  --json        Print machine-readable output.\n",
            "  --model <id>  Answer with one particular model.\n\n",
            "The prompt is read from stdin when it is not given.\n",
        )
    );
}

#[test]
fn per_command_help_answers_none_for_a_command_the_registry_lacks() {
    assert!(render_top_level_command_help(top_level_registry(), TopLevelKind::Replay).is_none());
}

#[test]
fn slash_help_lists_every_listed_command_and_welcome_lists_a_few() {
    let registry = slash_registry();
    let help = render_slash_help(registry);
    assert!(help.starts_with("/quit /help /model [query] /models"));
    assert!(help.contains("/image <path>"));
    assert!(!help.contains("/skills"));

    let welcome = render_slash_welcome(registry);
    assert_eq!(welcome, "/quit  /help");
}
