use std::time::Duration;

use trogon_sandbox_contract::{CapabilitySupport, ProviderKind};
use trogon_sandbox_instabox_worker::{
    ExecResult, InstaboxApiKey, InstaboxApiKeyError, InstaboxConfig, InstaboxConfigParts, InstaboxEndpoint,
    InstaboxEndpointError, InstaboxTemplate, InstaboxTemplateError, MachineId, MachineIdError, capability_profile,
};

#[test]
fn endpoint_requires_https_unless_loopback() {
    assert!(InstaboxEndpoint::parse("https://api.instabox.sh").is_ok());
    assert!(InstaboxEndpoint::parse("http://127.0.0.1:8080").is_ok());
    assert!(InstaboxEndpoint::parse("http://localhost:8080").is_ok());
    assert!(matches!(
        InstaboxEndpoint::parse("http://api.instabox.sh"),
        Err(InstaboxEndpointError::InsecureScheme)
    ));
    assert!(matches!(
        InstaboxEndpoint::parse("not a url"),
        Err(InstaboxEndpointError::Unparsable(_))
    ));
}

#[test]
fn endpoint_refuses_credentials_query_and_fragment() {
    assert!(InstaboxEndpoint::parse("https://user:pass@api.instabox.sh").is_err());
    assert!(InstaboxEndpoint::parse("https://api.instabox.sh?key=value").is_err());
    assert!(InstaboxEndpoint::parse("https://api.instabox.sh#fragment").is_err());
}

#[test]
fn api_key_rejects_empty_and_hides_itself_in_debug() -> Result<(), Box<dyn std::error::Error>> {
    assert!(matches!(InstaboxApiKey::new(""), Err(InstaboxApiKeyError::Empty)));
    let key = InstaboxApiKey::new("ibk_0123456789012345678901234567890123456789012345678901")?;
    let debug = format!("{key:?}");
    assert!(!debug.contains("0123456789"));
    Ok(())
}

#[test]
fn template_and_machine_id_reject_empty() {
    assert!(matches!(InstaboxTemplate::new(""), Err(InstaboxTemplateError)));
    assert!(InstaboxTemplate::new("agent-browser").is_ok());
    assert!(matches!(MachineId::new(""), Err(MachineIdError)));
    assert!(MachineId::new("m_abcdefghijklmnopqrstuvwxyz").is_ok());
}

#[test]
fn machine_ids_reject_dot_segments() {
    assert!(matches!(MachineId::new("."), Err(MachineIdError)));
    assert!(matches!(MachineId::new(".."), Err(MachineIdError)));
    assert!(MachineId::new("a.b").is_ok());
}

#[test]
fn exec_responses_require_timeout_and_truncation_status() {
    let without_timeout = r#"{"stdout":"","stderr":"","exitCode":0,"truncated":false}"#;
    let without_truncation = r#"{"stdout":"","stderr":"","exitCode":0,"timedOut":false}"#;
    assert!(serde_json::from_str::<ExecResult>(without_timeout).is_err());
    assert!(serde_json::from_str::<ExecResult>(without_truncation).is_err());
}

#[test]
fn config_rejects_zero_capacity_and_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let template = InstaboxTemplate::new("agent-browser")?;
    let parts = |max_leases, boot_timeout| InstaboxConfigParts {
        template: template.clone(),
        state_dir: std::env::temp_dir().join("instabox-config"),
        boot_timeout,
        max_leases,
    };
    assert!(InstaboxConfig::new(parts(0, Duration::from_secs(1))).is_err());
    assert!(InstaboxConfig::new(parts(1, Duration::ZERO)).is_err());
    let config = InstaboxConfig::new(parts(2, Duration::from_secs(1)))?;
    assert_eq!(config.template().as_str(), "agent-browser");
    assert_eq!(config.max_leases(), 2);
    Ok(())
}

#[test]
fn profile_matches_the_backend_without_overclaiming() -> Result<(), Box<dyn std::error::Error>> {
    let config = InstaboxConfig::new(InstaboxConfigParts {
        template: InstaboxTemplate::new("agent-browser")?,
        state_dir: std::env::temp_dir().join("instabox-profile"),
        boot_timeout: Duration::from_secs(5),
        max_leases: 1,
    })?;
    let profile = capability_profile(&config);
    let off = CapabilitySupport::Unsupported;
    let on = CapabilitySupport::Supported;
    assert_eq!(profile.provider, ProviderKind::Instabox);
    assert_eq!(profile.snapshot.can_snapshot, off);
    assert_eq!(profile.snapshot.supports_native_snapshots, off);
    assert_eq!(profile.volume.supports_fuse_mounts, off);
    assert_eq!(profile.isolation.supports_privileged, off);
    assert_eq!(profile.isolation.supports_interactive_stdin, off);
    assert_eq!(profile.isolation.supports_file_ops, on);
    assert_eq!(profile.isolation.supports_port_preview, on);
    assert_eq!(profile.lifecycle.supports_warm_pool, off);
    assert_eq!(profile.lifecycle.supports_pause_resume, on);
    assert_eq!(profile.placement.template.as_deref(), Some("agent-browser"));
    assert_eq!(
        profile.placement.image_kinds,
        [trogon_sandbox_contract::ImageKind::ProviderImage]
    );
    Ok(())
}
