use std::num::NonZeroUsize;

pub use bytesize::ByteSize;

#[cfg(feature = "rpc-health")]
mod rpc_listener;
#[cfg(feature = "rpc-health")]
pub use rpc_listener::RpcListener;

/// Reserved HTTP and gRPC operational paths from ADR 1008684393.
pub fn is_operational_path(path: &str) -> bool {
    path.starts_with("/-/") || path.starts_with("/grpc.health.v1.Health/")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpBodySizeMax(NonZeroUsize);

impl HttpBodySizeMax {
    pub const fn new(size: ByteSize) -> Option<Self> {
        match NonZeroUsize::new(size.as_u64() as usize) {
            Some(n) => Some(Self(n)),
            None => None,
        }
    }

    pub const fn as_usize(self) -> usize {
        self.0.get()
    }
}

#[cfg(test)]
mod tests;
