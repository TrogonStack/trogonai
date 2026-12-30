use anyhow::{Result, bail, ensure};

pub fn ensure_resource_name(label: &str, value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control),
        "{label} must be a non-empty name without leading/trailing whitespace or control characters"
    );
    Ok(())
}

pub fn ensure_subject_prefix(value: &str) -> Result<()> {
    ensure_resource_name("subject-prefix", value)?;
    if value.contains(['*', '>']) {
        bail!("subject-prefix must be a concrete prefix without NATS wildcards");
    }
    Ok(())
}
