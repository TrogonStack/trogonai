//! Unit tests for the `surface::completion` module.

use super::*;
use trogonai_harness_commands::TOP_LEVEL_REGISTRY;

const SHELLS: [Shell; 3] = [Shell::Bash, Shell::Zsh, Shell::Fish];

#[test]
fn the_agent_script_is_unchanged_by_the_program_parameter() {
    for shell in SHELLS {
        let script = render(shell, TOP_LEVEL_REGISTRY, Program::AGENT);
        assert_eq!(
            script,
            render_agent_names(shell, TOP_LEVEL_REGISTRY, false),
            "{shell:?}"
        );
        assert!(!script.contains("trogonai-tui"), "{shell:?}");
    }
    assert!(
        render(Shell::Bash, TOP_LEVEL_REGISTRY, Program::AGENT)
            .contains("complete -F _trogonai trogonai-agent trogonai\n")
    );
}

#[test]
fn the_tui_script_registers_trogonai_tui_with_functions_of_its_own() {
    let bash = render(Shell::Bash, TOP_LEVEL_REGISTRY, Program::TUI);
    assert!(bash.contains("complete -F _trogonai_tui trogonai-tui\n"), "{bash}");
    let zsh = render(Shell::Zsh, TOP_LEVEL_REGISTRY, Program::TUI);
    assert!(zsh.contains("compdef _trogonai_tui trogonai-tui\n"), "{zsh}");
    let fish = render(Shell::Fish, TOP_LEVEL_REGISTRY, Program::TUI);
    for line in fish.lines().filter(|line| line.starts_with("complete ")) {
        assert!(line.starts_with("complete -c trogonai-tui "), "{line}");
    }
    for script in [&bash, &zsh, &fish] {
        assert!(!script.contains("complete -F _trogonai trogonai-agent"));
        assert!(!script.contains("compdef _trogonai trogonai-agent"));
        // Every function this script defines or calls is its own.
        for (index, _) in script.match_indices("__trogonai_") {
            assert!(
                script[index..].starts_with("__trogonai_tui_"),
                "{}",
                &script[index..script.len().min(index + 40)]
            );
        }
        assert!(!script.contains("_trogonai()"));
    }
}

#[cfg(unix)]
#[test]
fn both_scripts_sourced_together_keep_their_own_candidates() {
    let agent = render(Shell::Bash, TOP_LEVEL_REGISTRY, Program::AGENT);
    let tui = render(Shell::Bash, TOP_LEVEL_REGISTRY, Program::TUI);
    let probe = format!(
        "{tui}\n{agent}\n\
             complete -p trogonai-agent trogonai-tui\n\
             for command in trogonai-agent trogonai-tui; do\n\
               COMP_WORDS=(\"$command\" t); COMP_CWORD=1; COMPREPLY=()\n\
               function=$(complete -p \"$command\" | sed -E 's/.*-F ([^ ]+) .*/\\1/')\n\
               \"$function\"\n\
               echo \"$command: ${{COMPREPLY[*]}}\"\n\
             done\n"
    );
    let output = std::process::Command::new("bash")
        .args(["--norc", "--noprofile", "-c", &probe])
        .output()
        .expect("bash runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let candidates = |command: &str| {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{command}: ")))
            .unwrap_or_else(|| panic!("no candidates for {command}: {stdout}"))
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(candidates("trogonai-tui").contains(&"tui".to_owned()), "{stdout}");
    assert!(!candidates("trogonai-agent").contains(&"tui".to_owned()), "{stdout}");
    assert!(stdout.contains("complete -F _trogonai trogonai-agent"), "{stdout}");
    assert!(stdout.contains("complete -F _trogonai_tui trogonai-tui"), "{stdout}");
}
