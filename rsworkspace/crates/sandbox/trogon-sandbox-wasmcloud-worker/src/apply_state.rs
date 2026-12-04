#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyState {
    #[default]
    NotSent,
    Unconfirmed,
    Confirmed,
}
