use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn record(diagnostic: &mut BootDiagnostic, seconds: u64) -> TestResult<String> {
    Ok(diagnostic
        .record(
            Duration::from_secs(seconds),
            Some(42),
            MachineDisposition::Runnable,
            BridgeCounters::default(),
        )
        .ok_or("enabled bounded record")?)
}

#[test]
fn split_markers_are_classified_without_retaining_sensitive_suffixes() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(true);
    let bytes = b"Darwin Kernel Version secret-canary\nBSD root: root-secret\nMounted root\nlaunchd\npanic(cpu ignored\nLibrary not loaded: TLS_PRIVATE_CANARY\nSymbol not found: symbol-secret\nmanaged guest filesystem setup failed: private-path\nmanaged guest network setup failed: key-canary\nmanaged guest actor exec failed: credential-canary";
    for byte in bytes {
        diagnostic.observe_console(std::slice::from_ref(byte));
    }
    let raw = record(&mut diagnostic, 0)?;
    let json: serde_json::Value = serde_json::from_str(&raw)?;
    assert_eq!(json["observed_uart_marker_bits"], 0x03ff_u16);
    assert_eq!(json["console_bytes"], bytes.len());
    for forbidden in [
        "secret-canary",
        "TLS_PRIVATE_CANARY",
        "private-path",
        "key-canary",
        "credential-canary",
        "symbol-secret",
        "root-secret",
    ] {
        assert!(!raw.contains(forbidden));
    }
    assert!(
        diagnostic
            .markers
            .iter()
            .all(|marker| usize::from(marker.prefix) < marker.literal.len())
    );
    Ok(())
}

#[test]
fn every_split_of_every_literal_is_detected_and_marker_state_is_bounded() -> TestResult {
    let literals = BootDiagnostic::new(true).markers.map(|marker| marker.literal);
    for literal in literals {
        for split in 0..=literal.len() {
            let mut diagnostic = BootDiagnostic::new(true);
            diagnostic.observe_console(b"unrelated UART content");
            diagnostic.observe_console(&literal[..split]);
            diagnostic.observe_console(&literal[split..]);
            assert!(
                diagnostic
                    .markers
                    .iter()
                    .any(|marker| marker.literal == literal && marker.observed)
            );
            assert!(
                diagnostic
                    .markers
                    .iter()
                    .all(|marker| usize::from(marker.prefix) < marker.literal.len())
            );
        }
    }
    assert!(std::mem::size_of::<BootDiagnostic>() < 512);
    Ok(())
}

#[test]
fn overlapping_prefixes_and_arbitrary_console_volume_do_not_expand_state() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(true);
    diagnostic.observe_console(b"DarDarwin Kernel Version");
    for _ in 0..100 {
        diagnostic.observe_console(&[0xff; 4096]);
    }
    let json: serde_json::Value = serde_json::from_str(&record(&mut diagnostic, 0)?)?;
    assert_eq!(json["observed_uart_marker_bits"], 1);
    assert!(
        diagnostic
            .markers
            .iter()
            .all(|marker| usize::from(marker.prefix) < marker.literal.len())
    );
    Ok(())
}

#[test]
fn disabled_diagnostics_neither_classify_nor_emit() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(false);
    assert!(!diagnostic.enabled());
    diagnostic.observe_console(b"Darwin Kernel Version TLS_PRIVATE_CANARY");
    assert_eq!(diagnostic.console_bytes, 0);
    assert!(
        diagnostic
            .markers
            .iter()
            .all(|marker| !marker.observed && marker.prefix == 0)
    );
    assert!(
        diagnostic
            .record(
                Duration::ZERO,
                None,
                MachineDisposition::Idle,
                BridgeCounters::default()
            )
            .is_none()
    );
    Ok(())
}

#[test]
fn records_enforce_interval_total_count_and_fixed_disposition() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(true);
    assert!(diagnostic.enabled());
    let first = record(&mut diagnostic, 0)?;
    assert!(first.contains("\"sequence\":1"));
    assert!(
        diagnostic
            .record(
                Duration::from_secs(4),
                None,
                MachineDisposition::Idle,
                BridgeCounters::default()
            )
            .is_none()
    );
    assert!(
        diagnostic
            .record(
                Duration::ZERO,
                None,
                MachineDisposition::Idle,
                BridgeCounters::default()
            )
            .is_none()
    );
    for sequence in 2_u16..=256 {
        let raw = record(&mut diagnostic, u64::from(sequence - 1) * 5)?;
        let json: serde_json::Value = serde_json::from_str(&raw)?;
        assert_eq!(json["sequence"], sequence);
    }
    assert!(
        diagnostic
            .record(
                Duration::MAX,
                None,
                MachineDisposition::Halted { reason: u64::MAX },
                BridgeCounters::default()
            )
            .is_none()
    );
    let mut halted = BootDiagnostic::new(true);
    let raw = halted
        .record(
            Duration::ZERO,
            None,
            MachineDisposition::Halted { reason: u64::MAX },
            BridgeCounters::default(),
        )
        .ok_or("halt record")?;
    let json: serde_json::Value = serde_json::from_str(&raw)?;
    assert_eq!(json["disposition"], "halted");
    assert!(json.get("reason").is_none());
    Ok(())
}

