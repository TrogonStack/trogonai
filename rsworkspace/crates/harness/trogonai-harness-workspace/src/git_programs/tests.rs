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
