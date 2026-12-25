#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Surface {
    A2aIngress,
    Egress,
    /// The secrets service deciding a credential release.
    SecretsRelease,
    /// The NATS administration backend admitting a scoped inventory read.
    NatsAdministration,
}
