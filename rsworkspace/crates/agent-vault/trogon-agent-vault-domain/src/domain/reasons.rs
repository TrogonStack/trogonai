//! Failure and rejection reasons. Each is a closed set; a reason that does not
//! belong to the operation that carries it is refused.

use buffa::EnumValue;
use trogonai_proto::agent_vault::types_v1alpha1 as types;

use super::UseKind;

macro_rules! proto_reason {
    (
        $(#[$meta:meta])*
        $name:ident, $proto:ident, $err:ident, $label:literal,
        { $($variant:ident => $proto_variant:ident),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $($variant),+
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
        #[error("{} {value} is unspecified or unknown", $label)]
        pub struct $err {
            pub value: i32,
        }

        impl $name {
            pub const fn to_proto_enum(self) -> types::$proto {
                match self {
                    $(Self::$variant => types::$proto::$proto_variant),+
                }
            }

            pub fn to_proto(self) -> EnumValue<types::$proto> {
                EnumValue::from(self.to_proto_enum())
            }
        }

        impl TryFrom<&EnumValue<types::$proto>> for $name {
            type Error = $err;

            fn try_from(value: &EnumValue<types::$proto>) -> Result<Self, Self::Error> {
                let unknown = $err { value: value.to_i32() };
                match value.as_known().ok_or(unknown)? {
                    $(types::$proto::$proto_variant => Ok(Self::$variant),)+
                    _ => Err(unknown),
                }
            }
        }
    };
}

proto_reason!(
    /// Why an item's write was abandoned. After this the item can only be destroyed.
    WriteAbortReason, ItemWriteAbortReason, WriteAbortReasonError, "write abort reason",
    {
        SecretStoreUnavailable => ITEM_WRITE_ABORT_REASON_SECRET_STORE_UNAVAILABLE,
        SecretStoreRejected => ITEM_WRITE_ABORT_REASON_SECRET_STORE_REJECTED,
        CardRejected => ITEM_WRITE_ABORT_REASON_CARD_REJECTED,
        CardProcessorUnavailable => ITEM_WRITE_ABORT_REASON_CARD_PROCESSOR_UNAVAILABLE,
    }
);

proto_reason!(
    /// Why the payment processor refused a tokenized card.
    CardRejectionReason, PaymentCardRejectionReason, CardRejectionReasonError, "card rejection reason",
    {
        Declined => PAYMENT_CARD_REJECTION_REASON_DECLINED,
        Inactive => PAYMENT_CARD_REJECTION_REASON_INACTIVE,
        Expired => PAYMENT_CARD_REJECTION_REASON_EXPIRED,
        UnsupportedCard => PAYMENT_CARD_REJECTION_REASON_UNSUPPORTED_CARD,
    }
);

proto_reason!(
    /// Why a card replacement ended without switching the card in use. The old
    /// card stays active after any of them.
    ReplacementFailureReason, PaymentCardReplacementFailureReason, ReplacementFailureReasonError,
    "replacement failure reason",
    {
        CaptureRefused => PAYMENT_CARD_REPLACEMENT_FAILURE_REASON_CAPTURE_REFUSED,
        CardDeclined => PAYMENT_CARD_REPLACEMENT_FAILURE_REASON_CARD_DECLINED,
        CardInactive => PAYMENT_CARD_REPLACEMENT_FAILURE_REASON_CARD_INACTIVE,
        CardExpired => PAYMENT_CARD_REPLACEMENT_FAILURE_REASON_CARD_EXPIRED,
        CardUnsupported => PAYMENT_CARD_REPLACEMENT_FAILURE_REASON_CARD_UNSUPPORTED,
    }
);

proto_reason!(
    /// Why a use attempt failed.
    UseFailureReason, VaultUseFailureReason, UseFailureReasonError, "use failure reason",
    {
        ItemUnavailable => VAULT_USE_FAILURE_REASON_ITEM_UNAVAILABLE,
        GrantRevoked => VAULT_USE_FAILURE_REASON_GRANT_REVOKED,
        CredentialsRejected => VAULT_USE_FAILURE_REASON_CREDENTIALS_REJECTED,
        SiteUnreachable => VAULT_USE_FAILURE_REASON_SITE_UNREACHABLE,
        FillIncomplete => VAULT_USE_FAILURE_REASON_FILL_INCOMPLETE,
        LeaseUnavailable => VAULT_USE_FAILURE_REASON_LEASE_UNAVAILABLE,
        CardDeclined => VAULT_USE_FAILURE_REASON_CARD_DECLINED,
        ProcessorUnavailable => VAULT_USE_FAILURE_REASON_PROCESSOR_UNAVAILABLE,
        SecretUnavailable => VAULT_USE_FAILURE_REASON_SECRET_UNAVAILABLE,
    }
);

impl UseFailureReason {
    /// Whether a processor of `use_kind` may record this reason.
    /// `ItemUnavailable` and `GrantRevoked` apply to every kind: they are what a
    /// processor records when its re-check at use time finds the item or the
    /// grant changed (ADR#0119, section 5).
    pub const fn applies_to(self, use_kind: UseKind) -> bool {
        match self {
            Self::ItemUnavailable | Self::GrantRevoked => true,
            Self::CredentialsRejected => matches!(use_kind, UseKind::LoginSignIn),
            Self::SiteUnreachable | Self::FillIncomplete => {
                matches!(use_kind, UseKind::LoginSignIn | UseKind::ContactFill)
            }
            Self::LeaseUnavailable => matches!(use_kind, UseKind::EnvironmentBind),
            Self::CardDeclined | Self::ProcessorUnavailable => matches!(use_kind, UseKind::CardCharge),
            Self::SecretUnavailable => matches!(use_kind, UseKind::LoginSignIn | UseKind::EnvironmentBind),
        }
    }
}

/// Why the Secret Store did not keep a secret. The two reasons a secret write
/// can be abandoned for; card reasons cannot be sent through a secret write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretWriteFailure {
    Unavailable,
    Rejected,
}

impl SecretWriteFailure {
    pub const fn abort_reason(self) -> WriteAbortReason {
        match self {
            Self::Unavailable => WriteAbortReason::SecretStoreUnavailable,
            Self::Rejected => WriteAbortReason::SecretStoreRejected,
        }
    }
}

impl WriteAbortReason {
    /// The stable snake_case name read models show.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SecretStoreUnavailable => "secret_store_unavailable",
            Self::SecretStoreRejected => "secret_store_rejected",
            Self::CardRejected => "card_rejected",
            Self::CardProcessorUnavailable => "card_processor_unavailable",
        }
    }
}

