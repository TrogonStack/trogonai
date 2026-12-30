//! Check configured file selectors. The operator must also ensure each file
//! authenticates a different broker principal.
use std::collections::HashSet;
use std::path::Path;

use super::error::HandoffJournalConfigError;
use super::wire::HandoffJournalConfigWire;

pub(super) fn require_distinct(wire: &HandoffJournalConfigWire) -> Result<(), HandoffJournalConfigError> {
    let mut seen = HashSet::new();
    for holder in [&wire.sender, &wire.recipient, &wire.recovery] {
        for identity in [&holder.monitor, &holder.lease, &holder.storage] {
            for path in [&identity.creds, &identity.client_cert, &identity.client_key]
                .into_iter()
                .flatten()
            {
                if !seen.insert(Path::new(path)) {
                    return Err(HandoffJournalConfigError::SharedCredentials);
                }
            }
        }
    }
    Ok(())
}
