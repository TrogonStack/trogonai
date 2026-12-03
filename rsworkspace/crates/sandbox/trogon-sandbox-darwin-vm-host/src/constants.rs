pub(crate) const MAX_CONNECTIONS: usize = 32;
pub(crate) const BUFFER_SIZE: usize = 32 * 1024;
pub(crate) const MAX_FRAME: usize = 1514;
pub(crate) const FIRST_CONTROL_PORT: u16 = 49152;
pub(crate) const MAX_RELAY_CONNECTIONS: usize = 8;
pub(crate) const RELAY_CONNECT_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);
pub(crate) const RELAY_IDLE_TIMEOUT: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(60);
