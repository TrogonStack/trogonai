/// The subject the connections service calls to read staged metadata.
pub const GET_STAGED_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.GetStagedTokenBundle";

/// The subject the connections service calls to protect promotion.
pub const PROTECT_STAGE_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.ProtectStagePromotion";

/// The subject the connections service calls to promote a staged bundle.
pub const PROMOTE_STAGE_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.PromoteTokenBundle";

/// The subject the connections service calls to close a stage.
pub const CLOSE_STAGE_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.CloseStage";

pub(super) const STAGED_REF_DOMAIN: &[u8] = b"trogonai.secrets.exchange.staged-token-set.v1";

pub(super) const LIVE_REF_DOMAIN: &[u8] = b"trogonai.secrets.exchange.live-token-set.v1";
