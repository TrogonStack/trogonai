use crate::processor_mode::Mode;

#[derive(Clone, Copy, Default)]
pub(crate) struct Comparator {
    pub value: u64,
    pub control: u32,
}

impl Comparator {
    pub(crate) fn enabled_at(&self, mode: Mode) -> bool {
        let mask = if mode.is_user() { 5 } else { 3 };
        self.control & mask == mask
    }
}
