use async_trait::async_trait;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use std::time::Instant;
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat,
};

const LIMIT: usize = 4096;

#[derive(Debug, Clone)]
enum Event {
    Lock(Result<bool, &'static str>),
    Unlock,
    IoError {
        operation: &'static str,
        kind: &'static str,
    },
    Stage(String),
}

#[derive(Clone)]
struct Record {
    nanos: u128,
    thread: std::thread::ThreadId,
    handle: usize,
    event: Event,
}

pub(super) struct Probe {
    pub(super) gate: Option<Arc<AppendGate>>,
    start: Instant,
    records: Mutex<Vec<Record>>,
    next: AtomicUsize,
    dropped: AtomicUsize,
    saturated: AtomicBool,
    recording_errors: AtomicUsize,
    io_errors: AtomicUsize,
    write_errors: AtomicUsize,
    output_errors: AtomicUsize,
    truncated_markers: AtomicUsize,
}

impl Probe {
    pub(super) fn new() -> Self {
        Self {
            gate: None,
            start: Instant::now(),
            records: Mutex::new(Vec::new()),
            next: AtomicUsize::new(1),
            dropped: AtomicUsize::new(0),
            saturated: AtomicBool::new(false),
            recording_errors: AtomicUsize::new(0),
            io_errors: AtomicUsize::new(0),
            write_errors: AtomicUsize::new(0),
            output_errors: AtomicUsize::new(0),
            truncated_markers: AtomicUsize::new(0),
        }
    }
    pub(super) fn with_gate(gate: Arc<AppendGate>) -> Self {
        Self {
            gate: Some(gate),
            ..Self::new()
        }
    }
    fn id(&self) -> usize {
        self.next.fetch_add(1, Ordering::SeqCst)
    }
    fn record(&self, handle: usize, event: Event) {
        let record = Record {
            nanos: self.start.elapsed().as_nanos(),
            thread: std::thread::current().id(),
            handle,
            event,
        };
        let Ok(mut records) = self.records.lock() else {
            self.recording_errors.fetch_add(1, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::SeqCst);
            return;
        };
        if records.len() == LIMIT {
            self.saturated.store(true, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::SeqCst);
            return;
        }
        records.push(record);
    }
    pub(super) fn contentions(&self) -> usize {
        self.records
            .lock()
            .expect("bounded observation log")
            .iter()
            .filter(|record| matches!(record.event, Event::Lock(Ok(false))))
            .count()
    }
    pub(super) fn marker(&self, marker: std::fmt::Arguments<'_>) {
        let marker = marker.to_string();
        if marker.chars().count() > 512 {
            self.truncated_markers.fetch_add(1, Ordering::SeqCst);
        }
        self.record(0, Event::Stage(marker.chars().take(512).collect()));
    }
    fn io<T>(&self, handle: usize, operation: &'static str, write: bool, result: &Result<T, HostFailureError>) {
        if let Err(error) = result {
            self.io_errors.fetch_add(1, Ordering::SeqCst);
            if write {
                self.write_errors.fetch_add(1, Ordering::SeqCst);
            }
            self.record(
                handle,
                Event::IoError {
                    operation,
                    kind: error.name(),
                },
            );
        }
    }
    pub(super) fn dump(&self) -> io::Result<()> {
        let records = self
            .records
            .lock()
            .map_err(|_| {
                self.recording_errors.fetch_add(1, Ordering::SeqCst);
                io::Error::other("private observer record lock poisoned")
            })?
            .clone();
        let mut output = io::stderr().lock();
        let result = (|| {
            for record in records.iter() {
                let event = match &record.event {
                    Event::Lock(value) => format!("try_lock={value:?}"),
                    Event::Unlock => "unlock".to_owned(),
                    Event::IoError { operation, kind } => format!("io={operation}; error={kind}"),
                    Event::Stage(value) => format!("stage={value}"),
                };
                writeln!(
                    output,
                    "HYD_PRIVATE_DIAGNOSTIC ns={}; thread={:?}; handle={}; {event}",
                    record.nanos, record.thread, record.handle
                )?;
            }
            writeln!(
                output,
                "HYD_PRIVATE_DIAGNOSTIC summary records={}; limit={LIMIT}; dropped={}; saturated={}; recording_errors={}; io_errors={}; write_errors={}; output_errors={}; truncated_markers={}",
                records.len(),
                self.dropped.load(Ordering::SeqCst),
                self.saturated.load(Ordering::SeqCst),
                self.recording_errors.load(Ordering::SeqCst),
                self.io_errors.load(Ordering::SeqCst),
                self.write_errors.load(Ordering::SeqCst),
                self.output_errors.load(Ordering::SeqCst),
                self.truncated_markers.load(Ordering::SeqCst)
            )
        })();
        if result.is_err() {
            self.output_errors.fetch_add(1, Ordering::SeqCst);
        }
        result
    }
}

pub(super) fn wrap(inner: Arc<dyn PrivateDirHandle>, probe: Arc<Probe>) -> Arc<dyn PrivateDirHandle> {
    let id = probe.id();
    Arc::new(Directory { inner, probe, id })
}
fn wrap_file(inner: Box<dyn PrivateFileHandle>, probe: Arc<Probe>) -> Box<dyn PrivateFileHandle> {
    let id = probe.id();
    Box::new(File { inner, probe, id })
}
struct Directory {
    inner: Arc<dyn PrivateDirHandle>,
    probe: Arc<Probe>,
    id: usize,
}
struct File {
    inner: Box<dyn PrivateFileHandle>,
    probe: Arc<Probe>,
    id: usize,
}

#[async_trait]
impl PrivateDirHandle for Directory {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        let result = self.inner.stat().await;
        self.probe.io(self.id, "dir_stat", false, &result);
        result
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        let result = self.inner.stat_child(name).await;
        self.probe.io(self.id, "dir_stat_child", false, &result);
        result
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        let result = self.inner.set_permissions(mode).await;
        self.probe.io(self.id, "dir_set_permissions", true, &result);
        result
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        let result = self.inner.sync().await;
        self.probe.io(self.id, "dir_sync", true, &result);
        result
    }
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        let result = self.inner.open_or_create_child_dir(name, mode).await;
        self.probe.io(self.id, "dir_open_or_create_child_dir", true, &result);
        result.map(|opened| match opened {
            Opened::Existing(inner) => Opened::Existing(wrap(inner, self.probe.clone())),
            Opened::Created(inner) => Opened::Created(wrap(inner, self.probe.clone())),
        })
    }
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let result = self.inner.open_or_create_child_file(name, mode).await;
        self.probe.io(self.id, "dir_open_or_create_child_file", true, &result);
        result.map(|opened| match opened {
            Opened::Existing(inner) => Opened::Existing(wrap_file(inner, self.probe.clone())),
            Opened::Created(inner) => Opened::Created(wrap_file(inner, self.probe.clone())),
        })
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        let result = self.inner.children().await;
        self.probe.io(self.id, "dir_children", false, &result);
        result
    }
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        let result = self.inner.open_child_dir(name).await;
        self.probe.io(self.id, "dir_open_child_dir", false, &result);
        result.map(|inner| inner.map(|inner| wrap(inner, self.probe.clone())))
    }
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let result = self.inner.open_child_file(name).await;
        self.probe.io(self.id, "dir_open_child_file", false, &result);
        result.map(|inner| inner.map(|inner| wrap_file(inner, self.probe.clone())))
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let result = self.inner.open_existing_child_file(name).await;
        self.probe.io(self.id, "dir_open_existing_child_file", false, &result);
        result.map(|inner| inner.map(|inner| wrap_file(inner, self.probe.clone())))
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let result = self.inner.open_linked_child_file(name).await;
        self.probe.io(self.id, "dir_open_linked_child_file", false, &result);
        result.map(|inner| inner.map(|inner| wrap_file(inner, self.probe.clone())))
    }
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let result = self.inner.open_existing_linked_child_file(name).await;
        self.probe
            .io(self.id, "dir_open_existing_linked_child_file", false, &result);
        result.map(|inner| inner.map(|inner| wrap_file(inner, self.probe.clone())))
    }
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        let result = self.inner.create_temp_child(base, mode).await;
        self.probe.io(self.id, "dir_create_temp_child", true, &result);
        result.map(|(name, inner)| (name, wrap_file(inner, self.probe.clone())))
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        let result = self.inner.rename_child(from, to).await;
        self.probe.io(self.id, "dir_rename_child", true, &result);
        result
    }
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        let result = self.inner.rename_child_exclusive(from, to).await;
        self.probe.io(self.id, "dir_rename_child_exclusive", true, &result);
        result
    }
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        let into = (into as &dyn std::any::Any)
            .downcast_ref::<Directory>()
            .map_or(into, |wrapped| wrapped.inner.as_ref());
        let result = self.inner.rename_child_into(from, into, to).await;
        self.probe.io(self.id, "dir_rename_child_into", true, &result);
        result
    }
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        let result = self.inner.remove_child(name).await;
        self.probe.io(self.id, "dir_remove_child", true, &result);
        result
    }
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailureError> {
        let result = self.inner.remove_child_tree(name).await;
        self.probe.io(self.id, "dir_remove_child_tree", true, &result);
        result
    }
}

