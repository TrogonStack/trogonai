pub(super) const PROVIDER_CONFIGURATION_SERVICE: &str = "ProviderConfigurationService";
pub(super) const CONNECTION_CONTROL_SERVICE: &str = "ConnectionControlService";
pub(super) const PROVIDER_CONFIGURATION_METHODS: &[&str] = &[
    "PublishConnectorRelease",
    "GetConnectorRelease",
    "ListConnectorReleases",
    "ChangeConnectorReleaseStanding",
    "CreateProviderApp",
    "UpdateProviderApp",
    "GetProviderApp",
    "ListProviderApps",
];
pub(super) const CONNECTION_CONTROL_METHODS: &[&str] = &[
    "StartConnect",
    "ProvisionGrantConnection",
    "Reconnect",
    "Disconnect",
    "CancelConnect",
    "GetAuthorizationStatus",
    "GetConnectionStatus",
    "ListConnectionStatuses",
    "GetControlRequest",
];
