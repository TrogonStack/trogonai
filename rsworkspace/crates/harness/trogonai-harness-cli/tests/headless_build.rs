//! `trogonai-agent` has every command but the interactive one, and names the
//! `trogonai-tui` binary that has it rather than failing some other way.
#![allow(clippy::expect_used)]

use std::process::{Command, Output};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::Profile;

fn run(profile: &Profile, args: &[&str]) -> Output {
    Command::new(agent_binary::path())
        .args(args)
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .expect("the headless trogonai binary runs")
}

#[test]
fn asking_trogonai_agent_for_the_interactive_mode_names_the_binary_that_has_it() {
    let profile = Profile::new("headless-interactive", None, false);
    let output = run(&profile, &["tui"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the separate trogonai-tui binary"), "{stderr}");
}

#[test]
fn trogonai_agent_still_answers_its_other_commands() {
    let profile = Profile::new("headless-help", None, false);
    // Bare `trogonai-agent` prints help; only `tui` asks for the interactive
    // mode.
    for args in [&[][..], &["--help"]] {
        let output = run(&profile, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(help.contains("ask"), "{args:?}: {help}");
        // Naming the binary that has the interactive UI offers no command of
        // this one.
        let offered = help.replace("`trogonai-tui`", "");
        // Nothing the overview offers may need the interactive UI.
        for interactive in ["tui", "/help", "--resume"] {
            assert!(!offered.contains(interactive), "{args:?} offers {interactive}: {help}");
        }
    }
}
