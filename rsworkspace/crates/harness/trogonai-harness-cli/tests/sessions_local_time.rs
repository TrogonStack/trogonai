//! `trogonai-agent sessions` reads a person's own clock: the "updated" stamp is shown in
//! the zone `TZ` names, with its abbreviation, while stored and JSON times stay
//! in UTC.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

#[path = "support/agent_binary.rs"]
mod agent_binary;

const JULY_2024_MS: i64 = 1_720_000_000_000;
const NOVEMBER_2023_MS: i64 = 1_700_000_060_000;
const NEW_YORK: &str = "EST5EDT,M3.2.0,M11.1.0";
const SUMMER_SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const WINTER_SESSION: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";

static NEXT_HOME: AtomicU32 = AtomicU32::new(0);

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn with_sessions() -> Self {
        let root = std::env::temp_dir().join(format!(
            "trogonai-sessions-local-time-{}-{}",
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
        workspace.write_session(&sessions, SUMMER_SESSION, JULY_2024_MS);
        workspace.write_session(&sessions, WINTER_SESSION, NOVEMBER_2023_MS);
        workspace
    }

    fn write_session(&self, sessions: &Path, id: &str, updated_at_ms: i64) {
        let dir = sessions.join(id);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let snapshot = format!(
            r#"{{"schema_version":2,"id":"{id}","created_at_ms":1700000000000,"updated_at_ms":{updated_at_ms},"workspace_root":{root},"conversation_language":"en","total_input_tokens":0,"total_output_tokens":0,"history_len":1,"history":[{{"kind":"assistant","user":{{"text":"hello","images":[]}},"assistant":"hi"}}]}}"#,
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
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn sessions(&self, time_zone: &str, extra: &[&str]) -> String {
        let output = Command::new(agent_binary::path())
            .arg("sessions")
            .args(extra)
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", time_zone)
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

fn updated_line<'a>(listing: &'a str, id: &str) -> &'a str {
    listing
        .lines()
        .find(|line| line.contains(&format!("id={id}")))
        .unwrap_or_else(|| panic!("{id} is not listed in:\n{listing}"))
}

#[test]
fn sessions_text_shows_updated_in_the_zone_the_environment_names() {
    let workspace = Workspace::with_sessions();
    let listing = workspace.sessions("IST-5:30", &[]);
    assert!(
        updated_line(&listing, SUMMER_SESSION).ends_with("updated 2024-07-03 15:16:40.000 IST"),
        "{listing}"
    );
    assert!(
        updated_line(&listing, WINTER_SESSION).ends_with("updated 2023-11-15 03:44:20.000 IST"),
        "{listing}"
    );
}

#[test]
fn sessions_text_follows_daylight_saving_for_each_sessions_own_date() {
    let workspace = Workspace::with_sessions();
    let listing = workspace.sessions(NEW_YORK, &[]);
    assert!(
        updated_line(&listing, SUMMER_SESSION).ends_with("updated 2024-07-03 05:46:40.000 EDT"),
        "{listing}"
    );
    assert!(
        updated_line(&listing, WINTER_SESSION).ends_with("updated 2023-11-14 17:14:20.000 EST"),
        "{listing}"
    );
}

#[test]
fn sessions_json_stays_in_unix_milliseconds_whatever_the_zone() {
    let workspace = Workspace::with_sessions();
    let listing = workspace.sessions(NEW_YORK, &["--json"]);
    assert!(
        listing.contains(&format!("\"updated_at_ms\":{JULY_2024_MS}")),
        "{listing}"
    );
    assert!(!listing.contains("EDT"), "{listing}");
}

#[test]
fn sessions_text_falls_back_to_utc_without_a_zone() {
    let workspace = Workspace::with_sessions();
    let listing = workspace.sessions("UTC0", &[]);
    assert!(
        updated_line(&listing, SUMMER_SESSION).ends_with("updated 2024-07-03 09:46:40.000 UTC"),
        "{listing}"
    );
}
