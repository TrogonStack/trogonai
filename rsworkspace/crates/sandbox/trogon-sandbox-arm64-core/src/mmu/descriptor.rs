#[derive(Clone, Copy, Default)]
pub(super) struct Descriptor {
    offset: usize,
    value: u64,
}

impl Descriptor {
    pub(super) fn new(offset: usize, value: u64) -> Self {
        Self { offset, value }
    }

    pub(super) fn matches(&self, ram: &[u8]) -> bool {
        self.offset
            .checked_add(8)
            .and_then(|end| ram.get(self.offset..end))
            .is_some_and(|bytes| bytes == self.value.to_le_bytes())
    }
}

#[cfg(all(feature = "boot-observation", any(target_arch = "wasm32", test)))]
impl Descriptor {
    pub(super) fn observation_parts(&self) -> (usize, u64) {
        (self.offset, self.value)
    }
}
