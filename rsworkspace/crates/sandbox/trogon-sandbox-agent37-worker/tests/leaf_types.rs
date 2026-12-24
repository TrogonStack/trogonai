use std::num::NonZeroU32;

use trogon_sandbox_agent37_worker::{
    Agent37ApiKey, Agent37ApiKeyError, Agent37Config, Agent37ConfigParts, Agent37Endpoint, Agent37EndpointError,
    Agent37Template, Agent37TemplateError, CaptureTrailer, InstanceId, InstanceIdError, InstanceShape,
    InstanceShapeError, capability_profile,
};
use trogon_sandbox_contract::CapabilitySupport;

#[test]
fn endpoint_requires_https_unless_loopback() {
    assert!(Agent37Endpoint::parse("https://api.agent37.com").is_ok());
    assert!(Agent37Endpoint::parse("http://127.0.0.1:8080").is_ok());
    assert!(matches!(
        Agent37Endpoint::parse("http://api.agent37.com"),
        Err(Agent37EndpointError::InsecureScheme)
    ));
    assert!(matches!(
        Agent37Endpoint::parse("not a url"),
        Err(Agent37EndpointError::Unparsable(_))
    ));
}

#[test]
fn api_key_rejects_empty_and_hides_itself_in_debug() {
    assert!(matches!(Agent37ApiKey::new(""), Err(Agent37ApiKeyError::Empty)));
    let key = Agent37ApiKey::new("sk_live_secret").map(|key| format!("{key:?}"));
    assert!(key.is_ok_and(|text| !text.contains("sk_live_secret")));
}

#[test]
fn template_and_instance_id_reject_empty() {
    assert!(matches!(Agent37Template::new(""), Err(Agent37TemplateError)));
    assert!(Agent37Template::new("agent37-base").is_ok());
    assert!(matches!(InstanceId::new(""), Err(InstanceIdError)));
    assert!(InstanceId::new("inst1").is_ok());
}

#[test]
fn shape_fits_the_smallest_sufficient_size_and_refuses_oversize() {
    let mib = |value| NonZeroU32::new(value).ok_or("zero");
    assert!(InstanceShape::fit(Some(1000), mib(512).unwrap_or(NonZeroU32::MIN)).is_ok());
    assert!(matches!(
        InstanceShape::fit(Some(8000), NonZeroU32::MIN),
        Err(InstanceShapeError::Cpu(8000))
    ));
    assert!(matches!(
        InstanceShape::fit(None, mib(1_000_000).unwrap_or(NonZeroU32::MIN)),
        Err(InstanceShapeError::Memory(1_000_000))
    ));
}

#[test]
fn capture_trailer_splits_status_and_flag() {
    let mut stderr = b"warn".to_vec();
    stderr.extend_from_slice(b"\ntok:3:0\n");
    let trailer = CaptureTrailer::split(stderr, "tok");
    assert!(trailer.is_some_and(|trailer| trailer.status == 3 && !trailer.timed_out));
    assert!(CaptureTrailer::split(b"nothing".to_vec(), "tok").is_none());
}

#[test]
fn profile_does_not_overclaim() -> Result<(), Box<dyn std::error::Error>> {
    let config = Agent37Config::new(Agent37ConfigParts {
        template: Agent37Template::new("agent37-base")?,
        state_dir: std::env::temp_dir().join("agent37-profile"),
        boot_timeout: std::time::Duration::from_secs(5),
        max_leases: 1,
    })?;
    let profile = capability_profile(&config);
    let off = CapabilitySupport::Unsupported;
    assert_eq!(profile.snapshot.can_snapshot, off);
    assert_eq!(profile.snapshot.supports_native_snapshots, off);
    assert_eq!(profile.volume.supports_fuse_mounts, off);
    assert_eq!(profile.isolation.supports_privileged, off);
    assert_eq!(profile.isolation.supports_interactive_stdin, off);
    assert_eq!(profile.isolation.supports_file_ops, off);
    assert_eq!(profile.lifecycle.supports_warm_pool, off);
    assert_eq!(profile.isolation.supports_port_preview, CapabilitySupport::Supported);
    assert_eq!(profile.lifecycle.supports_pause_resume, CapabilitySupport::Supported);
    assert_eq!(profile.placement.template.as_deref(), Some("agent37-base"));
    assert_eq!(
        profile.placement.image_kinds,
        [trogon_sandbox_contract::ImageKind::ProviderImage]
    );
    Ok(())
}
