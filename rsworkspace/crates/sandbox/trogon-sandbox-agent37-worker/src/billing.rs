use serde::Deserialize;

/// The workspace wallet as `GET /v1/billing` reports it.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Billing {
    balance_usd: f64,
    #[serde(default)]
    past_due: bool,
}

impl Billing {
    pub fn can_fund_instances(&self) -> bool {
        self.balance_usd > 0.0 && !self.past_due
    }
}
