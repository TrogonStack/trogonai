//! Protobuf conversions for issue form values.
use super::{
    Answer, ArtifactReference, FormElement, FormQuestion, Input, IssueForm, TriageRoutingRule, TriageSettings, Upload,
};
use crate::{board::ChannelPath, issue::IssueError};
use buffa::MessageField;
use forms_v1::__buffa::oneof::form_answer::Answer as AnswerProto;
use forms_v1::__buffa::oneof::form_element::Element as ElementProto;
use forms_v1::__buffa::oneof::form_input::Input as InputProto;
use trogonai_board_coordination_proto::forms::v1 as forms_v1;
use trogonai_board_proto::v1 as board_v1;

pub(crate) fn channel_to_proto(channel: &ChannelPath) -> board_v1::ChannelPath {
    board_v1::ChannelPath {
        value: channel.as_str().to_owned(),
    }
}

pub(crate) fn channel_from_proto(channel: Option<&board_v1::ChannelPath>) -> Result<ChannelPath, IssueError> {
    channel
        .ok_or(IssueError::Invalid("form channel"))?
        .value
        .clone()
        .try_into()
        .map_err(|_| IssueError::Invalid("form channel"))
}

impl From<&IssueForm> for forms_v1::IssueForm {
    fn from(form: &IssueForm) -> Self {
        Self {
            id: form.id.clone(),
            revision: form.revision,
            name: form.name.clone(),
            description: form.description.clone(),
            channel: MessageField::some(channel_to_proto(&form.channel)),
            default_title: form.default_title.clone(),
            body: form.body.clone(),
            labels: form.labels.iter().cloned().collect(),
            assignees: form.assignees.iter().cloned().collect(),
            issue_type: form.issue_type.clone(),
            milestone: form.milestone.clone(),
            elements: form.elements.iter().map(element_to_proto).collect(),
            triage: triage_to_proto(&form.triage).into(),
        }
    }
}

impl TryFrom<&forms_v1::IssueForm> for IssueForm {
    type Error = IssueError;

