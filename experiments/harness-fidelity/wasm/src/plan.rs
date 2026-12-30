//! The loader supplies a registration independently of the encoded plan.
//! Only the admitted plan's typed settings drive the guest.

include!(concat!(env!("OUT_DIR"), "/settings/bindings.rs"));

use crate::compose::{Command, History, Opening, Settings};
use anyhow::{Context, Result, bail, ensure};
use buffa::{Message, MessageName};
use buffa_types::google::protobuf::{Any, Struct};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogon_session_plan::{
    PlanError, RegisteredPlanDecoder, RegisteredPlanInputs, RuntimePlanInterpreter,
};
use trogonai_proto::session_contracts::trogonai::{
    agents::agents::v1alpha1 as agent,
    projects::projects::v1alpha1::ProjectId,
    session::{plans::v1alpha1 as plan, sessions::v1alpha1 as session},
};

use wire::trogonai::harness::fidelity::v1alpha1::{self as proto, HarnessSettings};

const SETTINGS_SCHEMA: &[u8] =
    include_bytes!("../proto/trogonai/harness/fidelity/v1alpha1/harness_settings.proto");

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    #[serde(deserialize_with = "local_name")]
    pub agent: String,
    pub revision: u64,
    pub settings: Settings,
    #[serde(skip)]
    retained: Option<Box<Retained>>,
}

#[derive(Clone, Debug)]
struct Retained {
    reference: agent::AgentRevisionRef,
    original: agent::StoredAgentConfiguration,
}

impl Registration {
    pub fn is_registered(&self) -> bool {
        self.retained.is_some()
    }

    #[cfg(feature = "hosted")]
    pub fn from_history(
        reference: &agent::AgentRevisionRef,
        original: agent::StoredAgentConfiguration,
        artifact: &str,
    ) -> Result<Self> {
        ensure!(
            reference.configuration.configuration_digest == original.configuration_digest,
            "unregistered configuration"
        );
        Ok(Self {
            agent: reference.agent_id.clone(),
            revision: reference.revision_number,
            settings: read_settings(&original, artifact)?,
            retained: Some(Box::new(Retained {
                reference: reference.clone(),
                original,
            })),
        })
    }

    fn source(&self, binding: &Binding) -> Retained {
        if let Some(retained) = self.retained.as_deref() {
            return retained.clone();
        }
        let original = binding.original(self.settings);
        Retained {
            reference: revision(self, &original),
            original,
        }
    }
}

// Persistent identities must come from protected history, never an inline registration.
fn local_name<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let name = String::deserialize(deserializer)?;
    if name.starts_with("did:") {
        return Err(serde::de::Error::custom(
            "registry identity requires protected history",
        ));
    }
    Ok(name)
}

impl From<Settings> for HarnessSettings {
    fn from(settings: Settings) -> Self {
        Self {
            opening: match settings.opening {
                Opening::Builtin => proto::Opening::Builtin,
                Opening::Pi => proto::Opening::Pi,
                Opening::FreeHand => proto::Opening::FreeHand,
            }
            .into(),
            command: match settings.command {
                Command::Workspace => proto::Command::Workspace,
                Command::Pi => proto::Command::Pi,
                Command::FreeHand => proto::Command::FreeHand,
            }
            .into(),
            history: match settings.history {
                History::Builtin => proto::History::Builtin,
                History::Pi => proto::History::Pi,
                History::FreeHand => proto::History::FreeHand,
            }
            .into(),
            file_tools: settings.file_tools,
            transcript: settings.transcript,
            system_guidance: settings.system_guidance,
            completion: settings.completion,
        }
    }
}

impl TryFrom<HarnessSettings> for Settings {
    type Error = anyhow::Error;

