use std::time::Duration;

use serde::Serialize;
use trogon_sandbox_wasm_machine::MachineDisposition;

const INTERVAL: Duration = Duration::from_secs(5);
const MAX_RECORDS: u16 = 256;
const MAX_JSON_BYTES: usize = 995 + trogon_sandbox_wasm_machine::BootObservation::MAX_V2_JSON_BYTES
    - trogon_sandbox_wasm_machine::BootObservation::MAX_JSON_BYTES;

#[derive(Clone, Copy, Default, Serialize)]
pub(crate) struct BridgeCounters {
    pub(crate) bootstrap_opened: u64,
    pub(crate) bootstrap_submitted_bytes: u64,
    pub(crate) bootstrap_fully_submitted: u64,
    pub(crate) bootstrap_aborted: u64,
    pub(crate) bootstrap_unavailable: u64,
    pub(crate) reverse_opened: u64,
    pub(crate) local_tcp_accepted: u64,
    pub(crate) guest_to_local_bytes: u64,
    pub(crate) local_to_guest_bytes: u64,
    pub(crate) local_read_closed: u64,
    pub(crate) local_read_errors: u64,
    pub(crate) local_write_closed: u64,
    pub(crate) local_write_errors: u64,
}

struct Marker {
    literal: &'static [u8],
    prefix: u8,
    observed: bool,
}

impl Marker {
    const fn new(literal: &'static [u8]) -> Self {
        Self {
            literal,
            prefix: 0,
            observed: false,
        }
    }