    fn try_from(form: &forms_v1::IssueForm) -> Result<Self, Self::Error> {
        Ok(Self {
            id: form.id.clone(),
            revision: form.revision,
            name: form.name.clone(),
            description: form.description.clone(),
            channel: channel_from_proto(form.channel.as_option())?,
            default_title: form.default_title.clone(),
            body: form.body.clone(),
            labels: form.labels.iter().cloned().collect(),
            assignees: form.assignees.iter().cloned().collect(),
            issue_type: form.issue_type.clone(),
            milestone: form.milestone.clone(),
            elements: form.elements.iter().map(element_from_proto).collect::<Result<_, _>>()?,
            triage: form
                .triage
                .as_option()
                .map(triage_from_proto)
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

fn triage_to_proto(settings: &TriageSettings) -> forms_v1::TriageSettings {
    forms_v1::TriageSettings {
        enabled: settings.enabled,
        rules: settings
            .rules
            .iter()
            .map(|rule| forms_v1::TriageRoutingRule {
                id: rule.id.clone(),
                label: rule.label.clone(),
                reviewer: rule.reviewer.clone(),
            })
            .collect(),
    }
}

fn triage_from_proto(settings: &forms_v1::TriageSettings) -> Result<TriageSettings, IssueError> {
    Ok(TriageSettings {
        enabled: settings.enabled,
        rules: settings
            .rules
            .iter()
            .map(|rule| TriageRoutingRule {
                id: rule.id.clone(),
                label: rule.label.clone(),
                reviewer: rule.reviewer.clone(),
            })
            .collect(),
    })
}

fn element_to_proto(element: &FormElement) -> forms_v1::FormElement {
    let element = match element {
        FormElement::Instructions(text) => ElementProto::Instructions(text.clone()),
        FormElement::Question(question) => ElementProto::Question(Box::new(forms_v1::FormQuestion {
            id: question.id.clone(),
            label: question.label.clone(),
            description: question.description.clone(),
            required: question.required,
            input: MessageField::some(input_to_proto(&question.input)),
            default_answer: question.default.as_ref().map(answer_to_proto).into(),
        })),
    };
    forms_v1::FormElement { element: Some(element) }
}

fn element_from_proto(element: &forms_v1::FormElement) -> Result<FormElement, IssueError> {
    match element.element.as_ref().ok_or(IssueError::Invalid("form element"))? {
        ElementProto::Instructions(text) => Ok(FormElement::Instructions(text.clone())),
        ElementProto::Question(question) => Ok(FormElement::Question(FormQuestion {
            id: question.id.clone(),
            label: question.label.clone(),
            description: question.description.clone(),
            required: question.required,
            input: input_from_proto(question.input.as_option().ok_or(IssueError::Invalid("form input"))?)?,
            default: question.default_answer.as_option().map(answer_from_proto).transpose()?,
        })),
    }
}

fn input_to_proto(input: &Input) -> forms_v1::FormInput {
    let input = match input {
        Input::Text => InputProto::Text(Box::default()),
        Input::Textarea => InputProto::Textarea(Box::default()),
        Input::Select { options } => InputProto::Select(Box::new(forms_v1::SelectInput {
            options: options.clone(),
        })),
        Input::MultiSelect {
            options,
            required_options,
        } => InputProto::MultiSelect(Box::new(forms_v1::MultiSelectInput {
            options: options.clone(),
            required_options: required_options.iter().cloned().collect(),
        })),
        Input::Artifacts => InputProto::Artifacts(Box::default()),
        Input::Upload => InputProto::Upload(Box::default()),
    };
    forms_v1::FormInput { input: Some(input) }
}

fn input_from_proto(input: &forms_v1::FormInput) -> Result<Input, IssueError> {
    Ok(match input.input.as_ref().ok_or(IssueError::Invalid("form input"))? {
        InputProto::Text(_) => Input::Text,
        InputProto::Textarea(_) => Input::Textarea,
        InputProto::Select(select) => Input::Select {
            options: select.options.clone(),
        },
        InputProto::MultiSelect(select) => Input::MultiSelect {
            options: select.options.clone(),
            required_options: select.required_options.iter().cloned().collect(),
        },
        InputProto::Artifacts(_) => Input::Artifacts,
        InputProto::Upload(_) => Input::Upload,
    })
}

fn answer_to_proto(answer: &Answer) -> forms_v1::FormAnswer {
    let answer = match answer {
        Answer::Text(text) => AnswerProto::Text(text.clone()),
        Answer::Choice(choice) => AnswerProto::Choice(choice.clone()),
        Answer::Choices(values) => AnswerProto::Choices(Box::new(forms_v1::Choices { values: values.clone() })),
        Answer::Artifacts(references) => AnswerProto::Artifacts(Box::new(forms_v1::ArtifactReferences {
            references: references
                .iter()
                .map(|reference| forms_v1::ArtifactReference {
                    issue_id: reference.issue_id.clone(),
                    number: reference.number,
                })
                .collect(),
        })),
        Answer::Uploads(files) => AnswerProto::Uploads(Box::new(forms_v1::Uploads {
            files: files
                .iter()
                .map(|file| forms_v1::Upload {
                    name: file.name.clone(),
                    content: file.content.clone(),
                })
                .collect(),
        })),
    };
    forms_v1::FormAnswer { answer: Some(answer) }
}

fn answer_from_proto(answer: &forms_v1::FormAnswer) -> Result<Answer, IssueError> {
    Ok(
        match answer.answer.as_ref().ok_or(IssueError::Invalid("form answer"))? {
            AnswerProto::Text(text) => Answer::Text(text.clone()),
            AnswerProto::Choice(choice) => Answer::Choice(choice.clone()),
            AnswerProto::Choices(choices) => Answer::Choices(choices.values.clone()),
            AnswerProto::Artifacts(references) => Answer::Artifacts(
                references
                    .references
                    .iter()
                    .map(|reference| ArtifactReference {
                        issue_id: reference.issue_id.clone(),
                        number: reference.number,
                    })
                    .collect(),
            ),
            AnswerProto::Uploads(files) => Answer::Uploads(
                files
                    .files
                    .iter()
                    .map(|file| Upload {
                        name: file.name.clone(),
                        content: file.content.clone(),
                    })
                    .collect(),
            ),
        },
    )
}
