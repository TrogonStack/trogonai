use std::path::PathBuf;

use trogon_nats::{NatsConfig, NatsSettings, NatsToken};
use trogon_std::env::ReadEnv;

use super::broker::store::{ACQUISITION_STREAM, BrokerStoreConfig, CUSTODY_STREAM};
use super::service_config::env_value;
use super::{ConfigSetting, ServiceConfigError};

/// Operator configuration for the native Credential Broker.
///
/// The broker is disabled unless `broker.enabled` says otherwise. When it is
/// enabled, the restore-fence NATS connection is required and must name a
/// JetStream context governed separately from the broker histories.
#[derive(Clone, Debug)]
pub struct BrokerConfig {
    pub enabled: bool,
    pub stores: BrokerStoreConfig,
    pub restore_nats: Option<NatsConfig>,
    pub connector_authorities_file: Option<PathBuf>,
}

impl BrokerConfig {
    pub(crate) fn from_wire(
        wire: super::broker_section_wire::BrokerSectionWire,
        env: &impl ReadEnv,
    ) -> Result<Self, ServiceConfigError> {
        let enabled = match env_value(env, ConfigSetting::BrokerEnabled)? {
            Some(raw) => parse_bool(ConfigSetting::BrokerEnabled, &raw)?,
            None => wire.enabled.unwrap_or(false),
        };
        let acquisition_stream = stream(
            env,
            ConfigSetting::BrokerAcquisitionStream,
            wire.acquisition_stream,
            ACQUISITION_STREAM,
        )?;
        let custody_stream = stream(
            env,
            ConfigSetting::BrokerCustodyStream,
            wire.custody_stream,
            CUSTODY_STREAM,
        )?;
        let restore_url =
            super::service_config::layered(env, ConfigSetting::BrokerRestoreNatsUrl, wire.restore_nats_url)?;
        let restore_creds =
            super::service_config::layered(env, ConfigSetting::BrokerRestoreNatsCreds, wire.restore_nats_creds)?;
        let restore_nats = match restore_url {
            Some(url) => Some(
                NatsSettings {
                    url: Some(url),
                    creds: restore_creds,
                    ..Default::default()
                }
                .resolve(env),
            ),
            None if enabled => {
                return Err(ServiceConfigError::Missing {
                    setting: ConfigSetting::BrokerRestoreNatsUrl,
                });
            }
            None => None,
        };
        Ok(Self {
            enabled,
            stores: BrokerStoreConfig {
                acquisition_stream,
                custody_stream,
            },
            restore_nats,
            connector_authorities_file: super::service_config::layered(
                env,
                ConfigSetting::BrokerConnectorAuthoritiesFile,
                wire.connector_authorities_file,
            )?
            .map(PathBuf::from),
        })
    }
}

fn stream(
    env: &impl ReadEnv,
    setting: ConfigSetting,
    file: Option<String>,
    default: &str,
) -> Result<String, ServiceConfigError> {
    let value = super::service_config::layered(env, setting, file)?.unwrap_or_else(|| default.to_owned());
    NatsToken::new(value.clone())
        .map(|token| token.to_string())
        .map_err(|source| ServiceConfigError::BrokerStream { setting, source })
}

fn parse_bool(setting: ConfigSetting, raw: &str) -> Result<bool, ServiceConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ServiceConfigError::NotABoolean {
            setting,
            value: raw.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests;
