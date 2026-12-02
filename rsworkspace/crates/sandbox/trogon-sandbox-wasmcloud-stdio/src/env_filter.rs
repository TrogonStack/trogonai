use crate::constants::TOKEN_ENV;

/// The environment the guest sees: everything the host passed except the run token, which only
/// the runner may read.
pub fn guest_environment(host: Vec<(String, String)>) -> Vec<(String, String)> {
    host.into_iter().filter(|(name, _)| name != TOKEN_ENV).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn drops_the_run_token() {
        let host = vec![pair("A", "1"), pair(TOKEN_ENV, "secret"), pair("B", "2")];
        assert_eq!(guest_environment(host), vec![pair("A", "1"), pair("B", "2")]);
    }

    #[test]
    fn drops_every_copy_of_the_token() {
        let host = vec![pair(TOKEN_ENV, "x"), pair(TOKEN_ENV, "y")];
        assert!(guest_environment(host).is_empty());
    }

    #[test]
    fn keeps_names_that_only_resemble_the_token() {
        let host = vec![
            pair("trogon_run_token", "lower"),
            pair("TROGON_RUN_TOKEN_EXTRA", "longer"),
            pair("GUEST_VAR", "TROGON_RUN_TOKEN"),
        ];
        assert_eq!(guest_environment(host.clone()), host);
    }

    #[test]
    fn an_empty_environment_stays_empty() {
        assert!(guest_environment(Vec::new()).is_empty());
    }
}
