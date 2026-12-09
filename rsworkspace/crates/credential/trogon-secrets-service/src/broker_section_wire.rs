use serde::Deserialize;

/// The `[broker]` section as written.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrokerSectionWire {
    pub(crate) enabled: Option<bool>,
    pub(crate) acquisition_stream: Option<String>,
    pub(crate) custody_stream: Option<String>,
    pub(crate) restore_nats_url: Option<String>,
    pub(crate) restore_nats_creds: Option<String>,
    pub(crate) connector_authorities_file: Option<String>,
}
