//! Item kinds and use kinds, and the binding between them (ADR#0119, section 7).

use buffa::EnumValue;
use trogonai_proto::agent_vault::types_v1alpha1 as types;

/// The kind of a vault item. Never changes after the item is reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemKind {
    Login,
    PaymentCard,
    Contact,
    EnvironmentSecret,
}

/// What an agent may do with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UseKind {
    LoginSignIn,
    EnvironmentBind,
    ContactFill,
    CardCharge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KindError {
    #[error("item kind {value} is unspecified or unknown")]
    UnknownItemKind { value: i32 },
    #[error("use kind {value} is unspecified or unknown")]
    UnknownUseKind { value: i32 },
    #[error("card effect {value} is unspecified or unknown")]
    UnknownCardEffect { value: i32 },
}

impl ItemKind {
    /// The one use kind an item of this kind can be granted.
    pub const fn use_kind(self) -> UseKind {
        match self {
            Self::Login => UseKind::LoginSignIn,
            Self::PaymentCard => UseKind::CardCharge,
            Self::Contact => UseKind::ContactFill,
            Self::EnvironmentSecret => UseKind::EnvironmentBind,
        }
    }

    /// Whether items of this kind hold material in the Secret Store.
    pub const fn holds_secret(self) -> bool {
        matches!(self, Self::Login | Self::EnvironmentSecret)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::PaymentCard => "payment_card",
            Self::Contact => "contact",
            Self::EnvironmentSecret => "environment_secret",
        }
    }

    pub const fn to_proto_enum(self) -> types::VaultItemKind {
        match self {
            Self::Login => types::VaultItemKind::VAULT_ITEM_KIND_LOGIN,
            Self::PaymentCard => types::VaultItemKind::VAULT_ITEM_KIND_PAYMENT_CARD,
            Self::Contact => types::VaultItemKind::VAULT_ITEM_KIND_CONTACT,
            Self::EnvironmentSecret => types::VaultItemKind::VAULT_ITEM_KIND_ENVIRONMENT_SECRET,
        }
    }

    pub fn to_proto(self) -> EnumValue<types::VaultItemKind> {
        EnumValue::from(self.to_proto_enum())
    }
}

impl TryFrom<&EnumValue<types::VaultItemKind>> for ItemKind {
    type Error = KindError;

    fn try_from(value: &EnumValue<types::VaultItemKind>) -> Result<Self, Self::Error> {
        let unknown = KindError::UnknownItemKind { value: value.to_i32() };
        Ok(match value.as_known().ok_or(unknown)? {
            types::VaultItemKind::VAULT_ITEM_KIND_LOGIN => Self::Login,
            types::VaultItemKind::VAULT_ITEM_KIND_PAYMENT_CARD => Self::PaymentCard,
            types::VaultItemKind::VAULT_ITEM_KIND_CONTACT => Self::Contact,
            types::VaultItemKind::VAULT_ITEM_KIND_ENVIRONMENT_SECRET => Self::EnvironmentSecret,
            types::VaultItemKind::VAULT_ITEM_KIND_UNSPECIFIED => return Err(unknown),
        })
    }
}

impl UseKind {
    /// The one item kind this use applies to.
    pub const fn item_kind(self) -> ItemKind {
        match self {
            Self::LoginSignIn => ItemKind::Login,
            Self::EnvironmentBind => ItemKind::EnvironmentSecret,
            Self::ContactFill => ItemKind::Contact,
            Self::CardCharge => ItemKind::PaymentCard,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LoginSignIn => "login_sign_in",
            Self::EnvironmentBind => "environment_bind",
            Self::ContactFill => "contact_fill",
            Self::CardCharge => "card_charge",
        }
    }

    pub const fn to_proto_enum(self) -> types::VaultUseKind {
        match self {
            Self::LoginSignIn => types::VaultUseKind::VAULT_USE_KIND_LOGIN_SIGN_IN,
            Self::EnvironmentBind => types::VaultUseKind::VAULT_USE_KIND_ENVIRONMENT_BIND,
            Self::ContactFill => types::VaultUseKind::VAULT_USE_KIND_CONTACT_FILL,
            Self::CardCharge => types::VaultUseKind::VAULT_USE_KIND_CARD_CHARGE,
        }
    }

    pub fn to_proto(self) -> EnumValue<types::VaultUseKind> {
        EnumValue::from(self.to_proto_enum())
    }
}

impl TryFrom<&EnumValue<types::VaultUseKind>> for UseKind {
    type Error = KindError;

    fn try_from(value: &EnumValue<types::VaultUseKind>) -> Result<Self, Self::Error> {
        let unknown = KindError::UnknownUseKind { value: value.to_i32() };
        Ok(match value.as_known().ok_or(unknown)? {
            types::VaultUseKind::VAULT_USE_KIND_LOGIN_SIGN_IN => Self::LoginSignIn,
            types::VaultUseKind::VAULT_USE_KIND_ENVIRONMENT_BIND => Self::EnvironmentBind,
            types::VaultUseKind::VAULT_USE_KIND_CONTACT_FILL => Self::ContactFill,
            types::VaultUseKind::VAULT_USE_KIND_CARD_CHARGE => Self::CardCharge,
            types::VaultUseKind::VAULT_USE_KIND_UNSPECIFIED => return Err(unknown),
        })
    }
}
