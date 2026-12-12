#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum WaitKind {
    #[default]
    Interrupt,
    Event,
}