#[test]
fn largest_fixed_record_including_stderr_prefix_stays_within_v4_bound() -> TestResult {
    let counters = BridgeCounters {
        bootstrap_opened: u64::MAX,
        bootstrap_submitted_bytes: u64::MAX,
        bootstrap_fully_submitted: u64::MAX,
        bootstrap_aborted: u64::MAX,
        bootstrap_unavailable: u64::MAX,
        reverse_opened: u64::MAX,
        local_tcp_accepted: u64::MAX,
        guest_to_local_bytes: u64::MAX,
        local_to_guest_bytes: u64::MAX,
        local_read_closed: u64::MAX,
        local_read_errors: u64::MAX,
        local_write_closed: u64::MAX,
        local_write_errors: u64::MAX,
    };
    let mut diagnostic = BootDiagnostic::new(true);
    diagnostic.console_bytes = u64::MAX;
    diagnostic.records = 255;
    for literal in BootDiagnostic::new(true).markers.map(|marker| marker.literal) {
        diagnostic.observe_console(literal);
    }
    let raw = diagnostic
        .record(Duration::MAX, Some(u64::MAX), MachineDisposition::Runnable, counters)
        .ok_or("maximum record fits")?;
    let framed_bound = MAX_JSON_BYTES + "TROGON_WASM_BOOT_DIAGNOSTIC ".len() + 1;
    assert!(format!("TROGON_WASM_BOOT_DIAGNOSTIC {raw}\n").len() <= framed_bound);
    let emitted: serde_json::Value = serde_json::from_str(&raw)?;
    let kernel_bytes = serde_json::to_string(&emitted["kernel"])?.len();
    let maximum_all_kernel_states =
        raw.len() - kernel_bytes + trogon_sandbox_wasm_machine::BootObservation::MAX_V2_JSON_BYTES;
    assert!(maximum_all_kernel_states <= MAX_JSON_BYTES);
    assert!(maximum_all_kernel_states + "TROGON_WASM_BOOT_DIAGNOSTIC ".len() < framed_bound);
    let json: serde_json::Value = serde_json::from_str(&raw)?;
    assert_eq!(json["bridge"]["bootstrap_submitted_bytes"], u64::MAX);
    assert_eq!(json["observed_uart_marker_bits"], 0x7fff_u16);
    assert_eq!(json.as_object().ok_or("record")?.len(), 9);
    Ok(())
}

#[test]
fn managed_phase_literals_have_distinct_v2_bits_without_retaining_payloads() -> TestResult {
    for (index, token) in [
        "helper_entry",
        "filesystem_ready",
        "network_ready",
        "actor_async_entry",
        "actor_bootstrap_enter",
    ]
    .into_iter()
    .enumerate()
    {
        let literal = format!("TROGON_SANDBOX_GUEST_PHASE {token}");
        for split in 0..=literal.len() {
            let mut diagnostic = BootDiagnostic::new(true);
            diagnostic.observe_console(&literal.as_bytes()[..split]);
            diagnostic.observe_console(&literal.as_bytes()[split..]);
            diagnostic.observe_console(b" private-path TLS_PRIVATE_CANARY session-canary\n");
            let raw = record(&mut diagnostic, 0)?;
            let json: serde_json::Value = serde_json::from_str(&raw)?;
            assert_eq!(json["observed_uart_marker_bits"], 1_u16 << (10 + index));
            assert_eq!(json["schema"], "wasm-boot-diagnostic-v4");
            assert!(json.get("observed_uart_markers").is_none());
            for canary in ["private-path", "TLS_PRIVATE_CANARY", "session-canary"] {
                assert!(!raw.contains(canary));
            }
        }
    }
    Ok(())
}

