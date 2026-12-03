use std::io::Write;

use trogon_std::env::ReadEnv;

const ENV: &str = "TROGON_SANDBOX_GUEST_PHASE_DIAGNOSTICS";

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
        Self(env.var(ENV).is_ok_and(|value| value == "1"))
    }

    pub(super) fn emit(&self, phase: Phase, sink: &mut impl Write) {
        if self.0 {
            let _ = sink.write_all(phase.marker());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, io};

    struct Env(Option<&'static str>);
    impl ReadEnv for Env {
        fn var(&self, key: &str) -> Result<String, env::VarError> {
            assert_eq!(key, ENV);
            self.0.map(str::to_owned).ok_or(env::VarError::NotPresent)
        }
    }

    #[test]
    fn exact_opt_in_emits_only_fixed_actor_markers() {
        let diagnostic = BootDiagnostic::from_env(&Env(Some("1")));
        let mut sink = Vec::new();
        diagnostic.emit(Phase::AsyncEntry, &mut sink);
        diagnostic.emit(Phase::BootstrapEnter, &mut sink);
        assert_eq!(
            sink,
            b"TROGON_SANDBOX_GUEST_PHASE actor_async_entry\nTROGON_SANDBOX_GUEST_PHASE actor_bootstrap_enter\n"
        );
    }

    #[test]
    fn missing_and_other_values_are_silent_without_printing_values() {
        for value in [None, Some("0"), Some("true"), Some("1 "), Some("PRIVATE_CANARY")] {
            let diagnostic = BootDiagnostic::from_env(&Env(value));
            let mut sink = Vec::new();
            diagnostic.emit(Phase::AsyncEntry, &mut sink);
            diagnostic.emit(Phase::BootstrapEnter, &mut sink);
            assert!(sink.is_empty());
        }
    }

    #[test]
    fn diagnostic_sink_failure_cannot_fail_actor_initialization() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        BootDiagnostic::from_env(&Env(Some("1"))).emit(Phase::BootstrapEnter, &mut Broken);
    }
}
