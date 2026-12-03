#[derive(Clone, Copy, Default)]
pub(crate) struct Timer {
    pub compare: u64,
    pub control: u8,
}

impl Timer {
    pub(crate) fn status(&self, counter: u64) -> u64 {
        let expired = self.control & 1 != 0 && counter >= self.compare;
        u64::from(self.control) | (u64::from(expired) << 2)
    }
}
