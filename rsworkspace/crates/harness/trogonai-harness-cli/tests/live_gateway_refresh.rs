//! Explicitly approved live OAuth renewal in a retained, isolated profile.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_auth::SessionStore;
use trogonai_harness_auth::credentials::CredentialResolver;
use trogonai_harness_auth::session::ISSUER;
use trogonai_harness_gateway::HostOAuthTransport;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Clock, NoEnvironment, NoSecretStore, Timer};
use trogonai_harness_host_native::private_state::open_private_dir;
use trogonai_harness_host_native::{BlockingTimer, NativeHttpTransport, SystemClock};
use trogonai_harness_types::CredentialSource;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn retained_home() -> PathBuf {
    let path = std::env::var_os("TROGONAI_AGENT_LIVE_GATEWAY_HOME")
        .map(PathBuf::from)
        .expect("set TROGONAI_AGENT_LIVE_GATEWAY_HOME to an approved retained Gateway profile");
    let metadata = std::fs::symlink_metadata(&path).expect("the approved retained profile must already exist");
    assert!(metadata.is_dir(), "the profile cannot be a symlink");
    assert_eq!(metadata.permissions().mode() & 0o077, 0);
    let canonical = path.canonicalize().unwrap();
    let allowed = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .unwrap()
        .join(".trogonai/live")
        .canonicalize()
        .expect("the retained evidence root must already exist");
    assert!(canonical.starts_with(allowed));
    assert!(canonical.file_name().is_some_and(|name| name == "home"));
    if let Some(normal_home) = std::env::var_os("HOME") {
        assert!(canonical != PathBuf::from(normal_home).canonicalize().unwrap());
    }
    canonical
}

#[test]
#[ignore = "requires an approved live Gateway login in a retained isolated profile"]
fn an_approved_gateway_login_refreshes_durably_without_changing_its_team() {
    let home = retained_home();
    let private = PrivateStore::new(open_private_dir(&home).unwrap());
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let timer: Arc<dyn Timer> = Arc::new(BlockingTimer);
    let sessions = SessionStore::new(private, Arc::clone(&clock), Arc::clone(&timer));
    let transport = HostOAuthTransport::new(NativeHttpTransport::new(), timer);
    let before = block_on(sessions.read()).expect("the approved profile must be signed in");
    assert!(before.issuer == ISSUER);
    assert!(before.team_id.is_some() || before.team_slug.is_some());

    let resolver = CredentialResolver::new(&sessions, &NoSecretStore, &transport, &NoEnvironment, clock.as_ref());
    let selected = match block_on(resolver.refresh_trogonai_login_credential(&CancelToken::new())) {
        Ok(Some(selected)) => selected,
        Ok(None) => panic!("the approved login disappeared during renewal"),
        Err(_) => panic!("live OAuth renewal failed; credential details are not logged"),
    };
    let after = block_on(sessions.read()).expect("the renewed login must be persisted");
    assert!(selected.source == CredentialSource::TrogonaiLogin);
    assert!(selected.token == after.access_token);
    assert!(selected.team_id == before.team_id && selected.team_slug == before.team_slug);
    assert!(after.team_id == before.team_id && after.team_slug == before.team_slug);
    assert!(after.issuer == before.issuer && after.client_id == before.client_id);
    assert!(after.refresh_token != before.refresh_token);
    assert!(after.access_token != before.access_token);
    assert!(!selected.needs_refresh_at(
        trogonai_harness_types::UnixMillis::from_system_time(clock.now()).expect("a native clock has a Unix time"),
    ));
    assert_eq!(
        std::fs::metadata(home.join(".trogonai-agent/auth.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
    );
    println!("LIVE_GATEWAY_REFRESH_OK: rotated credentials persisted, team retained, profile retained");
}