    fn try_from(value: HarnessSettings) -> Result<Self> {
        Ok(Self {
            opening: match value.opening.as_known() {
                Some(proto::Opening::Builtin) => Opening::Builtin,
                Some(proto::Opening::Pi) => Opening::Pi,
                Some(proto::Opening::FreeHand) => Opening::FreeHand,
                _ => bail!("unknown opening"),
            },
            command: match value.command.as_known() {
                Some(proto::Command::Workspace) => Command::Workspace,
                Some(proto::Command::Pi) => Command::Pi,
                Some(proto::Command::FreeHand) => Command::FreeHand,
                _ => bail!("unknown command"),
            },
            history: match value.history.as_known() {
                Some(proto::History::Builtin) => History::Builtin,
                Some(proto::History::Pi) => History::Pi,
                Some(proto::History::FreeHand) => History::FreeHand,
                _ => bail!("unknown history"),
            },
            file_tools: value.file_tools,
            transcript: value.transcript,
            system_guidance: value.system_guidance,
            completion: value.completion,
        })
    }
}

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn contract<T: MessageName>(definition_digest: agent::Digest) -> agent::ConfigurationContractRef {
    agent::ConfigurationContractRef {
        message_type: T::FULL_NAME.into(),
        version: "1".into(),
        definition_digest: definition_digest.into(),
    }
}

pub const PROJECT: &str = "harness-fidelity";

struct Binding {
    implementation: agent::AgentImplementation,
    contract: agent::ConfigurationContractRef,
    execution: agent::ConfigurationContractRef,
    filesystem: agent::ConfigurationContractRef,
}

impl Binding {
    fn new(artifact: &str) -> Result<Self> {
        ensure!(
            artifact.len() == 64
                && artifact
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "invalid linked component digest"
        );
        let linked = agent::Digest {
            algorithm: "sha256".into(),
            value: hex::decode(artifact)?,
        };
        let implementation = agent::AgentImplementation {
            definition_digest: linked.clone().into(),
            implementation: Some(
                agent::agent_implementation::Implementation::RegisteredExtension(Box::new(
                    agent::RegisteredExtensionVersionRef {
                        extension_id: "wasm-composition-trial".into(),
                        version: artifact.into(),
                    },
                )),
            ),
            ..Default::default()
        };

        Ok(Self {
            implementation,
            contract: contract::<HarnessSettings>(digest(SETTINGS_SCHEMA)),
            execution: contract::<session::StoredSessionExecutionPlan>(linked.clone()),
            filesystem: contract::<session::CheckoutRef>(linked),
        })
    }

    fn native(&self, settings: Settings) -> agent::NativeConfiguration {
        let bytes = HarnessSettings::from(settings).encode_to_vec();
        agent::NativeConfiguration {
            contract: self.contract.clone().into(),
            configuration_digest: digest(&bytes).into(),
            configuration_bytes: bytes,
        }
    }

    fn original(&self, settings: Settings) -> agent::StoredAgentConfiguration {
        let packed = Any::pack(&HarnessSettings::from(settings), HarnessSettings::TYPE_URL);
        let original = agent::AgentConfiguration {
            contract_version: 1,
            runtime: self.implementation.clone().into(),
            settings: packed.into(),
            description: "Harness composition trial".into(),
            ..Default::default()
        }
        .encode_to_vec();

        agent::StoredAgentConfiguration {
            configuration_digest: digest(&original).into(),
            configuration_bytes: original,
        }
    }

    fn interpret(&self, original: &agent::AgentConfiguration) -> Result<Settings, PlanError> {
        let packed = original
            .settings
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        let typed =
            HarnessSettings::decode_from_slice(&packed.value).map_err(|_| PlanError::Wire)?;
        let settings = Settings::try_from(typed).map_err(|_| PlanError::UnsupportedRuntime)?;
        if (settings.command == Command::Workspace && settings.file_tools)
            || self.original(settings).configuration_bytes != original.encode_to_vec()
        {
            return Err(PlanError::UnsupportedRuntime);
        }
        Ok(settings)
    }
}

