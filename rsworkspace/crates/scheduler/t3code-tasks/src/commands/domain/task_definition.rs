use buffa::MessageField;
use trogonai_proto::t3code_tasks::v1alpha1;

use super::{
    IdError, LaunchError, LaunchSettings, ProjectId, TaskPrompt, TaskTitle, TextError, ThreadId, Trigger, TriggerError,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DefinitionError {
    #[error("definition is missing")]
    Missing,
    #[error("launch is missing")]
    MissingLaunch,
    #[error(transparent)]
    Id(#[from] IdError),
    #[error(transparent)]
    Text(#[from] TextError),
    #[error(transparent)]
    Trigger(#[from] TriggerError),
    #[error(transparent)]
    Launch(#[from] LaunchError),
}

/// Everything the owner writes about a task.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskDefinition {
    pub title: TaskTitle,
    pub prompt: TaskPrompt,
    pub project_id: ProjectId,
    pub thread_id: Option<ThreadId>,
    pub trigger: Trigger,
    pub launch: LaunchSettings,
}

impl TryFrom<Option<&v1alpha1::TaskDefinition>> for TaskDefinition {
    type Error = DefinitionError;

    fn try_from(value: Option<&v1alpha1::TaskDefinition>) -> Result<Self, Self::Error> {
        let value = value.ok_or(DefinitionError::Missing)?;
        Ok(Self {
            title: TaskTitle::parse(&value.title)?,
            prompt: TaskPrompt::parse(&value.prompt)?,
            project_id: ProjectId::parse(&value.project_id)?,
            thread_id: value.thread_id.as_ref().map(ThreadId::parse).transpose()?,
            trigger: Trigger::try_from(value.trigger.as_option())?,
            launch: LaunchSettings::new(value.launch.as_option().ok_or(DefinitionError::MissingLaunch)?.clone())?,
        })
    }
}

impl From<&TaskDefinition> for v1alpha1::TaskDefinition {
    fn from(value: &TaskDefinition) -> Self {
        Self {
            title: value.title.as_str().to_owned(),
            prompt: value.prompt.as_str().to_owned(),
            project_id: value.project_id.as_str().to_owned(),
            thread_id: value.thread_id.as_ref().map(|id| id.as_str().to_owned()),
            trigger: MessageField::some(v1alpha1::Trigger::from(&value.trigger)),
            launch: MessageField::some(value.launch.to_proto()),
        }
    }
}
