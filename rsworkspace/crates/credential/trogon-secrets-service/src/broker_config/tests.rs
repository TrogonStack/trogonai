use trogon_std::env::InMemoryEnv;

use super::*;
use crate::broker::store::{ACQUISITION_STREAM, CUSTODY_STREAM};

fn env() -> InMemoryEnv {
    InMemoryEnv::new()
}

#[test]
fn the_broker_is_disabled_by_default() {
    let config = BrokerConfig::from_wire(Default::default(), &env()).unwrap();
    assert!(!config.enabled);
    assert!(config.restore_nats.is_none());
    assert_eq!(config.stores.acquisition_stream, ACQUISITION_STREAM);
    assert_eq!(config.stores.custody_stream, CUSTODY_STREAM);
}

#[test]
fn an_enabled_broker_requires_a_separately_governed_restore_connection() {
    let wire = crate::broker_section_wire::BrokerSectionWire {
        enabled: Some(true),
        ..Default::default()
    };
    assert!(matches!(
        BrokerConfig::from_wire(wire, &env()),
        Err(ServiceConfigError::Missing {
            setting: ConfigSetting::BrokerRestoreNatsUrl
        })
    ));
}

#[test]
fn the_restore_connection_is_read_from_the_environment() {
    let env = env();
    env.set(ConfigSetting::BrokerEnabled.env(), "true");
    env.set(
        ConfigSetting::BrokerRestoreNatsUrl.env(),
        "nats://restore.internal:4222",
    );
    env.set(ConfigSetting::BrokerRestoreNatsCreds.env(), "/etc/trogon/restore.creds");
    let config = BrokerConfig::from_wire(Default::default(), &env).unwrap();
    assert!(config.enabled);
    let restore = config.restore_nats.unwrap();
    assert_eq!(restore.servers, vec!["nats://restore.internal:4222"]);
}

#[test]
fn an_invalid_boolean_is_refused() {
    let env = env();
    env.set(ConfigSetting::BrokerEnabled.env(), "maybe");
    assert!(matches!(
        BrokerConfig::from_wire(Default::default(), &env),
        Err(ServiceConfigError::NotABoolean {
            setting: ConfigSetting::BrokerEnabled,
            ..
        })
    ));
}

#[test]
fn the_authority_file_environment_setting_overrides_the_service_file() {
    let env = env();
    env.set(
        ConfigSetting::BrokerConnectorAuthoritiesFile.env(),
        "/etc/trogon/runtime-authorities.toml",
    );
    let wire = crate::broker_section_wire::BrokerSectionWire {
        connector_authorities_file: Some("/etc/trogon/default-authorities.toml".to_owned()),
        ..Default::default()
    };
    let config = BrokerConfig::from_wire(wire, &env).unwrap();
    assert_eq!(
        config.connector_authorities_file.as_deref(),
        Some(std::path::Path::new("/etc/trogon/runtime-authorities.toml"))
    );
}

#[test]
fn a_stream_name_must_be_a_nats_token() {
    let env = env();
    env.set(ConfigSetting::BrokerAcquisitionStream.env(), "not a token");
    assert!(matches!(
        BrokerConfig::from_wire(Default::default(), &env),
        Err(ServiceConfigError::BrokerStream {
            setting: ConfigSetting::BrokerAcquisitionStream,
            ..
        })
    ));
}