#[test]
fn legacy_literal_bits_preserve_failure_hints_and_both_panic_forms() -> TestResult {
    for (literal, expected) in [
        ("Darwin Kernel Version", 1_u16 << 0),
        ("BSD root:", 1 << 1),
        ("Mounted root", 1 << 2),
        ("launchd", 1 << 3),
        ("panic(", 1 << 4),
        ("panic:", 1 << 4),
        ("Library not loaded:", 1 << 5),
        ("Symbol not found:", 1 << 6),
        ("managed guest filesystem setup failed:", 1 << 7),
        ("managed guest network setup failed:", 1 << 8),
        ("managed guest actor exec failed:", 1 << 9),
    ] {
        let mut diagnostic = BootDiagnostic::new(true);
        diagnostic.observe_console(literal.as_bytes());
        let json: serde_json::Value = serde_json::from_str(&record(&mut diagnostic, 0)?)?;
        assert_eq!(json["observed_uart_marker_bits"], expected, "{literal}");
    }
    Ok(())
}

#[test]
fn unrelated_or_unprefixed_phase_names_do_not_imply_a_phase() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(true);
    diagnostic.observe_console(b"helper_entry filesystem_ready network_ready actor_async_entry actor_bootstrap_enter\nTROGON_SANDBOX_GUEST_PHASE unknown_phase private-suffix\n");
    let json: serde_json::Value = serde_json::from_str(&record(&mut diagnostic, 0)?)?;
    assert_eq!(json["observed_uart_marker_bits"], 0);
    Ok(())
}

#[test]
fn boot_observation_disabled_and_undue_do_not_call_observer_or_fuel_apis() -> TestResult {
    let observations = std::cell::Cell::new(0);
    let fuel_apis = std::cell::Cell::new(0);
    let sample = || {
        observations.set(observations.get() + 1);
        fuel_apis.set(fuel_apis.get() + 3);
        Ok(trogon_sandbox_wasm_machine::BootObservation::not_supported())
    };
    let mut disabled = BootDiagnostic::new(false);
    assert!(
        disabled
            .record_observing(
                Duration::ZERO,
                None,
                MachineDisposition::Idle,
                BridgeCounters::default(),
                sample
            )?
            .is_none()
    );
    assert_eq!((observations.get(), fuel_apis.get()), (0, 0));
    let mut enabled = BootDiagnostic::new(true);
    assert!(
        enabled
            .record_observing(
                Duration::ZERO,
                None,
                MachineDisposition::Idle,
                BridgeCounters::default(),
                sample
            )?
            .is_some()
    );
    assert_eq!((observations.get(), fuel_apis.get()), (1, 3));
    assert!(
        enabled
            .record_observing(
                Duration::from_secs(4),
                None,
                MachineDisposition::Idle,
                BridgeCounters::default(),
                sample
            )?
            .is_none()
    );
    assert_eq!((observations.get(), fuel_apis.get()), (1, 3));
    Ok(())
}

#[test]
fn boot_observation_total_record_cap_blocks_new_observation_calls() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(true);
    diagnostic.records = MAX_RECORDS;
    let mut calls = 0;
    assert!(
        diagnostic
            .record_observing(
                Duration::MAX,
                None,
                MachineDisposition::Idle,
                BridgeCounters::default(),
                || {
                    calls += 1;
                    Ok(trogon_sandbox_wasm_machine::BootObservation::not_supported())
                }
            )?
            .is_none()
    );
    assert_eq!(calls, 0);
    Ok(())
}

#[test]
fn boot_observation_v3_preserves_markers_and_never_serializes_console_canaries() -> TestResult {
    let mut diagnostic = BootDiagnostic::new(true);
    diagnostic
        .observe_console(b"Mounted root PRIVATE_PATH_CANARY TOKEN_CANARY\nTROGON_SANDBOX_GUEST_PHASE helper_entry");
    let raw = diagnostic
        .record_observing(
            Duration::ZERO,
            Some(1),
            MachineDisposition::Runnable,
            BridgeCounters::default(),
            || Ok(trogon_sandbox_wasm_machine::BootObservation::not_supported()),
        )?
        .ok_or("due")?;
    let json: serde_json::Value = serde_json::from_str(&raw)?;
    assert_eq!(json["schema"], "wasm-boot-diagnostic-v4");
    assert_eq!(json["observed_uart_marker_bits"], (1 << 2) | (1 << 10));
    assert_eq!(json["kernel"]["status"], "missing_export");
    assert!(!raw.contains("PRIVATE_PATH_CANARY") && !raw.contains("TOKEN_CANARY"));
    assert!(raw.len() <= MAX_JSON_BYTES);
    Ok(())
}
