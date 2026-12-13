use std::path::Path;

use super::*;

#[test]
fn the_sealed_env_carries_only_the_run_home_and_what_is_passed() {
    let env = sealed_env(Path::new("/run/home"), &[("NATS_URL", "nats://127.0.0.1:1".into())]);
    assert_eq!(env["HOME"], "/run/home");
    assert_eq!(env["NATS_URL"], "nats://127.0.0.1:1");
    assert!(check_sealed(&env, Path::new("/run/home"), &[]).is_ok());
}

#[test]
fn credentials_are_refused_unless_named_as_the_run_own() {
    let home = Path::new("/run/home");
    for key in ["GH_TOKEN", "SSH_AUTH_SOCK", "OPENAI_API_KEY", "GIT_ASKPASS"] {
        let env = sealed_env(home, &[(key, "x".into())]);
        let error = check_sealed(&env, home, &[]).unwrap_err().to_string();
        assert!(error.contains(key), "{error}");
    }
    let env = sealed_env(home, &[("BOARD_TOKEN", "x".into())]);
    assert!(check_sealed(&env, home, &["BOARD_TOKEN"]).is_ok());
}

#[test]
fn a_home_other_than_the_run_home_is_refused() {
    let env = sealed_env(Path::new("/Users/dev"), &[]);
    assert!(check_sealed(&env, Path::new("/run/home"), &[]).is_err());
}

#[test]
fn the_seatbelt_profile_denies_credential_reads_and_remote_network() {
    let profile = seatbelt_profile(Path::new("/Users/dev"));
    assert!(profile.contains("(deny network-outbound)"), "{profile}");
    assert!(profile.contains("(subpath \"/Users/dev/.ssh\")"), "{profile}");
    assert!(profile.contains("(subpath \"/Users/dev/.config/gh\")"), "{profile}");
}

#[test]
fn the_agent_spec_wraps_the_agent_in_seatbelt_when_given_a_profile() {
    let spec: serde_json::Value =
        serde_json::from_str(&agent_spec(Path::new("/bin/agent"), "m", Some("(version 1)")).unwrap()).unwrap();
    assert_eq!(spec["command"], SANDBOX_EXEC);
    assert_eq!(spec["args"][2], "/bin/agent");
    let plain: serde_json::Value =
        serde_json::from_str(&agent_spec(Path::new("/bin/agent"), "m", None).unwrap()).unwrap();
    assert_eq!(plain["command"], "/bin/agent");
}
