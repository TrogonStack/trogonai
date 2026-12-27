use buffa::EnumValue;
use trogonai_proto::project_memberships::v1alpha1;

/// A role a principal holds on one project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectRole {
    Administrator,
    Member,
}

/// A role value no command could have produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown project role {value}")]
pub struct RoleError {
    pub value: i32,
}

impl ProjectRole {
    /// The text the `PROJECT_MEMBERSHIPS` bucket stores as the entry value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Administrator => "administrator",
            Self::Member => "member",
        }
    }

    pub const fn is_administrator(self) -> bool {
        matches!(self, Self::Administrator)
    }

    pub const fn to_proto_enum(self) -> v1alpha1::ProjectRole {
        match self {
            Self::Administrator => v1alpha1::ProjectRole::PROJECT_ROLE_ADMINISTRATOR,
            Self::Member => v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER,
        }
    }

    pub fn to_proto(self) -> EnumValue<v1alpha1::ProjectRole> {
        EnumValue::from(self.to_proto_enum())
    }
}

impl TryFrom<&EnumValue<v1alpha1::ProjectRole>> for ProjectRole {
    type Error = RoleError;

    fn try_from(value: &EnumValue<v1alpha1::ProjectRole>) -> Result<Self, Self::Error> {
        let unknown = RoleError { value: value.to_i32() };
        match value.as_known().ok_or(unknown)? {
            v1alpha1::ProjectRole::PROJECT_ROLE_ADMINISTRATOR => Ok(Self::Administrator),
            v1alpha1::ProjectRole::PROJECT_ROLE_MEMBER => Ok(Self::Member),
            v1alpha1::ProjectRole::PROJECT_ROLE_UNSPECIFIED => Err(unknown),
        }
    }
}
