use std::env;
use std::io::{self, Write};

use trogon_std::env::{InMemoryEnv, ReadEnv};

use super::phase::{ReverseControlPhase, ReverseControlPhases};
use crate::constants::{GUEST_PHASE_DIAGNOSTICS_ENV, REVERSE_CONTROL_PHASE_EVENTS};

struct Env(Option<&'static str>);

impl ReadEnv for Env {
    fn var(&self, key: &str) -> Result<String, env::VarError> {
        assert_eq!(key, GUEST_PHASE_DIAGNOSTICS_ENV);
        self.0.map(str::to_owned).ok_or(env::VarError::NotPresent)
    }
}

struct Broken;

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

fn enabled() -> ReverseControlPhases {
    ReverseControlPhases::from_env(&Env(Some("1")))
}

fn lines(sink: &[u8]) -> Vec<&str> {
    std::str::from_utf8(sink)
        .unwrap_or("")
        .lines()
        .filter(|line| !line.is_empty())
        .collect()
}

#[test]
fn exact_opt_in_emits_only_phase_names_and_counters() {
    let phases = enabled();
    let mut sink = Vec::new();
    phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
    phases.record_to(ReverseControlPhase::ReadWaitReturned, &mut sink);
    phases.record_to(ReverseControlPhase::HandshakeStarted, &mut sink);
    phases.record_to(ReverseControlPhase::HandshakeCompleted, &mut sink);
    phases.record_to(ReverseControlPhase::HandshakeTimeout, &mut sink);
    phases.record_to(ReverseControlPhase::HandshakeFailed, &mut sink);
    assert_eq!(
        lines(&sink),
        [
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_connect_opened connect_opened=1 read_wait_returned=0 handshake_started=0 handshake_completed=0 handshake_timeout=0 handshake_failed=0",
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_read_wait_returned connect_opened=1 read_wait_returned=1 handshake_started=0 handshake_completed=0 handshake_timeout=0 handshake_failed=0",
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_handshake_started connect_opened=1 read_wait_returned=1 handshake_started=1 handshake_completed=0 handshake_timeout=0 handshake_failed=0",
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_handshake_completed connect_opened=1 read_wait_returned=1 handshake_started=1 handshake_completed=1 handshake_timeout=0 handshake_failed=0",
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_handshake_timeout connect_opened=1 read_wait_returned=1 handshake_started=1 handshake_completed=1 handshake_timeout=1 handshake_failed=0",
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_handshake_failed connect_opened=1 read_wait_returned=1 handshake_started=1 handshake_completed=1 handshake_timeout=1 handshake_failed=1",
        ]
    );
}

#[test]
fn missing_and_other_values_are_silent_without_printing_values() {
    for value in [None, Some("0"), Some("true"), Some("1 "), Some("PRIVATE_CANARY")] {
        let phases = ReverseControlPhases::from_env(&Env(value));
        let mut sink = Vec::new();
        phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
        phases.record_to(ReverseControlPhase::ReadWaitReturned, &mut sink);
        phases.record_to(ReverseControlPhase::HandshakeStarted, &mut sink);
        phases.record_to(ReverseControlPhase::HandshakeCompleted, &mut sink);
        phases.record_to(ReverseControlPhase::HandshakeTimeout, &mut sink);
        phases.record_to(ReverseControlPhase::HandshakeFailed, &mut sink);
        assert!(sink.is_empty());
        assert!(!String::from_utf8_lossy(&sink).contains("PRIVATE_CANARY"));
    }
}

#[test]
fn in_memory_opt_in_matches_the_guest_phase_environment_name() {
    let env = InMemoryEnv::new();
    env.set(GUEST_PHASE_DIAGNOSTICS_ENV, "1");
    let phases = ReverseControlPhases::from_env(&env);
    let mut sink = Vec::new();
    phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
    assert_eq!(
        lines(&sink),
        [
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_connect_opened connect_opened=1 read_wait_returned=0 handshake_started=0 handshake_completed=0 handshake_timeout=0 handshake_failed=0"
        ]
    );
}

#[test]
fn phase_events_stay_bounded_per_named_stage() {
    let phases = enabled();
    let mut sink = Vec::new();
    for _ in 0..(REVERSE_CONTROL_PHASE_EVENTS + 3) {
        phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
        phases.record_to(ReverseControlPhase::ReadWaitReturned, &mut sink);
    }
    phases.record_to(ReverseControlPhase::HandshakeTimeout, &mut sink);
    let recorded = lines(&sink);
    assert_eq!(
        recorded
            .iter()
            .filter(|line| line.contains("actor_reverse_control_connect_opened"))
            .count(),
        usize::from(REVERSE_CONTROL_PHASE_EVENTS)
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|line| line.contains("actor_reverse_control_read_wait_returned"))
            .count(),
        usize::from(REVERSE_CONTROL_PHASE_EVENTS)
    );
    assert_eq!(
        recorded.last().copied(),
        Some(
            "TROGON_SANDBOX_GUEST_PHASE actor_reverse_control_handshake_timeout connect_opened=11 read_wait_returned=11 handshake_started=0 handshake_completed=0 handshake_timeout=1 handshake_failed=0"
        )
    );
}

#[test]
fn counters_saturate_instead_of_wrapping() {
    let phases = enabled();
    let mut sink = Vec::new();
    for _ in 0..u16::MAX {
        phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
    }
    phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
    let recorded = lines(&sink);
    assert_eq!(recorded.len(), usize::from(REVERSE_CONTROL_PHASE_EVENTS));
    assert!(recorded[0].contains("connect_opened=1"));
    assert!(recorded[usize::from(REVERSE_CONTROL_PHASE_EVENTS) - 1].contains("connect_opened=8"));
}

#[test]
fn diagnostic_sink_failure_cannot_fail_reverse_control_startup() {
    enabled().record_to(ReverseControlPhase::HandshakeTimeout, &mut Broken);
}

#[test]
fn recorded_lines_never_include_peer_or_identity_material() {
    let phases = enabled();
    let mut sink = Vec::new();
    phases.record_to(ReverseControlPhase::ConnectOpened, &mut sink);
    phases.record_to(ReverseControlPhase::ReadWaitReturned, &mut sink);
    phases.record_to(ReverseControlPhase::HandshakeCompleted, &mut sink);
    let text = String::from_utf8(sink).unwrap_or_default();
    for forbidden in [
        "BEGIN CERTIFICATE",
        "PRIVATE KEY",
        "Bearer ",
        "lease_id",
        "ClientHello",
        "127.0.0.1",
    ] {
        assert!(!text.contains(forbidden), "{forbidden}");
    }
}
