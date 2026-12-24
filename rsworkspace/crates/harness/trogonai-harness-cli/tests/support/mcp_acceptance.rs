use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub struct HttpFixture {
    child: Child,
    log: PathBuf,
    url: String,
}

impl HttpFixture {
    pub fn start(home: &Path) -> Self {
        Self::start_named(home, "http-mcp-wire")
    }

    pub fn start_named(home: &Path, label: &str) -> Self {
        Self::start_named_with_environment(home, label, &[])
    }

    /// Like [`Self::start_named`], plus extra environment variables for the
    /// fixture process itself, e.g. `TROGONAI_AGENT_MCP_FIXTURE_DELETE_HOLD_S` to hold a
    /// session DELETE open for a bounded-exit test.
    pub fn start_named_with_environment(home: &Path, label: &str, environment: &[(&str, &str)]) -> Self {
        let started = Instant::now();
        let log = home.join(format!("{label}.internal.trogonai.md"));
        let diagnostics = home.join(format!("{label}-startup.internal.trogonai.md"));
        let stderr = std::fs::File::create(&diagnostics).expect("the isolated fixture retains startup diagnostics");
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../trogonai-harness-cli/tests/fixtures/mcp_wire_server.py");
        let mut child = Command::new("python3")
            .args(["-I", "-S"])
            .args([fixture.as_os_str(), "http".as_ref(), log.as_os_str()])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("TROGONAI_AGENT_MCP_FIXTURE_STARTUP_DIAGNOSTICS", "1")
            .envs(environment.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("the existing loopback MCP fixture starts");
        let stdout = child.stdout.take().expect("fixture announcement pipe");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout).read_line(&mut line).map(|_| line);
            let _ = sender.send(read);
        });
        let mut result = Self {
            child,
            log,
            url: String::new(),
        };
        let announcement = match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(line)) if !line.is_empty() => line,
            outcome => {
                let child = result.child.try_wait();
                let diagnostics = std::fs::read_to_string(&diagnostics)
                    .unwrap_or_else(|error| format!("diagnostics unreadable: {error}"));
                panic!(
                    "the loopback fixture announces within its startup budget: \
                     outcome={outcome:?}; child={child:?}; elapsed={:?}; stderr={diagnostics}",
                    started.elapsed()
                );
            }
        };
        let announcement: Value =
            serde_json::from_str(&announcement).expect("the existing fixture announces its actual URL");
        result.url = announcement["url"]
            .as_str()
            .expect("the fixture endpoint is text")
            .to_owned();
        let settings = json!({"mcp":{"wire":result.configuration()}});
        std::fs::write(home.join(".trogonai-agent/mcp.json"), settings.to_string())
            .expect("the isolated profile owns its MCP configuration");
        result
    }

    pub fn configuration(&self) -> Value {
        json!({"type":"http","url":self.url})
    }

    pub fn frames(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("actual MCP wire frame"))
            .collect()
    }

    pub fn initializations(&self) -> usize {
        self.frames()
            .iter()
            .filter(|frame| frame["method"] == "initialize")
            .count()
    }

    pub fn deletes(&self) -> usize {
        self.frames()
            .iter()
            .filter(|frame| frame["fixture"] == "session-delete")
            .count()
    }
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_actual_http_fixture_retains_its_startup_stage_diagnostics() {
    let profile = super::terminal_acceptance::Profile::new("mcp-startup-diagnostics", None, false);
    let fixture = HttpFixture::start(profile.home());
    let diagnostics = std::fs::read_to_string(profile.home().join("http-mcp-wire-startup.internal.trogonai.md"))
        .expect("actual child startup diagnostics are retained");
    for stage in [
        "python-entered",
        "imports-complete",
        "protocol-initialized",
        "socket-bound",
        "announcement-ready",
    ] {
        assert!(
            diagnostics.contains(&format!("phase={stage}")),
            "actual startup stage {stage} is missing: {diagnostics}"
        );
    }
    assert_eq!(fixture.frames()[0]["fixture"], "start");
    let pid = rustix::process::Pid::from_raw(
        i32::try_from(fixture.child.id()).expect("the fixture process ID fits the platform"),
    )
    .expect("the fixture owns a live process ID");
    drop(fixture);
    assert_eq!(
        rustix::process::test_kill_process(pid),
        Err(rustix::io::Errno::SRCH),
        "dropping the fixture must reap its actual child"
    );
}

#[test]
fn the_actual_http_fixture_excludes_interpreter_startup_hooks() {
    let profile = super::terminal_acceptance::Profile::new("mcp-startup-isolation", None, false);
    let hooks = profile.home().join("python-startup-hooks");
    let marker = profile.home().join("startup-hook.internal.trogonai.md");
    std::fs::create_dir(&hooks).expect("the isolated profile owns its startup hooks");
    std::fs::write(
        hooks.join("sitecustomize.py"),
        "import os, time\nwith open(os.environ['TROGONAI_AGENT_MCP_FIXTURE_SITE_MARKER'], 'w') as marker:\n    marker.write('unexpected startup hook')\ntime.sleep(6)\n",
    )
    .expect("the foreign startup hook is a bounded pre-script blocker");
    let fixture = HttpFixture::start_named_with_environment(
        profile.home(),
        "http-mcp-isolated",
        &[
            ("PYTHONPATH", hooks.to_str().expect("the hook path is text")),
            (
                "TROGONAI_AGENT_MCP_FIXTURE_SITE_MARKER",
                marker.to_str().expect("the marker path is text"),
            ),
        ],
    );
    assert!(
        !marker.exists(),
        "foreign interpreter initialization must not run before the fixture"
    );
    let diagnostics = std::fs::read_to_string(profile.home().join("http-mcp-isolated-startup.internal.trogonai.md"))
        .expect("the actual isolated fixture retains its startup diagnostics");
    for stage in [
        "python-entered",
        "imports-complete",
        "protocol-initialized",
        "socket-bound",
        "announcement-ready",
    ] {
        assert!(
            diagnostics.contains(&format!("phase={stage}")),
            "actual startup stage {stage} is missing: {diagnostics}"
        );
    }
    assert_eq!(fixture.frames()[0]["fixture"], "start");
}
