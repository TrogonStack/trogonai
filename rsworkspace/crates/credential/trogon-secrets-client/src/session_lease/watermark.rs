use trogon_sealing::SeriesId;

/// Live invalidation watermark the holder already applied for a series.
///
/// Checked after a successful reply against the grant's
/// `issuer_invalidation_revision` (ADR#0083 Decision 7). A grant that
/// predates this watermark is refused; the client never caches around it.
pub trait SessionInvalidationWatermark: Send + Sync + 'static {
    /// Return None while disconnected, catching up or outside the watched series.
    fn applied_revision(&self, series: &SeriesId) -> Option<u64>;
}

impl<T> SessionInvalidationWatermark for std::sync::Arc<T>
where
    T: SessionInvalidationWatermark + ?Sized,
{
    fn applied_revision(&self, series: &SeriesId) -> Option<u64> {
        (**self).applied_revision(series)
    }
}
