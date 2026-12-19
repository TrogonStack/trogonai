use super::Source;

// The order is persisted at enrollment. Append new sources to retain old positions.
pub(super) const SOURCES: [Source; 11] = [
    Source::Gateway("ACCOUNTS"),
    Source::Gateway("GRANTS"),
    Source::Gateway("CONNECTOR_RELAY_JOURNAL"),
    Source::Gateway("CONNECTION_AUDIT"),
    Source::Broker("BROKER_TEST_EXECUTORS"),
    Source::Broker("SECRETS_CREDENTIAL_HISTORY"),
    Source::Broker("SECRETS_BROKER_ACQUISITION"),
    Source::Broker("SECRETS_BROKER_CUSTODY"),
    Source::Gateway("MODEL_PERMISSIONS"),
    Source::Gateway("PROVIDER_CLAIMS"),
    Source::Gateway("MODEL_EGRESS"),
];
pub(super) const PAGE_SIZE: usize = 25;
