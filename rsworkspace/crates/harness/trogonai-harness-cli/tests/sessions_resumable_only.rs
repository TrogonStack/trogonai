//! `trogonai-agent sessions` lists the sessions there is something to resume in,
//! the same ones the resume picker offers: a session that was opened and left
//! without a turn, checkpoint, subagent or name is not listed.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

#[path = "support/agent_binary.rs"]
mod agent_binary;

const SPOKEN_SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const EMPTY_SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
const SPOKEN_IN: &str = r#"{"kind":"assistant","user":{"text":"hello","images":[]},"assistant":"hi"}"#;

static NEXT_HOME: AtomicU32 = AtomicU32::new(0);

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn with_a_spoken_and_an_empty_session() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-sessions-resumable-only-{}-{}",
            std::process::id(),
            NEXT_HOME.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let sessions = root.join(".trogonai-agent").join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        for dir in [root.join(".trogonai-agent"), sessions.clone()] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let workspace = Self { root };
        workspace.write_session(&sessions, SPOKEN_SESSION, 1_700_000_000_000, SPOKEN_IN);
        workspace.write_session(&sessions, EMPTY_SESSION, 1_700_000_060_000, "");
        workspace
    }

    fn write_session(&self, sessions: &Path, id: &str, updated_at_ms: i64, turns: &str) {
        let dir = sessions.join(id);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let history_len = usize::from(!turns.is_empty());
        let snapshot = format!(
            r#"{{"schema_version":2,"id":"{id}","created_at_ms":1700000000000,"updated_at_ms":{updated_at_ms},"workspace_root":{root},"conversation_language":"en","total_input_tokens":0,"total_output_tokens":0,"history_len":{history_len},"history":[{turns}]}}"#,
            root = serde_json::to_string(self.root.to_str().unwrap()).unwrap(),
        );
        let path = dir.join("session.json");
        fs::write(&path, snapshot).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to pass the search path to the spawned binary, and the read is not rerouted"
        )
    )]
    fn sessions(&self, extra: &[&str]) -> String {
        let output = Command::new(agent_binary::path())
            .arg("sessions")
            .args(extra)
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", "UTC0")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .current_dir(&self.root)
            .output()
            .expect("trogonai-agent starts");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn sessions_leaves_out_a_session_nothing_was_said_in() {
    let workspace = Workspace::with_a_spoken_and_an_empty_session();

    let listing = workspace.sessions(&[]);

    assert!(listing.contains(&format!("id={SPOKEN_SESSION}")), "{listing}");
    assert!(!listing.contains(EMPTY_SESSION), "{listing}");
    assert!(listing.contains("[sessions] 1 saved"), "{listing}");
}

#[test]
fn sessions_as_json_counts_only_the_sessions_it_lists() {
    let workspace = Workspace::with_a_spoken_and_an_empty_session();

    let listing = workspace.sessions(&["--json"]);

    assert!(listing.contains(SPOKEN_SESSION), "{listing}");
    assert!(!listing.contains(EMPTY_SESSION), "{listing}");
    assert!(listing.contains("\"count\":1"), "{listing}");
}
