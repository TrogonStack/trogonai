use super::CheckStatus;
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Check {
    pub(super) name: &'static str,
    #[serde(flatten)]
    pub(super) status: CheckStatus,
}
