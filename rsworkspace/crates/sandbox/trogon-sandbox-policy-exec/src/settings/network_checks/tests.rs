use super::super::SandboxSettings;

fn load(allowed: &str, denied: &str) -> Result<SandboxSettings, String> {
    SandboxSettings::from_json(&format!(
        r#"{{"network": {{"allowedDomains": {allowed}, "deniedDomains": {denied}}},
            "filesystem": {{"denyRead": [], "allowWrite": [], "denyWrite": []}}}}"#
    ))
    .map_err(|err| err.to_string())
}

#[test]
fn an_allowed_domain_an_earlier_one_covers_is_refused() -> Result<(), String> {
    let err = load(r#"["*.example.com", "api.example.com"]"#, "[]")
        .err()
        .ok_or("expected a refusal")?;
    assert!(err.contains("network.allowedDomains"), "{err}");
    assert!(
        err.contains(r#""api.example.com" decides nothing: "*.example.com""#),
        "{err}"
    );
    Ok(())
}

#[test]
fn an_allowed_domain_a_denied_domain_covers_is_refused() -> Result<(), String> {
    let err = load(r#"["api.example.com"]"#, r#"["*.example.com"]"#)
        .err()
        .ok_or("expected a refusal")?;
    assert!(err.contains(r#""api.example.com" is never allowed"#), "{err}");
    Ok(())
}

#[test]
fn a_denied_domain_another_covers_is_refused() -> Result<(), String> {
    let err = load("[]", r#"["*.example.com", "admin.example.com"]"#)
        .err()
        .ok_or("expected a refusal")?;
    assert!(err.contains("network.deniedDomains"), "{err}");
    assert!(err.contains(r#""admin.example.com" decides nothing"#), "{err}");
    Ok(())
}

#[test]
fn a_carve_out_and_an_apex_beside_its_subdomains_are_kept() -> Result<(), String> {
    load(r#"["*.example.com", "example.com"]"#, r#"["admin.example.com"]"#)?;
    Ok(())
}
