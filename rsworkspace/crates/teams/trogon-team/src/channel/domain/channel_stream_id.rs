use super::super::ChannelError;
use super::ChannelScope;

/// Stream key for one multicast channel history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelStreamId {
    scope: ChannelScope,
    key: String,
}

impl ChannelStreamId {
    /// Scope retained in every event, independent of the storage adapter.
    pub fn scope(&self) -> &ChannelScope {
        &self.scope
    }
}

impl TryFrom<ChannelScope> for ChannelStreamId {
    type Error = ChannelError;

    fn try_from(scope: ChannelScope) -> Result<Self, Self::Error> {
        scope.validate()?;
        let key = format!(
            "channel:{}:{}{}:{}{}:{}{}:{}",
            scope.tenant_id.len(),
            scope.tenant_id,
            scope.project_id.len(),
            scope.project_id,
            scope.team_id.len(),
            scope.team_id,
            scope.channel_id.len(),
            scope.channel_id,
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for ChannelStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for ChannelStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}
