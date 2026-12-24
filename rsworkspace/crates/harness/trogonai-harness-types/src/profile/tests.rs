use super::*;

#[test]
fn profile_paths_preserve_current_default_locations() {
    let profile = Profile::in_home("/tmp/fake-home");

    assert_eq!(profile.root(), Path::new("/tmp/fake-home/.trogonai-agent"));
    assert_eq!(
        profile.settings(),
        Path::new("/tmp/fake-home/.trogonai-agent/settings.json")
    );
    assert_eq!(
        profile.mcp_config(),
        Path::new("/tmp/fake-home/.trogonai-agent/mcp.json")
    );
    assert_eq!(
        profile.mcp_credentials_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/mcp-credentials")
    );
    assert_eq!(
        profile.mcp_credentials(),
        Path::new("/tmp/fake-home/.trogonai-agent/mcp-credentials/credentials.json")
    );
    assert_eq!(
        profile.managed_skills_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/skills")
    );
    assert_eq!(profile.auth(), Path::new("/tmp/fake-home/.trogonai-agent/auth.json"));
    assert_eq!(
        profile.chatgpt_auth(),
        Path::new("/tmp/fake-home/.trogonai-agent/chatgpt-auth.json")
    );
    assert_eq!(profile.api_key(), Path::new("/tmp/fake-home/.trogonai-agent/api-key"));
    assert_eq!(
        profile.sessions_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/sessions")
    );
    assert_eq!(
        profile.prompt_history(),
        Path::new("/tmp/fake-home/.trogonai-agent/history.jsonl")
    );
    assert_eq!(
        profile.backups_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/backups")
    );
    assert_eq!(profile.logs_dir(), Path::new("/tmp/fake-home/.trogonai-agent/logs"));
    assert_eq!(
        profile.trace_log(),
        Path::new("/tmp/fake-home/.trogonai-agent/logs/trace.log")
    );
    assert_eq!(
        profile.diagnostics_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/diagnostics")
    );
    assert_eq!(
        profile.last_shutdown_report(),
        Path::new("/tmp/fake-home/.trogonai-agent/diagnostics/last-shutdown.json")
    );
    assert_eq!(
        profile.recordings_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/recordings")
    );
    assert_eq!(profile.usage(), Path::new("/tmp/fake-home/.trogonai-agent/usage.jsonl"));
    assert_eq!(
        profile.usage_recovery_dir(),
        Path::new("/tmp/fake-home/.trogonai-agent/usage-recovery")
    );
}

#[test]
fn every_name_a_caller_opens_by_hand_is_the_last_segment_of_a_path() {
    let profile = Profile::in_home("/home/someone");

    for (whole, name) in [
        (profile.auth(), Profile::AUTH_FILE),
        (profile.chatgpt_auth(), Profile::CHATGPT_AUTH_FILE),
        (profile.root().join(Profile::GROK_AUTH_FILE), Profile::GROK_AUTH_FILE),
        (profile.api_key(), Profile::API_KEY_FILE),
        (profile.sessions_dir(), Profile::SESSIONS_DIR),
        (profile.prompt_history(), Profile::PROMPT_HISTORY_FILE),
        (profile.usage(), Profile::USAGE_FILE),
        (profile.usage_recovery_dir(), Profile::USAGE_RECOVERY_DIR),
        (profile.backups_dir(), Profile::BACKUPS_DIR),
        (profile.mcp_credentials_dir(), Profile::MCP_CREDENTIALS_DIR),
        (profile.mcp_credentials(), Profile::MCP_CREDENTIALS_FILE),
    ] {
        assert_eq!(
            whole.file_name().and_then(|n| n.to_str()),
            Some(name),
            "a caller opening `{name}` relative to a handle must land where the path does",
        );
    }
}

#[test]
fn a_profile_can_be_rooted_where_it_is_rather_than_where_home_is() {
    assert_eq!(
        Profile::at("/var/lib/trogonai-profile").settings(),
        Path::new("/var/lib/trogonai-profile/settings.json")
    );
    assert_eq!(
        Profile::at(Profile::in_home("/home/someone").root().to_path_buf()),
        Profile::in_home("/home/someone"),
    );
}
