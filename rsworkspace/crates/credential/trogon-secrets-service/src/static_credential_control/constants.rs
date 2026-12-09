/// Protected Core NATS route for the registered management edge.
///
/// The route has the same tenant/service shape as the protected secrets
/// exchange. The wildcard subscription is only platform trust; the service
/// still requires the registered edge and scoped reply inbox.
pub const STATIC_CREDENTIAL_CONTROL_SUBSCRIPTION: &str = "*.secrets.v1.service.*.StaticCredentialControlService.*";
