//! `trogonai-agent`, which has no interactive terminal UI, describes only what
//! it runs, and names the binary that has the UI.
use trogonai_harness_commands::{HEADLESS_TOP_LEVEL_REGISTRY, TOP_LEVEL_REGISTRY, render_top_level_help};

#[test]
fn the_headless_overview_offers_nothing_that_needs_the_interactive_ui() {
    let help = render_top_level_help(HEADLESS_TOP_LEVEL_REGISTRY, None, "0.0.0");
    assert!(help.contains("`trogonai-tui`"), "{help}");
    // Naming the other binary offers no command of this one.
    let offered = help.replace("`trogonai-tui`", "");
    for interactive in ["tui", "/help", "/feedback", "--resume", "--continue", "--record"] {
        assert!(!offered.contains(interactive), "{interactive}:\n{help}");
    }
    for headless in ["ask <prompt>", "sessions", "config <command>", "--help", "--version"] {
        assert!(help.contains(headless), "{headless}:\n{help}");
    }
    assert!(!help.ends_with("\n\n"), "no empty resources section:\n{help:?}");
}

#[test]
fn both_overviews_describe_the_same_commands() {
    assert!(std::ptr::eq(
        HEADLESS_TOP_LEVEL_REGISTRY.specs,
        TOP_LEVEL_REGISTRY.specs
    ));
    let interactive = render_top_level_help(TOP_LEVEL_REGISTRY, None, "0.0.0");
    assert!(interactive.contains("tui [options]"), "{interactive}");
    assert!(interactive.contains("/feedback"), "{interactive}");
}
