use super::{Gateway, RpcResult, api, invalid, issue_out, service_error};
use api::issue_form_answer::Value as V;
use api::{issue_form_element::Element as E, issue_form_question::Input as I};
use board_domain::board::Permission;
use board_domain::issue_form as d;
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

fn answer(input: api::IssueFormAnswer) -> RpcResult<d::Answer> {
    Ok(
        match input.value.ok_or_else(|| invalid("form answer is missing its value"))? {
            V::Text(v) => d::Answer::Text(v),
            V::Choice(v) => d::Answer::Choice(v),
            V::Choices(v) => d::Answer::Choices(v.values),
            V::Uploads(v) => d::Answer::Uploads(
                v.values
                    .into_iter()
                    .map(|file| d::Upload {
                        name: file.name,
                        content: file.content,
                    })
                    .collect(),
            ),
            V::Artifacts(v) => d::Answer::Artifacts(
                v.values
                    .into_iter()
                    .map(|r| d::ArtifactReference {
                        issue_id: r.issue_id,
                        number: r.number,
                    })
                    .collect(),
            ),
        },
    )
}
fn answer_out(input: d::Answer) -> api::IssueFormAnswer {
    let value = match input {
        d::Answer::Text(v) => V::Text(v),
        d::Answer::Choice(v) => V::Choice(v),
        d::Answer::Choices(values) => V::Choices(Box::new(api::IssueFormChoices {
            values,
            ..Default::default()
        })),
        d::Answer::Uploads(values) => V::Uploads(Box::new(api::IssueFormUploads {
            values: values.into_iter().map(upload_out).collect(),
            ..Default::default()
        })),
        d::Answer::Artifacts(values) => V::Artifacts(Box::new(api::IssueFormArtifactRefs {
            values: values
                .into_iter()
                .map(|r| api::IssueFormArtifactRef {
                    issue_id: r.issue_id,
                    number: r.number,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        })),
    };
    api::IssueFormAnswer {
        value: Some(value),
        ..Default::default()
    }
}

fn upload_out(file: d::Upload) -> api::IssueFormUpload {
    api::IssueFormUpload {
        name: file.name,
        content: file.content,
        ..Default::default()
    }
}

fn element(input: api::IssueFormElement) -> RpcResult<d::FormElement> {
    Ok(match input.element.ok_or_else(|| invalid("form element is missing"))? {
        E::Instructions(text) => d::FormElement::Instructions(text),
        E::Question(q) => {
            let input = match q.input.ok_or_else(|| invalid("form question input is missing"))? {
                I::Text(_) => d::Input::Text,
                I::Textarea(_) => d::Input::Textarea,
                I::Upload(_) => d::Input::Upload,
                I::Artifacts(_) => d::Input::Artifacts,
                I::Select(v) => d::Input::Select { options: v.values },
                I::MultiSelect(v) => d::Input::MultiSelect {
                    options: v.options,
                    required_options: v.required_options.into_iter().collect(),
                },
            };
            d::FormElement::Question(d::FormQuestion {
                id: q.id,
                label: q.label,
                description: q.description,
                required: q.required,
                input,
                default: q.default_answer.into_option().map(answer).transpose()?,
            })
        }
    })
}
fn element_out(input: d::FormElement) -> api::IssueFormElement {
    let element = match input {
        d::FormElement::Instructions(text) => E::Instructions(text),
        d::FormElement::Question(q) => {
            let input = match q.input {
                d::Input::Text => I::Text(Default::default()),
                d::Input::Textarea => I::Textarea(Default::default()),
                d::Input::Upload => I::Upload(Default::default()),
                d::Input::Artifacts => I::Artifacts(Default::default()),
                d::Input::Select { options } => I::Select(Box::new(api::IssueFormChoices {
                    values: options,
                    ..Default::default()
                })),
                d::Input::MultiSelect {
                    options,
                    required_options,
                } => I::MultiSelect(Box::new(api::IssueFormMultiSelect {
                    options,
                    required_options: required_options.into_iter().collect(),
                    ..Default::default()
                })),
            };
            E::Question(Box::new(api::IssueFormQuestion {
                id: q.id,
                label: q.label,
                description: q.description,
                required: q.required,
                input: Some(input),
                default_answer: q.default.map(answer_out).into(),
                ..Default::default()
            }))
        }
    };
    api::IssueFormElement {
        element: Some(element),
        ..Default::default()
    }
}
fn form_in(id: String, expected: u64, form: api::IssueFormDefinition) -> RpcResult<d::IssueForm> {
    if (!form.id.is_empty() && form.id != id) || (form.revision != 0 && form.revision != expected) {
        return Err(invalid("form ID or revision differs from request"));
    }
    Ok(d::IssueForm {
        id,
        revision: expected,
        name: form.name,
        description: form.description,
        channel: form.channel.parse().map_err(invalid)?,
        default_title: form.default_title,
        body: form.body,
        labels: form.labels.into_iter().collect(),
        assignees: form.assignees.into_iter().collect(),
        issue_type: form.issue_type,
        milestone: form.milestone,
        elements: form.elements.into_iter().map(element).collect::<RpcResult<_>>()?,
        triage: form
            .triage
            .into_option()
            .map(|triage| d::TriageSettings {
                enabled: triage.enabled,
                rules: triage
                    .rules
                    .into_iter()
                    .map(|rule| d::TriageRoutingRule {
                        id: rule.id,
                        label: rule.label,
                        reviewer: rule.reviewer,
                    })
                    .collect(),
            })
            .unwrap_or_default(),
    })
}
fn form_out(form: d::IssueForm) -> api::IssueFormDefinition {
    api::IssueFormDefinition {
        id: form.id,
        revision: form.revision,
        name: form.name,
        description: form.description,
        channel: form.channel.into(),
        default_title: form.default_title,
        body: form.body,
        labels: form.labels.into_iter().collect(),
        assignees: form.assignees.into_iter().collect(),
        issue_type: form.issue_type,
        milestone: form.milestone,
        elements: form.elements.into_iter().map(element_out).collect(),
        triage: api::IssueFormTriage {
            enabled: form.triage.enabled,
            rules: form
                .triage
                .rules
                .into_iter()
                .map(|rule| api::IssueFormTriageRule {
                    id: rule.id,
                    label: rule.label,
                    reviewer: rule.reviewer,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}
impl Gateway {
    pub(in crate::rpc) async fn handle_get_issue_attachment(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueAttachmentRequest>,
    ) -> ServiceResult<api::IssueFormUpload> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let file = Box::pin(
            self.store
                .get_issue_attachment(&p.board_id, &who, &p.issue_id, p.number),
        )
        .await
        .map_err(service_error)?;
        Response::ok(upload_out(file))
    }
    pub(in crate::rpc) async fn handle_list_issue_forms(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueFormsRequest>,
    ) -> ServiceResult<api::IssueForms> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let forms = self
            .store
            .list_issue_forms(&p.board_id, &who)
            .await
            .map_err(service_error)?
            .into_iter()
            .map(form_out)
            .collect();
        Response::ok(api::IssueForms {
            forms,
            ..Default::default()
        })
    }
    pub(in crate::rpc) async fn handle_get_issue_form(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueFormRequest>,
    ) -> ServiceResult<api::IssueFormDefinition> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        Response::ok(form_out(
            self.store
                .get_issue_form(&p.board_id, &who, &p.id)
                .await
                .map_err(service_error)?,
        ))
    }
    pub(in crate::rpc) async fn handle_save_issue_form(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveIssueFormRequest>,
    ) -> ServiceResult<api::IssueFormDefinition> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let form = form_in(
            p.id,
            p.if_revision,
            p.form
                .into_option()
                .ok_or_else(|| invalid("form definition is required"))?,
        )?;
        if !form.assignees.is_empty() {
            self.validate_issue_assignees(&p.board_id, &who, &form.channel, &form.assignees)
                .await?;
        }
        Response::ok(form_out(
            self.store
                .save_issue_form(&p.board_id, &who, p.if_revision, form)
                .await
                .map_err(service_error)?,
        ))
    }
    pub(in crate::rpc) async fn handle_delete_issue_form(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteIssueFormRequest>,
    ) -> ServiceResult<api::DeletedIssueForm> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let revision = self
            .store
            .delete_issue_form(&p.board_id, &who, &p.id, p.if_revision)
            .await
            .map_err(service_error)?;
        Response::ok(api::DeletedIssueForm {
            id: p.id,
            revision,
            ..Default::default()
        })
    }
    pub(in crate::rpc) async fn handle_submit_issue_form(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SubmitIssueFormRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let header = ctx
            .headers()
            .get("idempotency-key")
            .map(|h| h.to_str())
            .transpose()
            .map_err(|_| invalid("invalid idempotency key"))?;
        if matches!((&p.idempotency_key,header),(Some(body),Some(h)) if body!=h) {
            return Err(invalid("idempotency keys differ"));
        }
        let sub = d::Submission {
            form_id: p.id,
            revision: p.form_revision,
            title: p.title,
            answers: p
                .answers
                .into_iter()
                .map(|(key, v)| answer(v).map(|a| (key, a)))
                .collect::<RpcResult<_>>()?,
        };
        let board = p.board_id.clone();
        let submitted = Box::pin(self.store.submit_issue_form_with_triage(
            &p.board_id,
            &who,
            sub,
            p.idempotency_key.as_deref().or(header),
            |channel, ids| {
                let board = &p.board_id;
                let caller = &who;
                async move { Ok(self.validate_issue_assignees(board, caller, &channel, &ids).await?) }
            },
            |channel, reviewer| {
                let board = board.clone();
                async move {
                    let Some((target, _)) = self.eligible_assignee(&board, &channel, &reviewer).await? else {
                        return Ok(None);
                    };
                    let rights = self
                        .store
                        .channel_access(&board, &target.access, &channel)
                        .await?
                        .permissions;
                    Ok((rights.contains(&Permission::Read)
                        && (rights.contains(&Permission::Label) || rights.contains(&Permission::Manage)))
                    .then_some(target))
                }
            },
        ))
        .await
        .map_err(service_error)?;
        let mut issue = issue_out(submitted.issue);
        if let Some(entry) = submitted.triage_entry {
            issue.triage_entry = super::triage::triage_entry_out(entry).into();
        }
        Response::ok(issue)
    }
}
