use super::Grant;
use crate::{HostPaths, SandboxSettings};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The grants a host-view runtime working in `/work` is started with.
fn lines(json: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let host = HostPaths::new("/work").with_home("/home/me");
    Ok(printed(
        &SandboxSettings::from_json_for_host(json, &host)?.to_config("/work")?,
    ))
}

fn printed(config: &crate::PolicyExecConfig) -> Vec<String> {
    Grant::of(config).iter().map(ToString::to_string).collect()
}

fn has(lines: &[String], wanted: &str) -> bool {
    lines.iter().any(|line| line == wanted)
}

#[test]
fn each_write_root_is_granted_with_the_denies_inside_it() -> TestResult {
    let lines = lines(
        r#"{"network": {"allowedDomains": [], "deniedDomains": []},
            "filesystem": {"denyRead": ["/home/me/.ssh"], "allowWrite": ["/work", "/srv"], "denyWrite": ["/work/.git"]}}"#,
    )?;
    assert!(has(&lines, "write: /work except /work/.git"), "{lines:?}");
    assert!(has(&lines, "write: /srv"), "{lines:?}");
    assert!(has(&lines, "read: every path except /home/me/.ssh"), "{lines:?}");
    assert!(
        !lines.iter().any(|line| line.starts_with("mount: ")),
        "a host view mounts nothing: {lines:?}"
    );
    Ok(())
}

#[test]
fn the_runtime_default_write_paths_are_granted_too() -> TestResult {
    let lines = lines(
        r#"{"network": {"allowedDomains": [], "deniedDomains": []},
            "filesystem": {"denyRead": [], "allowWrite": [], "denyWrite": []}}"#,
    )?;
    assert!(
        lines.iter().any(|line| line.starts_with("write: ")),
        "the default write devices are writes no policy decision covers: {lines:?}"
    );
    Ok(())
}

#[test]
fn allowed_domains_pass_through_uninspected_and_addresses_are_granted_by_address() -> TestResult {
    let lines = lines(
        r#"{"network": {"allowedDomains": ["api.example.com", "10.0.0.5"], "deniedDomains": []},
            "filesystem": {"denyRead": [], "allowWrite": [], "denyWrite": []}}"#,
    )?;
    assert!(
        has(&lines, "network: api.example.com passes through uninspected"),
        "{lines:?}"
    );
    assert!(has(&lines, "network: 10.0.0.5/32 allowed by address"), "{lines:?}");
    Ok(())
}

#[test]
fn a_disabled_filesystem_policy_is_one_grant_of_everything() -> TestResult {
    let lines = lines(
        r#"{"network": {"allowedDomains": [], "deniedDomains": []},
            "filesystem": {"disabled": true, "denyRead": [], "allowWrite": [], "denyWrite": []}}"#,
    )?;
    assert!(
        has(&lines, "filesystem: every path, the filesystem policy is disabled"),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|line| line.starts_with("write: ")), "{lines:?}");
    Ok(())
}

#[test]
fn every_unix_socket_is_a_weakened_protection() -> TestResult {
    let lines = lines(
        r#"{"network": {"allowedDomains": [], "deniedDomains": [], "allowAllUnixSockets": true},
            "filesystem": {"denyRead": [], "allowWrite": [], "denyWrite": []}}"#,
    )?;
    assert!(has(&lines, "weakened: every Unix socket"), "{lines:?}");
    Ok(())
}

#[test]
fn a_guest_view_grants_the_workspace_mount() -> TestResult {
    let config = SandboxSettings::from_json(
        r#"{"network": {"allowedDomains": [], "deniedDomains": []},
            "filesystem": {"denyRead": [], "allowWrite": [], "denyWrite": []}}"#,
    )?
    .to_config("/work")?;
    let lines = printed(&config);
    assert!(has(&lines, "mount: /work at /workspace, read-write"), "{lines:?}");
    Ok(())
}
