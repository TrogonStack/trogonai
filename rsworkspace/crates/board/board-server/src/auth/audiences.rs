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
mod tests {
    use super::accepted_audiences;

    #[test]
    fn the_primary_audience_alone_is_the_existing_single_audience_config() {
        assert_eq!(accepted_audiences("board", None).unwrap(), ["board"]);
        assert_eq!(accepted_audiences("board", Some("")).unwrap(), ["board"]);
        assert_eq!(accepted_audiences("board", Some(" , ")).unwrap(), ["board"]);
    }

    #[test]
    fn additional_audiences_follow_the_primary_without_blanks_or_repeats() {
        assert_eq!(
            accepted_audiences("board", Some(" console , ,board,console,cli ")).unwrap(),
            ["board", "console", "cli"]
        );
    }

    #[test]
    fn a_blank_primary_audience_is_refused() {
        assert!(accepted_audiences(" ", Some("console")).is_err());
    }
}
