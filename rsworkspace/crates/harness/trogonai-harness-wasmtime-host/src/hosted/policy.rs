//! Each decision runs in a fresh, metered instance with no imports.

use std::io::Read;
use std::path::Path;

use trogonai_harness_acp::hosted::{HostedPolicy, RecoveryAdvice};
use trogonai_harness_tool_roles::metered_engine;
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, Store, StoreLimits};

use super::bindings::trogonstack::trogonai::hosted_policy as bridge;
use super::constants::{POLICY_BYTES, POLICY_FUEL};
use super::{HostedState, ResourceBudget};

#[allow(missing_docs)]
mod bindings {
    wasmtime::component::bindgen!({
        path: "../../../wit",
        world: "hosted-policy-plugin",
    });
}

use bindings::exports::trogonstack::trogonai::hosted_policy as guest;
use bindings::{HostedPolicyPlugin, HostedPolicyPluginPre};

/// A launcher's isolated history and overflow advisor.
pub struct HostedPolicyComponent {
    engine: Engine,
    prepared: HostedPolicyPluginPre<StoreLimits>,
}

impl HostedPolicyComponent {
    /// Loads a binary component from a launcher-selected absolute path.
    ///
    /// # Errors
    /// Refuses oversized components, imports or missing policy exports.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        anyhow::ensure!(path.is_absolute(), "expected an absolute component path");
        anyhow::ensure!(path.is_file(), "expected a regular policy file");
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(POLICY_BYTES + 1)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() as u64 <= POLICY_BYTES, "policy file too large");
        let engine = metered_engine()?;
        let component = Component::from_binary(&engine, &bytes)?;
        anyhow::ensure!(
            component.component_type().imports(&engine).next().is_none(),
            "policy imports are forbidden"
        );
        let prepared = HostedPolicyPluginPre::new(Linker::new(&engine).instantiate_pre(&component)?)?;
        Ok(Self { engine, prepared })
    }

    fn instance(&self) -> Option<(Store<StoreLimits>, HostedPolicyPlugin)> {
        let limits = ResourceBudget {
            memory_bytes: 16 * 1024 * 1024,
            memories: 2,
            instances: 8,
            tables: 8,
            table_elements: 1 << 14,
        };
        let mut store = Store::new(&self.engine, limits.store_limits());
        store.limiter(|limits| limits);
        store.set_fuel(POLICY_FUEL).ok()?;
        let plugin = self.prepared.instantiate(&mut store).ok()?;
        Some((store, plugin))
    }
}

impl HostedPolicy for HostedPolicyComponent {
    fn history_budget(&self, available_tokens: u64, removable_messages: u32) -> Option<u64> {
        let (mut store, plugin) = self.instance()?;
        plugin
            .trogonstack_trogonai_hosted_policy()
            .call_history_budget(&mut store, available_tokens, removable_messages)
            .ok()
            .flatten()
            .filter(|budget| *budget <= available_tokens)
    }

    fn recover_overflow(&self, status: u16, removable_messages: u32) -> RecoveryAdvice {
        if let Some((mut store, plugin)) = self.instance()
            && let Ok(guest::RecoveryAdvice::RetryShorter) = plugin
                .trogonstack_trogonai_hosted_policy()
                .call_recover_overflow(&mut store, status, removable_messages)
        {
            RecoveryAdvice::RetryShorter
        } else {
            RecoveryAdvice::Stop
        }
    }
}

impl bridge::Host for HostedState {
    fn history_budget(&mut self, available_tokens: u64, removable_messages: u32) -> Option<u64> {
        self.policy.as_ref().map_or(Some(available_tokens), |policy| {
            policy.history_budget(available_tokens, removable_messages)
        })
    }

    fn recover_overflow(&mut self, status: u16, removable_messages: u32) -> bridge::RecoveryAdvice {
        match self.policy.as_ref().map_or(RecoveryAdvice::RetryShorter, |policy| {
            policy.recover_overflow(status, removable_messages)
        }) {
            RecoveryAdvice::Stop => bridge::RecoveryAdvice::Stop,
            RecoveryAdvice::RetryShorter => bridge::RecoveryAdvice::RetryShorter,
        }
    }
}
