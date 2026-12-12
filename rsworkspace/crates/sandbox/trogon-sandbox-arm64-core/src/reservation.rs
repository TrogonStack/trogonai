#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reservation {
    pub address: u64,
    pub bytes: usize,
}

impl Reservation {
    pub fn overlaps(self, address: u64, bytes: usize) -> bool {
        let base = self.address & !63;
        address < base.saturating_add(64) && base < address.saturating_add(bytes as u64)
    }
}
