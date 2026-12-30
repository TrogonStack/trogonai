use super::*;

#[test]
fn a_setting_reads_as_its_file_key_and_the_variable_that_overrides_it() {
    for (setting, named) in [
        (ConfigSetting::NatsUrl, "nats.url (NATS_URL)"),
        (ConfigSetting::NatsCreds, "nats.creds (NATS_CREDS)"),
        (ConfigSetting::NatsNkey, "nats.nkey (NATS_NKEY)"),
        (ConfigSetting::NatsUser, "nats.user (NATS_USER)"),
        (ConfigSetting::NatsPassword, "nats.password (NATS_PASSWORD)"),
        (ConfigSetting::NatsToken, "nats.token (NATS_TOKEN)"),
        (ConfigSetting::NatsJwt, "nats.jwt (NATS_JWT)"),
        (ConfigSetting::NatsSeed, "nats.seed (NATS_SEED)"),
        (ConfigSetting::NatsTlsCert, "nats.tls_cert (NATS_CERT)"),
        (ConfigSetting::NatsTlsKey, "nats.tls_key (NATS_KEY)"),
        (ConfigSetting::NatsTlsCa, "nats.tls_ca (NATS_CA)"),
        (
            ConfigSetting::BrokerEnabled,
            "broker.enabled (TROGON_SECRETS_BROKER_ENABLED)",
        ),
        (
            ConfigSetting::BrokerAcquisitionStream,
            "broker.acquisition_stream (TROGON_SECRETS_BROKER_ACQUISITION_STREAM)",
        ),
        (
            ConfigSetting::BrokerCustodyStream,
            "broker.custody_stream (TROGON_SECRETS_BROKER_CUSTODY_STREAM)",
        ),
        (
            ConfigSetting::BrokerRestoreNatsUrl,
            "broker.restore_nats_url (TROGON_SECRETS_BROKER_RESTORE_NATS_URL)",
        ),
        (
            ConfigSetting::BrokerRestoreNatsCreds,
            "broker.restore_nats_creds (TROGON_SECRETS_BROKER_RESTORE_NATS_CREDS)",
        ),
        (
            ConfigSetting::BrokerConnectorAuthoritiesFile,
            "broker.connector_authorities_file (TROGON_SECRETS_BROKER_CONNECTOR_AUTHORITIES_FILE)",
        ),
        (
            ConfigSetting::SessionLeaseEnabled,
            "session_lease.enabled (TROGON_SECRETS_SESSION_LEASE_ENABLED)",
        ),
        (
            ConfigSetting::SessionLeaseTenant,
            "session_lease.tenant (TROGON_SECRETS_SESSION_LEASE_TENANT)",
        ),
        (
            ConfigSetting::SessionLeaseCapacity,
            "session_lease.capacity (TROGON_SECRETS_SESSION_LEASE_CAPACITY)",
        ),
        (
            ConfigSetting::SessionLeaseBootFile,
            "session_lease.boot_file (TROGON_SECRETS_SESSION_LEASE_BOOT_FILE)",
        ),
        (
            ConfigSetting::JournalLeaseBootFile,
            "journal_lease.boot_file (TROGON_SECRETS_JOURNAL_LEASE_BOOT_FILE)",
        ),
        (ConfigSetting::OpenBaoAddress, "openbao.address (OPENBAO_ADDR)"),
        (ConfigSetting::OpenBaoCa, "openbao.ca (OPENBAO_CA)"),
        (ConfigSetting::OpenBaoMount, "openbao.mount (OPENBAO_MOUNT)"),
        (ConfigSetting::OpenBaoRoleId, "openbao.role_id (OPENBAO_ROLE_ID)"),
        (
            ConfigSetting::OpenBaoSecretIdFile,
            "openbao.secret_id_file (OPENBAO_SECRET_ID_FILE)",
        ),
        (
            ConfigSetting::OpenBaoChildTokenRole,
            "openbao.child_token_role (OPENBAO_CHILD_TOKEN_ROLE)",
        ),
        (
            ConfigSetting::OpenBaoChildTokenPolicy,
            "openbao.child_token_policy (OPENBAO_CHILD_TOKEN_POLICY)",
        ),
        (
            ConfigSetting::TenantOwnersFile,
            "release.tenant_owners_file (TROGON_SECRETS_TENANT_OWNERS_FILE)",
        ),
        (
            ConfigSetting::ReleasePoliciesFile,
            "release.policies_file (TROGON_SECRETS_RELEASE_POLICIES_FILE)",
        ),
        (ConfigSetting::XkeySeed, "release.xkey_seed (TROGON_SECRETS_XKEY_SEED)"),
        (
            ConfigSetting::CredentialStream,
            "release.credential_stream (TROGON_SECRETS_CREDENTIAL_STREAM)",
        ),
        (
            ConfigSetting::AdmissionLimit,
            "release.admission_limit (TROGON_SECRETS_ADMISSION_LIMIT)",
        ),
        (
            ConfigSetting::InvalidationStreamReplicas,
            "release.invalidation_stream_replicas (TROGON_SECRETS_INVALIDATION_STREAM_REPLICAS)",
        ),
        (ConfigSetting::AuditTenant, "audit.tenant (TROGON_SECRETS_AUDIT_TENANT)"),
        (
            ConfigSetting::AuditProject,
            "audit.project (TROGON_SECRETS_AUDIT_PROJECT)",
        ),
        (
            ConfigSetting::AuditInstance,
            "audit.instance (TROGON_SECRETS_AUDIT_INSTANCE)",
        ),
    ] {
        assert_eq!(format!("{setting}"), named);
    }
}

