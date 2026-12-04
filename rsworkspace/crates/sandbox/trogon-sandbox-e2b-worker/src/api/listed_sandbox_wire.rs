use std::collections::BTreeMap;

use serde::Deserialize;

/// One entry of `GET /v2/sandboxes`: the fields a metadata lookup reads.
#[derive(Deserialize)]
pub(super) struct ListedSandboxWire {
    #[serde(rename = "sandboxID")]
    pub(super) sandbox_id: String,
    pub(super) metadata: Option<BTreeMap<String, String>>,
}

impl ListedSandboxWire {
    /// Whether this sandbox carries every entry of `filter`. The lookup checks this itself, so a server that ignored
    /// the filter could not get an unrelated sandbox deleted.
    pub(super) fn matches(&self, filter: &BTreeMap<String, String>) -> bool {
        self.metadata
            .as_ref()
            .is_some_and(|metadata| filter.iter().all(|(key, value)| metadata.get(key) == Some(value)))
    }
}