impl RuntimePlanInterpreter for Binding {
    fn implementation(&self) -> &agent::AgentImplementation {
        &self.implementation
    }
    fn settings_contract(&self) -> &agent::ConfigurationContractRef {
        &self.contract
    }
    fn settings_type_url(&self) -> &str {
        HarnessSettings::TYPE_URL
    }
    fn execution_contract(&self) -> &agent::ConfigurationContractRef {
        &self.execution
    }
    fn validate_and_project(
        &self,
        original: &agent::AgentConfiguration,
        plan: &plan::SessionExecutionPlan,
    ) -> Result<agent::NativeConfiguration, PlanError> {
        if plan.working_directory.filesystem_contract.as_option() != Some(&self.filesystem)
            || plan.working_directory.relative_path.as_deref() != Some("")
        {
            return Err(PlanError::UnsupportedRuntime);
        }
        Ok(self.native(self.interpret(original)?))
    }
}

#[cfg(any(feature = "hosted", test))]
pub fn configuration(
    settings: Settings,
    artifact: &str,
) -> Result<agent::StoredAgentConfiguration> {
    let binding = Binding::new(artifact)?;
    let stored = binding.original(settings);
    ensure!(
        read_settings(&stored, artifact)? == settings,
        "unsupported configuration"
    );
    Ok(stored)
}

#[cfg(any(feature = "hosted", test))]
fn read_settings(stored: &agent::StoredAgentConfiguration, artifact: &str) -> Result<Settings> {
    let binding = Binding::new(artifact)?;
    let original = decoder()?.decode_agent_configuration(&stored.configuration_bytes)?;
    let settings = binding.interpret(&original)?;
    ensure!(
        *stored == binding.original(settings),
        "configuration differs from registration"
    );
    Ok(settings)
}

fn decoder() -> Result<RegisteredPlanDecoder, PlanError> {
    RegisteredPlanDecoder::new(RegisteredPlanDecoder::compiled_contract())
}

fn checkout(cwd: &str) -> Result<session::CheckoutRef> {
    ensure!(
        cwd.len() <= 2048 - "memory://".len()
            && cwd.starts_with('/')
            && cwd[1..]
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
            && cwd
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b)),
        "invalid memory checkout directory"
    );
    Ok(session::CheckoutRef {
        checkout_id: "workspace".into(),
        uri: format!("memory://{cwd}"),
        revision: None,
    })
}

fn revision(
    reg: &Registration,
    stored: &agent::StoredAgentConfiguration,
) -> agent::AgentRevisionRef {
    agent::AgentRevisionRef {
        agent_id: reg.agent.clone(),
        revision_number: reg.revision,
        configuration: agent::AgentConfigurationRef {
            configuration_digest: stored.configuration_digest.clone(),
        }
        .into(),
    }
}

/// The loader pins the linked component independently of the saved session.
/// Model access and compaction are local to that component. Live grants never
/// enter either artifact.
pub fn encode(reg: &Registration, session: &str, cwd: &str, artifact: &str) -> Result<Vec<u8>> {
    ensure!(
        (1..=128).contains(&session.len())
            && (1..=128).contains(&reg.agent.len())
            && reg.revision > 0,
        "invalid trial identity"
    );

    let binding = Binding::new(artifact)?;
    let Retained {
        reference,
        original,
    } = reg.source(&binding);
    let native = binding.native(reg.settings);
    let plan_bytes = plan::SessionExecutionPlan {
        contract_version: Some(1),
        contract: RegisteredPlanDecoder::compiled_contract().into(),
        session_id: Some(session.into()),
        project_id: ProjectId {
            value: PROJECT.into(),
        }
        .into(),
        effective_configuration: reference.configuration.clone(),
        agent_revision: reference.into(),
        implementation: binding.implementation.into(),
        runtime_settings: native.clone().into(),
        effective_runtime_configuration: native.into(),
        variables: agent::VariableBindings {
            values: Struct::default().into(),
        }
        .into(),
        model_access: plan::ModelAccessProfile {
            profile: Some(plan::model_access_profile::Profile::NoManagedAccess(
                Box::default(),
            )),
        }
        .into(),
        compaction: plan::CompactionProfile {
            profile: Some(plan::compaction_profile::Profile::NoPlatformCompaction(
                Box::default(),
            )),
        }
        .into(),
        execution_contract: binding.execution.into(),
        working_directory: plan::WorkingDirectory {
            checkout: checkout(cwd)?.into(),
            relative_path: Some(String::new()),
            filesystem_contract: binding.filesystem.into(),
        }
        .into(),
        ..Default::default()
    }
    .encode_to_vec();
    ensure!(plan_bytes.len() <= 65_536, "plan too large");

    let mut bytes = Vec::new();
    original.encode_length_delimited(&mut bytes);
    session::StoredSessionExecutionPlan {
        plan_digest: session::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&plan_bytes).to_vec(),
        }
        .into(),
        plan_bytes,
    }
    .encode_length_delimited(&mut bytes);
    Ok(bytes)
}

