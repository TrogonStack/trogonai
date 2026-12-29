pub trait Sealed {
    /// Only a conditional reduction of a stored grant lacks a Ready plan.
    fn ready_configuration_digest(&self) -> Option<[u8; 32]>;
}
