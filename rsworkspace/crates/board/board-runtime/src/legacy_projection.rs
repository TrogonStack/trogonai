#[derive(serde::Deserialize)]
pub(crate) struct LegacyProjection<S> {
    pub(crate) cursor: u64,
    pub(crate) state: S,
}