impl CardRejectionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Declined => "declined",
            Self::Inactive => "inactive",
            Self::Expired => "expired",
            Self::UnsupportedCard => "unsupported_card",
        }
    }
}

impl UseFailureReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ItemUnavailable => "item_unavailable",
            Self::GrantRevoked => "grant_revoked",
            Self::CredentialsRejected => "credentials_rejected",
            Self::SiteUnreachable => "site_unreachable",
            Self::FillIncomplete => "fill_incomplete",
            Self::LeaseUnavailable => "lease_unavailable",
            Self::CardDeclined => "card_declined",
            Self::ProcessorUnavailable => "processor_unavailable",
            Self::SecretUnavailable => "secret_unavailable",
        }
    }
}

impl ReplacementFailureReason {
    /// The stable snake_case name read models show.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CaptureRefused => "capture_refused",
            Self::CardDeclined => "card_declined",
            Self::CardInactive => "card_inactive",
            Self::CardExpired => "card_expired",
            Self::CardUnsupported => "card_unsupported",
        }
    }
}

impl From<CardRejectionReason> for ReplacementFailureReason {
    fn from(reason: CardRejectionReason) -> Self {
        match reason {
            CardRejectionReason::Declined => Self::CardDeclined,
            CardRejectionReason::Inactive => Self::CardInactive,
            CardRejectionReason::Expired => Self::CardExpired,
            CardRejectionReason::UnsupportedCard => Self::CardUnsupported,
        }
    }
}
