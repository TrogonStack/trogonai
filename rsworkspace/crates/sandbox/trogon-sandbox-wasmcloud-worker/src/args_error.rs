/// A flag combination the worker refuses to start with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    #[error("--host-id, --host-group and --host-nats-url only apply to --control nats")]
    NatsFlagsWithDesktop,
    #[error("--desktop-socket only applies to --control desktop")]
    DesktopSocketWithNats,
    #[error("--control nats needs --host-id or --host-group")]
    NoHostSelection,
    #[error("--host-freshness-secs must be at least 1")]
    ZeroFreshness,
    #[error("--host-group requires an explicit shared --ingress-url")]
    SharedIngressRequired,
}
