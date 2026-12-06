use crate::{board_error::BoardError, channel_path::ChannelPath};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ChannelPattern {
    Everywhere,
    Subtree(ChannelPath),
    Exact(ChannelPath),
}

impl TryFrom<String> for ChannelPattern {
    type Error = BoardError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s == "*" {
            Ok(Self::Everywhere)
        } else if let Some(root) = s.strip_suffix('/') {
            Ok(Self::Subtree(root.parse()?))
        } else {
            Ok(Self::Exact(s.try_into()?))
        }
    }
}

impl From<ChannelPattern> for String {
    fn from(pattern: ChannelPattern) -> String {
        match pattern {
            ChannelPattern::Everywhere => "*".into(),
            ChannelPattern::Subtree(path) => format!("{}/", path.as_str()),
            ChannelPattern::Exact(path) => path.into(),
        }
    }
}

impl ChannelPattern {
    pub fn matches(&self, path: &ChannelPath) -> bool {
        self.specificity(path).is_some()
    }

    pub fn covers(&self, target: &Self) -> bool {
        self.rank_at(target).is_some()
    }

    pub fn rank_at(&self, target: &Self) -> Option<(u8, usize)> {
        match target {
            Self::Everywhere if matches!(self, Self::Everywhere) => Some((0, 0)),
            Self::Subtree(path) if !matches!(self, Self::Exact(_)) => self.specificity(path),
            Self::Exact(path) => self.specificity(path),
            _ => None,
        }
    }

    pub(crate) fn specificity(&self, path: &ChannelPath) -> Option<(u8, usize)> {
        match self {
            Self::Everywhere => Some((0, 0)),
            Self::Subtree(root)
                if path == root
                    || path
                        .as_str()
                        .strip_prefix(root.as_str())
                        .is_some_and(|rest| rest.starts_with('/')) =>
            {
                Some((1, root.as_str().len()))
            }
            Self::Exact(exact) if path == exact => Some((2, 0)),
            _ => None,
        }
    }
}
