use std::time::Duration;

use super::UartMarker;

pub(super) const INTERVAL: Duration = Duration::from_secs(5);
pub(super) const MAX_RECORDS: u16 = 256;
pub(super) const MAX_JSON_BYTES: usize = 995 + trogon_sandbox_wasm_machine::BootObservation::MAX_V2_JSON_BYTES
    - trogon_sandbox_wasm_machine::BootObservation::MAX_JSON_BYTES;
pub(super) const MARKER_KINDS: [UartMarker; 16] = [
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
