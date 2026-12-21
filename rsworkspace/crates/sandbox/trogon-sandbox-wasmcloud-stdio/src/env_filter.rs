use crate::constants::TOKEN_ENV;

/// The environment the guest sees: everything the host passed except the run token, which only
/// the runner may read.
pub fn guest_environment(host: Vec<(String, String)>) -> Vec<(String, String)> {
    host.into_iter().filter(|(name, _)| name != TOKEN_ENV).collect()
}

#[cfg(test)]
mod tests;