#[test]
fn a_setting_only_the_environment_may_hold_reads_as_its_variable() {
    for (setting, named) in [
        (ConfigSetting::NatsTlsDisabled, "NATS_TLS_DISABLED"),
        (ConfigSetting::OpenBaoTlsDisabled, "OPENBAO_TLS_DISABLED"),
    ] {
        assert_eq!(format!("{setting}"), named);
    }
}

#[test]
fn every_setting_is_listed_once_in_the_order_it_is_declared() {
    // A setting added to the enum fails to compile here until it is given its
    // place, and then fails below until it is listed.
    let declared = |setting| match setting {
        ConfigSetting::NatsUrl => 0,
        ConfigSetting::NatsCreds => 1,
        ConfigSetting::NatsNkey => 2,
        ConfigSetting::NatsUser => 3,
        ConfigSetting::NatsPassword => 4,
        ConfigSetting::NatsToken => 5,
        ConfigSetting::NatsJwt => 6,
        ConfigSetting::NatsSeed => 7,
        ConfigSetting::NatsTlsCert => 8,
        ConfigSetting::NatsTlsKey => 9,
        ConfigSetting::NatsTlsCa => 10,
        ConfigSetting::NatsTlsDisabled => 11,
        ConfigSetting::BrokerEnabled => 12,
        ConfigSetting::BrokerAcquisitionStream => 13,
        ConfigSetting::BrokerCustodyStream => 14,
        ConfigSetting::BrokerRestoreNatsUrl => 15,
        ConfigSetting::BrokerRestoreNatsCreds => 16,
        ConfigSetting::OpenBaoAddress => 17,
        ConfigSetting::OpenBaoCa => 18,
        ConfigSetting::OpenBaoTlsDisabled => 19,
        ConfigSetting::OpenBaoMount => 20,
        ConfigSetting::OpenBaoRoleId => 21,
        ConfigSetting::OpenBaoSecretIdFile => 22,
        ConfigSetting::OpenBaoChildTokenRole => 23,
        ConfigSetting::OpenBaoChildTokenPolicy => 24,
        ConfigSetting::TenantOwnersFile => 25,
        ConfigSetting::ReleasePoliciesFile => 26,
        ConfigSetting::XkeySeed => 27,
        ConfigSetting::CredentialStream => 28,
        ConfigSetting::AdmissionLimit => 29,
        ConfigSetting::InvalidationStreamReplicas => 30,
        ConfigSetting::AuditTenant => 31,
        ConfigSetting::AuditProject => 32,
        ConfigSetting::AuditInstance => 33,
        ConfigSetting::BrokerConnectorAuthoritiesFile => 34,
        ConfigSetting::SessionLeaseEnabled => 35,
        ConfigSetting::SessionLeaseTenant => 36,
        ConfigSetting::SessionLeaseCapacity => 37,
        ConfigSetting::SessionLeaseBootFile => 38,
        ConfigSetting::JournalLeaseBootFile => 39,
    };

    for (position, setting) in ConfigSetting::ALL.into_iter().enumerate() {
        assert_eq!(declared(setting), position, "{setting}");
    }
}
