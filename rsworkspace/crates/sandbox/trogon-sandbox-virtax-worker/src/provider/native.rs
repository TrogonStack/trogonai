mod config;
mod profiles;

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use trogon_sandbox_contract::{CommandEnv, LeaseRequest, NetworkPolicy};
use trogon_sandbox_protocol::{NativeOptionsError, options_for, reject_unknown_keys};

pub use self::config::VirtaxConfig;
pub(crate) use self::profiles::Profile;
pub use self::profiles::TenantProfiles;
use crate::PROVIDER;
use crate::provider_error::ProviderError;

#[derive(Default)]
pub(crate) struct Provisioning {
    pub(crate) cpus: u32,
    pub(crate) memory_mib: u32,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) user: Option<String>,
    pub(crate) working_dir: Option<String>,
    pub(crate) options: Options,
    pub(crate) profile: Profile,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Options {
    pub(crate) command: Vec<String>,
    pub(crate) args: Vec<String>,
    pub(crate) stop_signal: Option<String>,
    pub(crate) when_it_ends: Option<String>,
    pub(crate) most_cpus: Option<u32>,
    pub(crate) most_memory_mib: Option<u32>,
    pub(crate) name: Option<String>,
    pub(crate) labels: BTreeMap<String, String>,
    pub(crate) tags: Vec<String>,
    pub(crate) disk_name: Option<String>,
    pub(crate) disk_labels: BTreeMap<String, String>,
    pub(crate) disk_tags: Vec<String>,
    profile: Option<String>,
}

fn valid_word(word: &str) -> bool {
    !word.trim().is_empty() && !word.contains('\0')
}

fn valid_pairs(pairs: &BTreeMap<String, String>) -> bool {
    pairs
        .iter()
        .all(|(name, value)| valid_word(name) && !name.contains('=') && !value.contains('\0'))
}

pub(super) fn valid_env(env: &BTreeMap<String, String>) -> bool {
    valid_pairs(env) && !env.contains_key(CommandEnv::RESERVED_KEY)
}

impl Options {
    fn parse(native: Option<&Value>) -> Result<Self, ProviderError> {
        let object = options_for(PROVIDER, native)?;
        reject_unknown_keys(
            &object,
            &[
                "command",
                "args",
                "stop_signal",
                "when_it_ends",
                "most_cpus",
                "most_memory_mib",
                "name",
                "labels",
                "tags",
                "disk_name",
                "disk_labels",
                "disk_tags",
                "profile",
            ],
        )?;
        if object.values().any(Value::is_null) {
            return Err(NativeOptionsError::new("Virtax options cannot be null").into());
        }
        let options: Self = serde_json::from_value(Value::Object(object))
            .map_err(|_| NativeOptionsError::new("invalid native.virtax option"))?;
        if options.command.first().is_some_and(|word| !valid_word(word))
            || options
                .command
                .iter()
                .chain(&options.args)
                .any(|word| word.contains('\0'))
            || !matches!(
                options.when_it_ends.as_deref(),
                None | Some("stop" | "restart" | "restart-on-failure")
            )
            || options.stop_signal.as_deref().is_some_and(|word| !valid_word(word))
        {
            return Err(NativeOptionsError::new("invalid Virtax boot command or stop policy").into());
        }
        for (name, labels, tags) in [
            (&options.name, &options.labels, &options.tags),
            (&options.disk_name, &options.disk_labels, &options.disk_tags),
        ] {
            if name.as_deref().is_some_and(|word| !valid_word(word))
                || !valid_pairs(labels)
                || labels.contains_key("trogon-attempt")
                || tags.iter().any(|tag| !valid_word(tag))
            {
                return Err(NativeOptionsError::new("invalid Virtax metadata or reserved trogon-attempt label").into());
            }
        }
        Ok(options)
    }
}

impl Provisioning {
    pub(super) fn new(config: &VirtaxConfig, request: &LeaseRequest) -> Result<Self, ProviderError> {
        let spec = &request.spec;
        let options = Options::parse(request.native.as_ref())?;
        let millicpu = spec.vcpu_millis().unwrap_or(config.cpus * 1000);
        let cpus = millicpu / 1000;
        let memory_mib = spec.memory_mib().get();
        if cpus == 0
            || !millicpu.is_multiple_of(1000)
            || !(cpus..=config.cpus).contains(&options.most_cpus.unwrap_or(cpus))
            || !(memory_mib..=config.memory_mib).contains(&options.most_memory_mib.unwrap_or(memory_mib))
            || options
                .most_memory_mib
                .is_some_and(|most| !(most - memory_mib).is_multiple_of(128))
            || spec.disk_mib().is_some()
        {
            return Err(ProviderError::Rejected(
                "Virtax requires whole CPUs, boot and growth sizes within worker limits, and image-sized storage",
            ));
        }
        let profile = config.profiles.resolve(&request.tenant, options.profile.as_deref())?;
        if !matches!(
            (spec.network_policy(), profile.nets.is_empty()),
            (None | Some(NetworkPolicy::DenyAll), true) | (Some(NetworkPolicy::AllowAll), false)
        ) {
            return Err(ProviderError::Rejected(
                "Virtax network interfaces require a granted profile and explicit allow_all",
            ));
        }
        if !valid_env(spec.env())
            || spec.env().keys().any(|key| profile.env_secret.contains_key(key))
            || spec.user().is_some_and(|user| !valid_word(user))
            || spec
                .working_dir()
                .is_some_and(|dir| !dir.starts_with('/') || dir.contains('\0'))
        {
            return Err(ProviderError::Rejected(
                "invalid Virtax environment, user or working directory",
            ));
        }
        Ok(Self {
            cpus,
            memory_mib,
            env: spec.env().clone(),
            user: spec.user().map(str::to_owned),
            working_dir: spec.working_dir().map(str::to_owned),
            options,
            profile,
        })
    }
}

#[cfg(test)]
mod tests;
