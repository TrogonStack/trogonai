use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};

use trogonai_harness_host::Environment as _;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host_native::env::ProcessEnvironment;

use super::NativeShellProcesses;

struct Target(Child);

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_shell_requires_inspection_and_refuses_to_kill_a_reused_pid() {
    if !ProcessEnvironment.contains("TROGONAI_SHELL_SIGNAL_CHILD") {
        let tools = tempfile::tempdir().expect("a private directory for process queries");
        for (name, script) in [
            (
                "ps",
                "#!/bin/sh\nif [ \"$1\" = -axo ]; then test -f allow-inspection; exit; fi\nprintf 'Thu Jan 1 00:00:01 1970\\n'\n",
            ),
            ("date", "#!/bin/sh\n/bin/cat generation\n"),
        ] {
            let path = tools.path().join(name);
            std::fs::write(&path, script).expect("write the process query fixture");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .expect("make the fixture executable");
        }
        let output = Command::new(std::env::current_exe().expect("the test executable"))
            .current_dir(tools.path())
            .env("TROGONAI_SHELL_SIGNAL_CHILD", "1")
            .env("PATH", tools.path())
            .args([
                "the_shell_requires_inspection_and_refuses_to_kill_a_reused_pid",
                "--nocapture",
            ])
            .output()
            .expect("start the test with isolated process queries");
        let results = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && results.contains("1 passed"),
            "{results}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    std::fs::write("generation", "1").expect("record the first identity");
    let mut target = Target(
        Command::new("/bin/sh")
            .args([
                "-c",
                r#"trap 'trap "" TERM; printf 2 > generation; exec /bin/sleep 30' TERM; printf R; read -r unused"#,
            ])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the owned process"),
    );
    let mut ready = [0];
    target
        .0
        .stdout
        .take()
        .expect("ready pipe")
        .read_exact(&mut ready)
        .expect("the trap is installed");
    assert_eq!(ready, [b'R']);
    let pid = target.0.id().to_string();
    let token = NativeShellProcesses
        .capture_token(&pid)
        .expect("capture the first identity");
    assert!(matches!(
        NativeShellProcesses.signal_process(&pid, &token),
        Err(BackgroundProcessError::Failed { .. })
    ));
    assert_eq!(
        std::fs::read_to_string("generation").expect("read the process identity"),
        "1"
    );
    assert!(target.0.try_wait().expect("poll the owned process").is_none());

    #[cfg(target_os = "macos")]
    {
        std::fs::write("allow-inspection", "").expect("allow process table enumeration");
        NativeShellProcesses
            .signal_process(&pid, &token)
            .expect("send TERM to the owned process");
        assert_eq!(
            std::fs::read_to_string("generation").expect("read the process identity"),
            "2"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            target.0.try_wait().expect("poll the owned process").is_none(),
            "KILL reached the replacement identity"
        );
    }
}
