pub use crate::constants::*;

/// Inserts an optional account-ID namespace into a Slack NATS subject.
///
/// If `account_id` is `None` or empty, returns the bare subject unchanged
/// (backward-compatible with single-account deployments). Otherwise inserts
/// the account ID as the second segment:
///   `"slack.inbound.message"` → `"slack.<id>.inbound.message"`
///
/// This enables running multiple slack-bot + slack-agent pairs on the same
/// NATS cluster without subject collisions.
pub fn for_account(subject: &str, account_id: Option<&str>) -> String {
    match account_id.filter(|id| !id.is_empty()) {
        Some(id) => {
            if let Some(rest) = subject.strip_prefix("slack.") {
                format!("slack.{}.{}", id, rest)
            } else {
                subject.to_string()
            }
        }
        None => subject.to_string(),
    }
}

#[cfg(test)]
mod tests;