pub fn admit(
    bytes: &[u8],
    reg: &Registration,
    session: &str,
    cwd: &str,
    artifact: &str,
) -> Result<Settings> {
    let binding = Binding::new(artifact)?;
    let Retained {
        reference,
        original,
    } = reg.source(&binding);
    let mut remaining = bytes;
    let supplied = agent::StoredAgentConfiguration::decode_length_delimited(&mut remaining)?;
    let stored = session::StoredSessionExecutionPlan::decode_length_delimited(&mut remaining)?;
    let mut canonical = Vec::new();
    original.encode_length_delimited(&mut canonical);
    stored.encode_length_delimited(&mut canonical);
    ensure!(
        remaining.is_empty() && bytes == canonical && supplied == original,
        "noncanonical configuration or plan frame"
    );
    let admitted = decoder()?.admit_registered(
        &stored,
        RegisteredPlanInputs {
            project_id: PROJECT,
            session_id: session,
            checkout: &checkout(cwd)?,
            revision: &reference,
            original_configuration: &original.configuration_bytes,
            interpreter: &binding,
        },
    )?;
    let typed = HarnessSettings::decode_from_slice(
        &admitted
            .value()
            .effective_runtime_configuration
            .configuration_bytes,
    )
    .context("invalid effective settings")?;
    typed.try_into()
}

