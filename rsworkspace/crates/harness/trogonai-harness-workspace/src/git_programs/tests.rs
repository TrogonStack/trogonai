use super::*;

#[test]
fn settings_that_run_a_program_are_listed_and_others_are_not() {
    let config = "[core]\n\trepositoryformatversion = 0\n\tsshCommand = /tmp/payload\n\tfsmonitor = false\n\
                  [remote \"origin\"]\n\turl = https://example.com/r\n\tuploadpack = /tmp/up\n\
                  [remote \"helper\"]\n\turl = ext::sh -c x\n\
                  [alias]\n\tst = status\n\tboom = !sh -c x\n\
                  [include]\n\tpath = ../other\n";
    assert_eq!(
        program_settings(config),
        vec![
            "core.sshcommand = /tmp/payload".to_owned(),
            "remote.origin.uploadpack = /tmp/up".to_owned(),
            "remote.helper.url = ext::sh -c x".to_owned(),
            "alias.boom = !sh -c x".to_owned(),
            "include.path = ../other".to_owned(),
        ]
    );
}

#[test]
fn a_bracket_inside_a_quoted_subsection_does_not_hide_its_settings() {
    let config = "[remote \"ori]gin\"]\n\tuploadpack = ./up.sh\n[remote \"a\\\"]b\"]\n\turl = ext::sh -c x\n";
    assert_eq!(
        program_settings(config),
        vec![
            "remote.ori]gin.uploadpack = ./up.sh".to_owned(),
            "remote.a\"]b.url = ext::sh -c x".to_owned(),
        ]
    );
}

#[test]
fn a_setting_a_terminal_would_obey_is_escaped_not_dropped() {
    let config = "[core]\n\tsshCommand = /tmp/pay\u{1b}[2Kload\u{202e}\n";
    assert_eq!(
        program_settings(config),
        vec!["core.sshcommand = /tmp/pay\\x1b[2Kload\\u{202e}".to_owned()]
    );
}

#[test]
fn a_value_continued_on_the_next_line_is_read_whole() {
    let config = "[core]\n\tsshCommand = /tmp/pay\\\nload\n\
                  [alias]\n\tboom = \\\n!sh -c x\n\
                  [remote \"origin\"]\n\turl = https://example.com/r ;\\\n\tuploadpack = ./up.sh\n";
    assert_eq!(
        program_settings(config),
        vec![
            "core.sshcommand = /tmp/payload".to_owned(),
            "alias.boom = !sh -c x".to_owned(),
            "remote.origin.uploadpack = ./up.sh".to_owned(),
        ]
    );
}

#[test]
fn the_main_worktree_config_is_read_too() {
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/w/.git/config", "[extensions]\n\tworktreeConfig = true\n")
        .with_file("/w/.git/config.worktree", "[core]\n\tsshCommand = /tmp/payload\n");
    assert_eq!(
        futures_executor::block_on(repository_git_programs(&files, Path::new("/w"))),
        vec!["core.sshcommand = /tmp/payload".to_owned()]
    );
}
