/// A guest whose linear memories are all capped at the lease's memory budget.
#[derive(Debug, Clone)]
pub struct CappedGuest {
    pub(crate) bytes: Vec<u8>,
    pub(crate) memories_seen: usize,
    pub(crate) memories_capped: usize,
    pub(crate) budget_pages: u64,
}

impl CappedGuest {
    /// The rewritten component bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// How many linear memories the guest has.
    pub fn memories_seen(&self) -> usize {
        self.memories_seen
    }

    /// How many of them had their maximum lowered or added.
    pub fn memories_capped(&self) -> usize {
        self.memories_capped
    }

    /// The cap each memory got, in 64 KiB pages.
    pub fn budget_pages(&self) -> u64 {
        self.budget_pages
    }
}
