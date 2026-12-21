use anyhow::{Result, ensure};

/// The audiences Board accepts on a bearer token: the primary audience first, then any additional ones.
///
/// `additional` is a comma separated list. Blank entries are dropped, repeats are collapsed, and the primary
/// audience stays first so that everything that needs one audience (discovery, sign-in) keeps using it.
pub fn accepted_audiences(primary: &str, additional: Option<&str>) -> Result<Vec<String>> {
    let primary = primary.trim();
    ensure!(!primary.is_empty(), "OIDC audience is required");
    let mut accepted = vec![primary.to_string()];
    for audience in additional.unwrap_or_default().split(',').map(str::trim) {
        if !audience.is_empty() && !accepted.iter().any(|known| known == audience) {
            accepted.push(audience.to_string());
        }
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests;
