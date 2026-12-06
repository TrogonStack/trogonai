#[derive(Clone, Copy)]
pub(crate) enum Policy {
    Data,
    ReadOnly,
    Code,
}