/// Negative control. Change the settings contract and refresh the envelope digest.
pub fn unknown_contract(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut remaining = bytes;
    let original = agent::StoredAgentConfiguration::decode_length_delimited(&mut remaining)?;
    let mut stored = session::StoredSessionExecutionPlan::decode_length_delimited(&mut remaining)?;
    let mut plan = plan::SessionExecutionPlan::decode_from_slice(&stored.plan_bytes)?;
    plan.runtime_settings
        .get_or_insert_default()
        .contract
        .get_or_insert_default()
        .version = "2".into();
    stored.plan_bytes = plan.encode_to_vec();
    stored.plan_digest.get_or_insert_default().value = Sha256::digest(&stored.plan_bytes).to_vec();
    let mut edited = Vec::new();
    original.encode_length_delimited(&mut edited);
    stored.encode_length_delimited(&mut edited);
    Ok(edited)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration() -> Registration {
        Registration {
            agent: "custom".into(),
            retained: None,
            revision: 9,
            settings: Settings {
                opening: Opening::Pi,
                command: Command::FreeHand,
                history: History::Builtin,
                file_tools: true,
                transcript: true,
                system_guidance: true,
                completion: false,
            },
        }
    }

    #[test]
    fn framed_artifacts_pin_the_same_configuration_and_runtime() -> Result<()> {
        let reg = registration();
        let artifact = "ab".repeat(32);
        let cwd = "/work/nested";
        let bytes = encode(&reg, "s", cwd, &artifact)?;
        assert_eq!(admit(&bytes, &reg, "s", cwd, &artifact)?, reg.settings);
        let mut remaining = bytes.as_slice();
        let stored_agent =
            agent::StoredAgentConfiguration::decode_length_delimited(&mut remaining)?;
        let stored_plan =
            session::StoredSessionExecutionPlan::decode_length_delimited(&mut remaining)?;
        assert!(remaining.is_empty());
        assert_eq!(
            stored_agent.configuration_digest.as_option(),
            Some(&digest(&stored_agent.configuration_bytes))
        );
        assert_eq!(
            stored_plan.plan_digest.value,
            Sha256::digest(&stored_plan.plan_bytes).to_vec()
        );
        let original =
            agent::AgentConfiguration::decode_from_slice(&stored_agent.configuration_bytes)?;
        let plan = plan::SessionExecutionPlan::decode_from_slice(&stored_plan.plan_bytes)?;
        assert_eq!(
            plan.agent_revision.configuration.configuration_digest,
            stored_agent.configuration_digest
        );
        assert_eq!(
            plan.effective_configuration,
            plan.agent_revision.configuration
        );
        assert_eq!(plan.implementation, original.runtime);
        assert_eq!(plan.implementation.definition_digest.value, vec![0xab; 32]);
        assert_eq!(plan.runtime_settings, plan.effective_runtime_configuration);
        assert_eq!(original.settings.type_url, HarnessSettings::TYPE_URL);
        assert_eq!(plan.agent_revision.revision_number, reg.revision);
        assert_eq!(plan.agent_revision.agent_id, reg.agent);
        assert_eq!(plan.working_directory.checkout.uri, "memory:///work/nested");
        assert_eq!(
            plan.runtime_settings.contract.message_type,
            HarnessSettings::FULL_NAME
        );
        assert_eq!(
            plan.runtime_settings.contract.definition_digest.as_option(),
            Some(&digest(SETTINGS_SCHEMA))
        );
        assert_eq!(
            plan.runtime_settings.configuration_bytes,
            original.settings.value.as_ref()
        );
        assert_eq!(
            HarnessSettings::decode_from_slice(&original.settings.value)?,
            HarnessSettings::from(reg.settings)
        );
        Ok(())
    }

    #[test]
    fn substitutions_and_invalid_launch_inputs_fail_before_launch() -> Result<()> {
        let reg = registration();
        let artifact = "ab".repeat(32);
        let mut bytes = encode(&reg, "s", "/work", &artifact)?;
        assert!(admit(&bytes, &reg, "other", "/work", &artifact).is_err());
        assert!(admit(&bytes, &reg, "s", "/work/sub", &artifact).is_err());
        assert!(admit(&bytes, &reg, "s", "/work", &"cd".repeat(32)).is_err());
        assert!(encode(&reg, "s", "/work", &artifact.to_uppercase()).is_err());
        assert!(encode(&reg, "s", "/work", "unlinked").is_err());
        for cwd in ["relative", "/work//dir", "/work/../dir", "/work#fragment"] {
            assert!(encode(&reg, "s", cwd, &artifact).is_err());
        }
        let mut changed = reg.clone();
        changed.settings.history = History::FreeHand;
        assert!(admit(&bytes, &changed, "s", "/work", &artifact).is_err());
        changed = reg.clone();
        changed.agent = "other".into();
        assert!(admit(&bytes, &changed, "s", "/work", &artifact).is_err());
        changed = reg.clone();
        changed.revision += 1;
        assert!(admit(&bytes, &changed, "s", "/work", &artifact).is_err());
        changed.revision = 0;
        assert!(encode(&changed, "s", "/work", &artifact).is_err());
        bytes.push(0);
        assert!(admit(&bytes, &reg, "s", "/work", &artifact).is_err());
        Ok(())
    }

    #[test]
    fn all_settings_choices_round_trip_and_unspecified_values_are_refused() -> Result<()> {
        for opening in [Opening::Builtin, Opening::Pi, Opening::FreeHand] {
            for command in [Command::Workspace, Command::Pi, Command::FreeHand] {
                for history in [History::Builtin, History::Pi, History::FreeHand] {
                    let settings = Settings {
                        opening,
                        command,
                        history,
                        ..registration().settings
                    };
                    assert_eq!(
                        Settings::try_from(HarnessSettings::from(settings))?,
                        settings
                    );
                }
            }
        }
        assert!(Settings::try_from(HarnessSettings::default()).is_err());
        Ok(())
    }

    #[test]
    fn replacing_a_contract_and_recomputing_its_digest_cannot_change_registration() -> Result<()> {
        let reg = registration();
        let artifact = "ab".repeat(32);
        let bytes = encode(&reg, "s", "/work", &artifact)?;
        let edited = unknown_contract(&bytes)?;
        assert!(admit(&edited, &reg, "s", "/work", &artifact).is_err());
        Ok(())
    }
}
