use super::{RelationshipEvent, RelationshipEventCase, v1};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Serialize, Deserialize)]
enum RelationshipEventJson {
    TransferDecided(Box<v1::TransferRelationshipDecision>),
    Relocated {
        previous: String,
        current: String,
    },
    RelatedAdded {
        issue: String,
        other: String,
    },
    RelatedRemoved {
        issue: String,
        other: String,
    },
    ChildPlaced {
        child: String,
        parent: String,
        before: Option<String>,
        previous_parent: Option<String>,
    },
    ChildRemoved {
        child: String,
        parent: String,
    },
    DependencyAdded {
        blocked: String,
        blocker: String,
    },
    DependencyRemoved {
        blocked: String,
        blocker: String,
    },
}

#[derive(Debug, thiserror::Error)]
#[error("relationship event is missing its case")]
struct MissingRelationshipEventError;

impl TryFrom<&RelationshipEvent> for RelationshipEventJson {
    type Error = MissingRelationshipEventError;

    fn try_from(value: &RelationshipEvent) -> Result<Self, Self::Error> {
        let event = value.event.as_ref().ok_or(MissingRelationshipEventError)?;
        Ok(match event {
            RelationshipEventCase::TransferDecided(receipt) => Self::TransferDecided(receipt.clone()),
            RelationshipEventCase::Relocated(event) => Self::Relocated {
                previous: event.previous.clone(),
                current: event.current.clone(),
            },
            RelationshipEventCase::RelatedAdded(event) => Self::RelatedAdded {
                issue: event.issue.clone(),
                other: event.other.clone(),
            },
            RelationshipEventCase::RelatedRemoved(event) => Self::RelatedRemoved {
                issue: event.issue.clone(),
                other: event.other.clone(),
            },
            RelationshipEventCase::ChildPlaced(event) => Self::ChildPlaced {
                child: event.child.clone(),
                parent: event.parent_issue_id.clone(),
                before: event.before.clone(),
                previous_parent: event.previous_parent_issue_id.clone(),
            },
            RelationshipEventCase::ChildRemoved(event) => Self::ChildRemoved {
                child: event.child.clone(),
                parent: event.parent_issue_id.clone(),
            },
            RelationshipEventCase::DependencyAdded(event) => Self::DependencyAdded {
                blocked: event.blocked.clone(),
                blocker: event.blocker.clone(),
            },
            RelationshipEventCase::DependencyRemoved(event) => Self::DependencyRemoved {
                blocked: event.blocked.clone(),
                blocker: event.blocker.clone(),
            },
        })
    }
}

impl From<RelationshipEventJson> for RelationshipEvent {
    fn from(value: RelationshipEventJson) -> Self {
        let event = match value {
            RelationshipEventJson::TransferDecided(receipt) => RelationshipEventCase::TransferDecided(receipt),
            RelationshipEventJson::Relocated { previous, current } => {
                RelationshipEventCase::Relocated(Box::new(v1::Relocated { previous, current }))
            }
            RelationshipEventJson::RelatedAdded { issue, other } => {
                RelationshipEventCase::RelatedAdded(Box::new(v1::RelatedAdded { issue, other }))
            }
            RelationshipEventJson::RelatedRemoved { issue, other } => {
                RelationshipEventCase::RelatedRemoved(Box::new(v1::RelatedRemoved { issue, other }))
            }
            RelationshipEventJson::ChildPlaced {
                child,
                parent,
                before,
                previous_parent,
            } => RelationshipEventCase::ChildPlaced(Box::new(v1::ChildPlaced {
                child,
                parent_issue_id: parent,
                before,
                previous_parent_issue_id: previous_parent,
            })),
            RelationshipEventJson::ChildRemoved { child, parent } => {
                RelationshipEventCase::ChildRemoved(Box::new(v1::ChildRemoved {
                    child,
                    parent_issue_id: parent,
                }))
            }
            RelationshipEventJson::DependencyAdded { blocked, blocker } => {
                RelationshipEventCase::DependencyAdded(Box::new(v1::DependencyAdded { blocked, blocker }))
            }
            RelationshipEventJson::DependencyRemoved { blocked, blocker } => {
                RelationshipEventCase::DependencyRemoved(Box::new(v1::DependencyRemoved { blocked, blocker }))
            }
        };
        Self { event: Some(event) }
    }
}

pub fn serialize<S>(event: &RelationshipEvent, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    RelationshipEventJson::try_from(event)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

pub fn deserialize<'de, D>(deserializer: D) -> Result<RelationshipEvent, D::Error>
where
    D: Deserializer<'de>,
{
    RelationshipEventJson::deserialize(deserializer).map(Into::into)
}

#[cfg(test)]
mod tests;
