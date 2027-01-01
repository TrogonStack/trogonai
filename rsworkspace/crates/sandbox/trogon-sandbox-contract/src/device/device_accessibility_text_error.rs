/// Accessibility text is outside the accepted wire bounds.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum DeviceAccessibilityTextError {
    #[error("accessibility text exceeds {max} bytes")]
    TooLarge { max: usize },
}
