#[derive(Default)]
pub(crate) struct Translation {
    pub ttbr: [u64; 2],
    pub tcr: u64,
    pub mair: u64,
    pub par: u64,
}
