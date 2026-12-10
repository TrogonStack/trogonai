use buffa::EnumValue;
use trogonai_proto::files::imports::v1alpha1 as imports;

/// Why the sweeper closes an open attempt (ADR#0108, section 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbandonmentCause {
    /// A started attempt is past its deadline with no recorded result.
    DeadlinePassed,
    /// An attempt that was never started ran out of deliveries.
    DeliveriesExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("abandonment cause {value} is unspecified or unknown")]
pub struct AbandonmentCauseError {
    value: i32,
}

impl AbandonmentCause {
    /// A stable token naming the cause, such as the service uses to derive the
    /// abandonment's command id.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeadlinePassed => "deadline_passed",
            Self::DeliveriesExhausted => "deliveries_exhausted",
        }
    }

    pub fn to_proto(self) -> EnumValue<imports::AbandonmentCause> {
        EnumValue::from(match self {
            Self::DeadlinePassed => imports::AbandonmentCause::ABANDONMENT_CAUSE_DEADLINE_PASSED,
            Self::DeliveriesExhausted => imports::AbandonmentCause::ABANDONMENT_CAUSE_DELIVERIES_EXHAUSTED,
        })
    }
}

impl TryFrom<&EnumValue<imports::AbandonmentCause>> for AbandonmentCause {
    type Error = AbandonmentCauseError;

    fn try_from(value: &EnumValue<imports::AbandonmentCause>) -> Result<Self, Self::Error> {
        match value.as_known() {
            Some(imports::AbandonmentCause::ABANDONMENT_CAUSE_DEADLINE_PASSED) => Ok(Self::DeadlinePassed),
            Some(imports::AbandonmentCause::ABANDONMENT_CAUSE_DELIVERIES_EXHAUSTED) => Ok(Self::DeliveriesExhausted),
            Some(imports::AbandonmentCause::ABANDONMENT_CAUSE_UNSPECIFIED) | None => {
                Err(AbandonmentCauseError { value: value.to_i32() })
            }
        }
    }
}