    fn observe(&mut self, byte: u8) {
        if self.observed {
            return;
        }
        while self.prefix > 0 && self.literal[usize::from(self.prefix)] != byte {
            let previous = self.prefix;
            self.prefix -= 1;
            while self.prefix > 0
                && self.literal[..usize::from(self.prefix)]
                    != self.literal[usize::from(previous - self.prefix)..usize::from(previous)]
            {
                self.prefix -= 1;
            }
        }
        if self.literal[usize::from(self.prefix)] == byte {
            self.prefix += 1;
        }
        if usize::from(self.prefix) == self.literal.len() {
            self.observed = true;
            self.prefix = 0;
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum UartMarker {
    KernelBanner,
    BsdRoot,
    RootMount,
    Launchd,
    Panic,
    DyldLibrary,
    DyldSymbol,
    HelperFilesystem,
    HelperNetwork,
    HelperExec,
    HelperEntry,
    FilesystemReady,
    NetworkReady,
    ActorAsyncEntry,
    ActorBootstrapEnter,
}

impl UartMarker {
    const fn bit(self) -> u16 {
        1 << (self as u8)
    }
}

#[derive(Default, Serialize)]
#[serde(transparent)]
struct ObservedMarkers(u16);

const MARKER_KINDS: [UartMarker; 16] = [
    UartMarker::KernelBanner,
    UartMarker::BsdRoot,
    UartMarker::RootMount,
    UartMarker::Launchd,
    UartMarker::Panic,
    UartMarker::Panic,
    UartMarker::DyldLibrary,
    UartMarker::DyldSymbol,
    UartMarker::HelperFilesystem,
    UartMarker::HelperNetwork,
    UartMarker::HelperExec,
    UartMarker::HelperEntry,
    UartMarker::FilesystemReady,
    UartMarker::NetworkReady,
    UartMarker::ActorAsyncEntry,
    UartMarker::ActorBootstrapEnter,
];

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Disposition {
    Runnable,
    Idle,
    Halted,
}

#[derive(Serialize)]
struct Record {
    schema: &'static str,
    sequence: u16,
    elapsed_seconds: u64,
    instruction_count: Option<u64>,
    disposition: Disposition,
    console_bytes: u64,
    observed_uart_marker_bits: ObservedMarkers,
    bridge: BridgeCounters,
    kernel: trogon_sandbox_wasm_machine::BootObservation,
}

pub(crate) struct BootDiagnostic {
    enabled: bool,
    last_record: Option<Duration>,
    records: u16,
    console_bytes: u64,
    markers: [Marker; 16],
}

impl BootDiagnostic {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            last_record: None,
            records: 0,
            console_bytes: 0,
            markers: [
                Marker::new(b"Darwin Kernel Version"),
                Marker::new(b"BSD root:"),
                Marker::new(b"Mounted root"),
                Marker::new(b"launchd"),
                Marker::new(b"panic("),
                Marker::new(b"panic:"),
                Marker::new(b"Library not loaded:"),
                Marker::new(b"Symbol not found:"),
                Marker::new(b"managed guest filesystem setup failed:"),
                Marker::new(b"managed guest network setup failed:"),
                Marker::new(b"managed guest actor exec failed:"),
                Marker::new(b"TROGON_SANDBOX_GUEST_PHASE helper_entry"),
                Marker::new(b"TROGON_SANDBOX_GUEST_PHASE filesystem_ready"),
                Marker::new(b"TROGON_SANDBOX_GUEST_PHASE network_ready"),
                Marker::new(b"TROGON_SANDBOX_GUEST_PHASE actor_async_entry"),
                Marker::new(b"TROGON_SANDBOX_GUEST_PHASE actor_bootstrap_enter"),
            ],
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn observe_console(&mut self, bytes: &[u8]) {
        if !self.enabled {
            return;
        }
        self.console_bytes = self
            .console_bytes
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        for &byte in bytes {
            for marker in &mut self.markers {
                marker.observe(byte);
            }
        }
    }

    pub(crate) fn record_observing(
        &mut self,
        now: Duration,
        instructions: Option<u64>,
        disposition: MachineDisposition,
        counters: BridgeCounters,
        observe: impl FnOnce() -> Result<
            trogon_sandbox_wasm_machine::BootObservation,
            trogon_sandbox_wasm_machine::MachineError,
        >,
    ) -> Result<Option<String>, trogon_sandbox_wasm_machine::MachineError> {
        if !self.due(now) {
            return Ok(None);
        }
        let observation = observe()?;
        Ok(self.encode_record(now, instructions, disposition, counters, observation))
    }

    fn observed_markers(&self) -> ObservedMarkers {
        let mut bits = ObservedMarkers::default();
        for (marker, kind) in self.markers.iter().zip(MARKER_KINDS) {
            if marker.observed {
                bits.0 |= kind.bit();
            }
        }
        bits
    }

    fn due(&self, now: Duration) -> bool {
        self.enabled
            && self.records < MAX_RECORDS
            && self.last_record.is_none_or(|last| now.saturating_sub(last) >= INTERVAL)
    }

    #[cfg(test)]
    fn record(
        &mut self,
        now: Duration,
        instructions: Option<u64>,
        disposition: MachineDisposition,
        counters: BridgeCounters,
    ) -> Option<String> {
        self.encode_record(
            now,
            instructions,
            disposition,
            counters,
            trogon_sandbox_wasm_machine::BootObservation::not_supported(),
        )
    }

    fn encode_record(
        &mut self,
        now: Duration,
        instructions: Option<u64>,
        disposition: MachineDisposition,
        counters: BridgeCounters,
        kernel: trogon_sandbox_wasm_machine::BootObservation,
    ) -> Option<String> {
        if !self.due(now) {
            return None;
        }
        let disposition = match disposition {
            MachineDisposition::Runnable => Disposition::Runnable,
            MachineDisposition::Idle => Disposition::Idle,
            MachineDisposition::Halted { .. } => Disposition::Halted,
        };
        let record = Record {
            schema: "wasm-boot-diagnostic-v4",
            sequence: self.records + 1,
            elapsed_seconds: now.as_secs(),
            instruction_count: instructions,
            disposition,
            console_bytes: self.console_bytes,
            observed_uart_marker_bits: self.observed_markers(),
            bridge: counters,
            kernel,
        };
        let encoded = serde_json::to_string(&record).ok()?;
        if encoded.len() > MAX_JSON_BYTES {
            return None;
        }
        self.records += 1;
        self.last_record = Some(now);
        Some(encoded)
    }
}

#[cfg(test)]
mod tests;