#[async_trait]
impl PrivateFileHandle for File {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        let result = self.inner.stat().await;
        self.probe.io(self.id, "file_stat", false, &result);
        result
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        let result = self.inner.set_permissions(mode).await;
        self.probe.io(self.id, "file_set_permissions", true, &result);
        result
    }
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        let result = self.inner.read_all(limit).await;
        self.probe.io(self.id, "file_read_all", false, &result);
        result
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        let result = self.inner.read_range(offset, len).await;
        self.probe.io(self.id, "file_read_range", false, &result);
        result
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        let result = self.inner.write_all(bytes).await;
        self.probe.io(self.id, "file_write_all", true, &result);
        result
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        let result = self.inner.write_at(offset, bytes).await;
        self.probe.io(self.id, "file_write_at", true, &result);
        result
    }
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        let result = self.inner.set_length(length).await;
        self.probe.io(self.id, "file_set_length", true, &result);
        result
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        let result = self.inner.sync().await;
        self.probe.io(self.id, "file_sync", true, &result);
        result
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        let result = self.inner.try_lock().await;
        let observed = match &result {
            Ok(value) => Ok(*value),
            Err(error) => Err(error.name()),
        };
        self.probe.record(self.id, Event::Lock(observed));
        self.probe.io(self.id, "file_try_lock", false, &result);
        if matches!(result, Ok(true))
            && let Some(gate) = &self.probe.gate
        {
            gate.acquired(&self.probe);
        }
        result
    }
    fn unlock(&self) {
        self.inner.unlock();
        self.probe.record(self.id, Event::Unlock);
    }
}

pub(super) struct AppendGate {
    pub(super) armed: AtomicBool,
    pub(super) entered: AtomicBool,
    pub(super) released: AtomicBool,
    pub(super) timed_out: AtomicBool,
    sender: Mutex<Option<mpsc::Sender<()>>>,
    receiver: Mutex<mpsc::Receiver<()>>,
}
impl AppendGate {
    pub(super) fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            armed: AtomicBool::new(false),
            entered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            sender: Mutex::new(Some(sender)),
            receiver: Mutex::new(receiver),
        }
    }
    fn acquired(&self, probe: &Probe) {
        if !self.armed.swap(false, Ordering::SeqCst) {
            return;
        }
        self.entered.store(true, Ordering::SeqCst);
        probe.marker(format_args!(
            "actual forwarded registration append owns native OS lock before gated release"
        ));
        if self
            .receiver
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .is_err()
        {
            self.timed_out.store(true, Ordering::SeqCst);
        }
        probe.marker(format_args!(
            "registration append gate released; actual native lock result still forwarded unchanged"
        ));
    }
    pub(super) fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        if let Some(sender) = self.sender.lock().unwrap().take() {
            let _ = sender.send(());
        }
    }
}
