use std::io::Write;

use trogon_std::env::ReadEnv;

use crate::constants::GUEST_PHASE_DIAGNOSTICS_ENV;

pub(super) enum Phase {
    AsyncEntry,
    BootstrapEnter,
}

impl Phase {
    fn marker(&self) -> &'static [u8] {
        match self {
            Self::AsyncEntry => b"TROGON_SANDBOX_GUEST_PHASE actor_async_entry\n",
            Self::BootstrapEnter => b"TROGON_SANDBOX_GUEST_PHASE actor_bootstrap_enter\n",
        }
    }
}

pub(super) struct BootDiagnostic(bool);

impl BootDiagnostic {
    pub(super) fn from_env(env: &impl ReadEnv) -> Self {
        Self(env.var(GUEST_PHASE_DIAGNOSTICS_ENV).is_ok_and(|value| value == "1"))
    }

    pub(super) fn emit(&self, phase: Phase, sink: &mut impl Write) {
        if self.0 {
            let _ = sink.write_all(phase.marker());
        }
    }
}

#[cfg(test)]
mod tests;
