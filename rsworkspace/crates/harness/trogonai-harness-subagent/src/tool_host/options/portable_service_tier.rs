use serde::{Deserialize, Serialize};
use trogonai_harness_types::service_tier::ServiceTierPreference;
pub fn serialize<S: serde::Serializer>(value: &ServiceTierPreference, serializer: S) -> Result<S::Ok, S::Error> {
    value.enabled().serialize(serializer)
}
pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<ServiceTierPreference, D::Error> {
    Ok(ServiceTierPreference::from_enabled(bool::deserialize(deserializer)?))
}
