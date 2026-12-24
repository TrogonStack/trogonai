use std::ffi::OsString;
use std::io::Write;
use std::process::Command;

use crate::constants::ACTOR_ENV;

pub(super) enum Phase {
    HelperEntry,
    FilesystemReady,
    NetworkReady,
}

impl Phase {
    fn marker(&self) -> &'static [u8] {
        match self {
            Self::HelperEntry => b"TROGON_SANDBOX_GUEST_PHASE helper_entry\n",
            Self::FilesystemReady => b"TROGON_SANDBOX_GUEST_PHASE filesystem_ready\n",
            Self::NetworkReady => b"TROGON_SANDBOX_GUEST_PHASE network_ready\n",
        }
    }
}

pub(super) struct BootDiagnostic(bool);

impl BootDiagnostic {
    pub(super) fn from_arguments(args: &[OsString]) -> Option<Self> {
        let required = ["--managed-wasm-guest", "--interface", "en0"];
        if args == required {
            Some(Self(false))
        } else if args.len() == 4 && args[..3] == required && args[3] == "--boot-diagnostics" {
            Some(Self(true))
        } else {
            None
        }
    }

    pub(super) fn emit(&self, phase: Phase, sink: &mut impl Write) {
        if self.0 {
            let _ = sink.write_all(phase.marker());
        }
    }

    pub(super) fn configure_actor(&self, command: &mut Command) {
        command.env(ACTOR_ENV, if self.0 { "1" } else { "0" });
    }
}

#[cfg(test)]
mod tests;
