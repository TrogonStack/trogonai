pub(super) const PRIMARY_DEVICE_ATTRIBUTES_PREFIX: &[u8] = b"\x1b[?";

/// The environment variable that names what the terminal can render.
pub(super) const COLORTERM: &str = "truecolor";

/// The terminal trogonai degrades away from truecolor for.
pub(super) const APPLE_TERMINAL: &str = "Apple_Terminal";
