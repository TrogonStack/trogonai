use wasmtime::ResourceLimiter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fuel(u64);

impl Fuel {
    pub fn new(units: u64) -> Self {
        Self(units)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MemoryCap(usize);

impl MemoryCap {
    pub const PAGE_BYTES: usize = 65_536;

    pub fn bytes(bytes: usize) -> Self {
        Self(bytes)
    }

    pub fn pages(pages: usize) -> Self {
        Self(pages * Self::PAGE_BYTES)
    }

    pub fn get(self) -> usize {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchCap(usize);

impl BatchCap {
    pub fn new(entries: usize) -> Option<Self> {
        (entries > 0).then_some(Self(entries))
    }

    pub fn get(self) -> usize {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub fuel: Fuel,
    pub memory: MemoryCap,
    pub batch: BatchCap,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fuel: Fuel::new(1_000_000_000),
            memory: MemoryCap::bytes(64 * 1024 * 1024),
            batch: BatchCap(256),
        }
    }
}

pub(crate) struct Governor {
    cap: MemoryCap,
    denied: Option<usize>,
}

impl Governor {
    pub(crate) fn new(cap: MemoryCap) -> Self {
        Self { cap, denied: None }
    }

    pub(crate) fn denied(&self) -> Option<usize> {
        self.denied
    }
}

impl ResourceLimiter for Governor {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.cap.get() {
            self.denied = Some(desired);
            return Err(wasmtime::Error::msg("memory limit exceeded"));
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(true)
    }
}
