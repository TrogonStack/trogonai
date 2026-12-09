use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogon_sandbox_wasm_machine::{ExecutionLocation, Machine};

pub(super) const WINDOW: Duration = Duration::from_secs(30);
pub(super) const MAX_WINDOWS: usize = 24;
pub(super) const MAX_TRACKED_PCS: usize = 128;
const TOP_PCS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub(super) enum PcError {
    #[error("PC histogram destination is not a new private regular file")]
    Destination,
    #[error("PC histogram I/O failed")]
    Io(#[from] std::io::Error),
    #[error("PC histogram serialization failed")]
    Serialization(#[from] serde_json::Error),
    #[error("PC histogram already finished")]
    Finished,
}

struct Window {
    start: Duration,
    samples: u64,
    location_errors: u64,
    retired_first: Option<u64>,
    retired_last: Option<u64>,
    counts: BTreeMap<u64, u64>,
    other_samples: u64,
}

impl Window {
    fn new(start: Duration) -> Self {
        Self {
            start,
            samples: 0,
            location_errors: 0,
            retired_first: None,
            retired_last: None,
            counts: BTreeMap::new(),
            other_samples: 0,
        }
    }

    fn record(&mut self, location: &ExecutionLocation) {
        self.samples += 1;
        self.retired_first.get_or_insert(location.instructions);
        self.retired_last = Some(location.instructions);
        if let Some(count) = self.counts.get_mut(&location.program_counter) {
            *count += 1;
        } else if self.counts.len() < MAX_TRACKED_PCS {
            self.counts.insert(location.program_counter, 1);
        } else {
            self.other_samples += 1;
        }
    }

    fn top(&self) -> Vec<PcCount> {
        let mut counts = self
            .counts
            .iter()
            .map(|(pc, count)| (*pc, *count))
            .collect::<Vec<_>>();
        counts.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        counts
            .into_iter()
            .take(TOP_PCS)
            .map(|(pc, count)| PcCount {
                pc: pc.to_string(),
                count,
            })
            .collect()
    }
}

#[derive(Serialize)]
struct PcCount {
    pc: String,
    count: u64,
}

#[derive(Serialize)]
struct WindowRecord {
    schema: &'static str,
    pid: u32,
    window: usize,
    start_ms: u64,
    samples: u64,
    location_errors: u64,
    retired_first: Option<String>,
    retired_last: Option<String>,
    distinct_pcs: usize,
    other_samples: u64,
    top: Vec<PcCount>,
}

#[derive(Serialize)]
struct HistogramRecord {
    schema: &'static str,
    pid: u32,
    window_ms: u64,
    truncated: bool,
    windows: Vec<WindowRecord>,
}

pub(super) struct PcHistogram {
    destination: Option<PathBuf>,
    started: Instant,
    windows: Vec<Window>,
    truncated: bool,
    finished: bool,
}

impl PcHistogram {
    fn disabled() -> Self {
        Self {
            destination: None,
            started: Instant::now(),
            windows: Vec::new(),
            truncated: false,
            finished: false,
        }
    }

    fn open(path: &Path) -> Self {
        Self {
            destination: Some(path.to_owned()),
            started: Instant::now(),
            windows: Vec::new(),
            truncated: false,
            finished: false,
        }
    }

    pub(super) fn from_environment() -> Result<Self, PcError> {
        match SystemEnv.var_os("SANDBOX_COLD_PC_HISTOGRAM_PATH") {
            Some(path) => {
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    return Err(PcError::Destination);
                }
                Ok(Self::open(&path))
            }
            None => Ok(Self::disabled()),
        }
    }

    fn window(&mut self, elapsed: Duration) -> Option<&mut Window> {
        if self.windows.is_empty() {
            self.windows.push(Window::new(elapsed));
        }
        let start = self.windows.last()?.start;
        if elapsed.saturating_sub(start) >= WINDOW {
            if self.windows.len() == MAX_WINDOWS {
                self.truncated = true;
                return None;
            }
            self.windows.push(Window::new(elapsed));
        }
        self.windows.last_mut()
    }

    fn observe_at(
        &mut self,
        elapsed: Duration,
        read: impl FnOnce() -> Result<ExecutionLocation, Box<dyn Error>>,
    ) {
        if self.destination.is_none() || self.finished {
            return;
        }
        let Some(window) = self.window(elapsed) else {
            return;
        };
        match read() {
            Ok(location) => window.record(&location),
            Err(_) => window.location_errors += 1,
        }
    }

    pub(super) fn observe(&mut self, machine: &mut Machine) {
        self.observe_at(self.started.elapsed(), || {
            machine.execution_location().map_err(Into::into)
        });
    }

    fn write_file(path: &Path, bytes: &[u8]) -> Result<(), PcError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
            options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        let mut file: File = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != 0 {
            return Err(PcError::Destination);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.nlink() != 1 || metadata.mode() & 0o777 != 0o600 {
                return Err(PcError::Destination);
            }
        }
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<(), PcError> {
        if self.finished {
            return Err(PcError::Finished);
        }
        self.finished = true;
        let Some(destination) = self.destination.as_deref() else {
            return Ok(());
        };
        let record = HistogramRecord {
            schema: "standalone-cold-pc-histogram-v1",
            pid: std::process::id(),
            window_ms: WINDOW.as_millis() as u64,
            truncated: self.truncated,
            windows: self
                .windows
                .iter()
                .enumerate()
                .map(|(index, window)| WindowRecord {
                    schema: "standalone-cold-pc-window-v1",
                    pid: std::process::id(),
                    window: index,
                    start_ms: window.start.as_millis() as u64,
                    samples: window.samples,
                    location_errors: window.location_errors,
                    retired_first: window.retired_first.map(|value| value.to_string()),
                    retired_last: window.retired_last.map(|value| value.to_string()),
                    distinct_pcs: window.counts.len(),
                    other_samples: window.other_samples,
                    top: window.top(),
                })
                .collect(),
        };
        Self::write_file(destination, &serde_json::to_vec(&record)?)
    }
}

#[cfg(test)]
mod tests;
