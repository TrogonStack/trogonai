//! Literal argv must agree with the shells that execute approved commands.

use std::path::PathBuf;
use std::process::Command;

use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_harness_permissions::command_classification::{base_command_token, is_env_assignment};
use trogonai_harness_permissions::command_lex::tokenize_argv;

#[test]
fn literal_arguments_match_real_shells() {
    // From PATH, not /bin: CI may carry a shell somewhere else, such as the
    // unprivileged install under target/test-shells.
    let shells = ["sh", "bash", "zsh"].map(required_shell);
    let fixtures = [
        "argvprobe plain tail",
        "argvprobe '' \"\"",
        "argvprobe 'two words' pre\"two words\"post",
        r#"argvprobe 'x\y' "q\\r""#,
        r#"argvprobe "a\q" "b\$c" "d\`e" "f\"g""#,
        "argvprobe line\\\nbreak",
        "argvprobe \\\n 'after continuation'",
        "argvprobe \"line\\\nbreak\"",
        "argvprobe café 界 🇺🇸",
        "CI='a b' argvprobe 'literal argument'",
    ];
    for path in &shells {
        let shell = path.display();
        for fixture in fixtures {
            let script = format!("argvprobe() {{ printf '%s\\0' \"$@\"; }}; {fixture}");
            let output = Command::new(path)
                .args(["-c", &script])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap_or_else(|error| panic!("required shell {shell}: {error}"));
            assert!(output.status.success(), "{shell}: {fixture:?}");
            assert_eq!(output.stdout.last(), Some(&0));
            let actual: Vec<_> = output.stdout[..output.stdout.len() - 1]
                .split(|byte| *byte == 0)
                .collect();
            let tokens = tokenize_argv(fixture).expect("valid literal fixture");
            let expected: Vec<_> = tokens
                .iter()
                .skip_while(|token| is_env_assignment(&token.value))
                .skip(1)
                .map(|token| token.value.as_bytes())
                .collect();
            assert_eq!(expected, actual, "{shell}: {fixture:?}");
            if let Some(base) = base_command_token(fixture) {
                assert_eq!(base, "argvprobe", "{shell}: {fixture:?}");
            }
            if fixture == "argvprobe plain tail" {
                assert_eq!(base_command_token(fixture), Some("argvprobe"));
            }
        }
    }
}

fn required_shell(name: &str) -> PathBuf {
    SystemEnv
        .var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("required shell {name} is not on PATH: run `mise run github:workflows:ci-cargo:install-test-shells` and put its bin directory (rsworkspace/target/test-shells/bin, or $TROGONAI_TEST_SHELLS_DIR/bin when that is set) on PATH"))
}
