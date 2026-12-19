use std::io::Write;
use std::sync::{Mutex, PoisonError};

use trogon_std::env::{ReadEnv, SystemEnv};

use crate::constants::{GUEST_PHASE_DIAGNOSTICS_ENV, REVERSE_CONTROL_PHASE_EVENTS};

#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum ReverseControlPhase {
    ConnectOpened,
    ReadWaitReturned,
    HandshakeStarted,
    HandshakeCompleted,
    HandshakeTimeout,
    HandshakeFailed,
}

impl ReverseControlPhase {
    const COUNT: usize = Self::HandshakeFailed as usize + 1;

    const fn name(self) -> &'static str {
        match self {
            Self::ConnectOpened => "actor_reverse_control_connect_opened",
            Self::ReadWaitReturned => "actor_reverse_control_read_wait_returned",
            Self::HandshakeStarted => "actor_reverse_control_handshake_started",
            Self::HandshakeCompleted => "actor_reverse_control_handshake_completed",
            Self::HandshakeTimeout => "actor_reverse_control_handshake_timeout",
            Self::HandshakeFailed => "actor_reverse_control_handshake_failed",
        }
    }
}

pub(super) struct ReverseControlPhases {
    enabled: bool,
    counts: Mutex<[u16; ReverseControlPhase::COUNT]>,
}

impl ReverseControlPhases {
    pub(super) fn from_system_env() -> Self {
        Self::from_env(&SystemEnv)
    }

    pub(super) fn from_env(env: &impl ReadEnv) -> Self {
        Self {
            enabled: env.var(GUEST_PHASE_DIAGNOSTICS_ENV).is_ok_and(|value| value == "1"),
            counts: Mutex::new([0; ReverseControlPhase::COUNT]),
        }
    }

    pub(super) fn record(&self, phase: ReverseControlPhase) {
        if self.enabled {
            self.record_to(phase, &mut std::io::stderr().lock());
        }
    }

    pub(super) fn record_to(&self, phase: ReverseControlPhase, sink: &mut impl Write) {
        if !self.enabled {
            return;
        }
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = &mut counts[phase as usize];
        *count = count.saturating_add(1);
        if *count > u16::from(REVERSE_CONTROL_PHASE_EVENTS) {
            return;
        }
        let _ = writeln!(
            sink,
            "TROGON_SANDBOX_GUEST_PHASE {} connect_opened={} read_wait_returned={} handshake_started={} handshake_completed={} handshake_timeout={} handshake_failed={}",
            phase.name(),
            counts[ReverseControlPhase::ConnectOpened as usize],
            counts[ReverseControlPhase::ReadWaitReturned as usize],
            counts[ReverseControlPhase::HandshakeStarted as usize],
            counts[ReverseControlPhase::HandshakeCompleted as usize],
            counts[ReverseControlPhase::HandshakeTimeout as usize],
            counts[ReverseControlPhase::HandshakeFailed as usize],
        );
    }
}
