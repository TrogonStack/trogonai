use clap::ValueEnum;

/// Which control plane the worker places workloads through.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, ValueEnum)]
pub enum ControlKind {
    /// A Cosmonic Desktop host, through its local control socket.
    #[default]
    Desktop,
    /// A wasmCloud v2 `wash host`, through its NATS host API.
    Nats,
}
