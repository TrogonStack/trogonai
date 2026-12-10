use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use trogonai_proto::board::threads::v1::__buffa::oneof::git_hub_user_attachment_ref::Container;

use super::constants::{DRAFT_LABEL, HEAD_LABEL, RESERVED_LABEL_PREFIX, STATE_LABEL};
use super::content::{LinkScope, attachments, links};
use super::ids::{external_channel, issue_thread, pull_thread};
use super::types::{
    GitHubActor, GitHubChange, GitHubChangeAction, GitHubCommand, GitHubImport, GitHubTarget, GitHubVersion,
};

#[derive(Debug, thiserror::Error)]
#[error("invalid GitHub payload: {0}")]
pub struct GitHubPayloadError(pub String);

impl From<serde_json::Error> for GitHubPayloadError {
    fn from(value: serde_json::Error) -> Self {
        Self(value.to_string())
    }
}

#[derive(Debug, Deserialize)]
struct ActionEnvelope {
    action: String,
}

#[derive(Debug, Deserialize)]
struct Repository {
    id: u64,
    #[serde(default)]
    full_name: Option<String>,
}

/// The GitHub App installation a webhook came through.
#[derive(Debug, Deserialize)]
struct Installation {
    id: u64,
}

impl Repository {
    fn scope<'a>(&'a self, integration_id: &'a str, installation: Option<&Installation>) -> LinkScope<'a> {
        LinkScope {
            integration_id,
            installation_id: installation.map(|installation| installation.id),
            repository_id: self.id,
            full_name: self.full_name.as_deref(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct User {
    id: u64,
    login: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Label {
    name: String,
}

#[derive(Debug, Deserialize)]
struct Issue {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: Option<String>,
    user: User,
    #[serde(default)]
    state: String,
    updated_at: String,
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Debug, Deserialize)]
struct PullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: Option<String>,
    user: User,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    merged: bool,
    updated_at: String,
    head: Head,
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Debug, Deserialize)]
struct Head {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct IssueEvent {
    repository: Repository,
    #[serde(default)]
    installation: Option<Installation>,
    issue: Issue,
}

#[derive(Debug, Deserialize)]
struct PullRequestEvent {
    repository: Repository,
    #[serde(default)]
    installation: Option<Installation>,
    pull_request: PullRequest,
}

#[derive(Debug, Deserialize)]
struct IssueCommentIssue {
    number: u64,
    pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct Comment {
    id: u64,
    #[serde(default)]
    body: Option<String>,
    user: User,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct IssueCommentEvent {
    repository: Repository,
    #[serde(default)]
    installation: Option<Installation>,
    issue: IssueCommentIssue,
    comment: Comment,
}

#[derive(Debug, Deserialize)]
struct PullRequestNumber {
    number: u64,
}

#[derive(Debug, Deserialize)]
struct Review {
    id: u64,
    #[serde(default)]
    body: Option<String>,
    user: User,
    #[serde(default)]
    state: String,
    submitted_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PullRequestReviewEvent {
    repository: Repository,
    #[serde(default)]
    installation: Option<Installation>,
    pull_request: PullRequestNumber,
    review: Review,
}

#[derive(Debug, Deserialize)]
struct ReviewComment {
    id: u64,
    #[serde(default)]
    body: Option<String>,
    user: User,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct PullRequestReviewCommentEvent {
    repository: Repository,
    #[serde(default)]
    installation: Option<Installation>,
    pull_request: PullRequestNumber,
    comment: ReviewComment,
}

pub struct ParsedCommands {
    pub repository_id: u64,
    pub commands: Vec<GitHubCommand>,
}

pub fn action(payload: &[u8]) -> Result<String, GitHubPayloadError> {
    Ok(serde_json::from_slice::<ActionEnvelope>(payload)?.action)
}

pub fn translate(
    integration_id: &str,
    event: &str,
    action: &str,
    payload: &[u8],
) -> Result<Option<ParsedCommands>, GitHubPayloadError> {
    match event {
        "issues" => issue(integration_id, action, payload),
        "pull_request" => pull_request(integration_id, action, payload),
        "issue_comment" => issue_comment(integration_id, action, payload),
        "pull_request_review" => review(integration_id, action, payload),
        "pull_request_review_comment" => review_comment(integration_id, action, payload),
        _ => Ok(None),
    }
}

fn issue(integration_id: &str, action: &str, payload: &[u8]) -> Result<Option<ParsedCommands>, GitHubPayloadError> {
    if !matches!(
        action,
        "opened" | "edited" | "labeled" | "unlabeled" | "closed" | "reopened" | "deleted"
    ) {
        return Ok(None);
    }
    let event: IssueEvent = serde_json::from_slice(payload)?;
    let actor = actor(&event.issue.user)?;
    let thread = issue_thread(integration_id, event.repository.id, event.issue.number);
    let external_channel = external_channel(integration_id, event.repository.id);
    let version = version(&event.issue.updated_at, None)?;
    let labels = issue_labels(&event.issue);
    let scope = event.repository.scope(integration_id, event.installation.as_ref());
    let body = event.issue.body.as_deref().unwrap_or_default();
    let commands = match action {
        "opened" => vec![GitHubCommand::ImportRoot(GitHubImport {
            external_channel,
            thread: thread.clone(),
            message: thread.clone(),
            actor,
            content: issue_content(&event.issue),
            labels,
            version,
            links: links(&scope, body),
            files: attachments(&scope, Container::IssueNumber(event.issue.number), &thread, body),
        })],
        "edited" => edited(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Root,
            issue_content(&event.issue),
            links(&scope, body),
        ),
        "labeled" | "unlabeled" | "closed" | "reopened" => vec![change(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Root,
            GitHubChangeAction::Labels {
                labels,
                head_change: false,
            },
        )],
        "deleted" => vec![change(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Root,
            GitHubChangeAction::Delete,
        )],
        _ => return Ok(None),
    };
    Ok(Some(ParsedCommands {
        repository_id: event.repository.id,
        commands,
    }))
}

fn pull_request(
    integration_id: &str,
    action: &str,
    payload: &[u8],
) -> Result<Option<ParsedCommands>, GitHubPayloadError> {
    if !matches!(
        action,
        "opened" | "edited" | "labeled" | "unlabeled" | "closed" | "reopened" | "synchronize" | "deleted"
    ) {
        return Ok(None);
    }
    let event: PullRequestEvent = serde_json::from_slice(payload)?;
    let actor = actor(&event.pull_request.user)?;
    let thread = pull_thread(integration_id, event.repository.id, event.pull_request.number);
    let external_channel = external_channel(integration_id, event.repository.id);
    let head = Some(event.pull_request.head.sha.clone());
    let version = version(&event.pull_request.updated_at, head)?;
    let labels = pull_labels(&event.pull_request);
    let scope = event.repository.scope(integration_id, event.installation.as_ref());
    let body = event.pull_request.body.as_deref().unwrap_or_default();
    let commands = match action {
        "opened" => vec![GitHubCommand::ImportRoot(GitHubImport {
            external_channel,
            thread: thread.clone(),
            message: thread.clone(),
            actor,
            content: pull_content(&event.pull_request),
            labels,
            version,
            links: links(&scope, body),
            files: attachments(&scope, Container::IssueNumber(event.pull_request.number), &thread, body),
        })],
        "edited" => edited(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Root,
            pull_content(&event.pull_request),
            links(&scope, body),
        ),
        "labeled" | "unlabeled" | "closed" | "reopened" | "synchronize" => vec![change(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Root,
            GitHubChangeAction::Labels {
                labels,
                head_change: action == "synchronize",
            },
        )],
        "deleted" => vec![change(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Root,
            GitHubChangeAction::Delete,
        )],
        _ => return Ok(None),
    };
    Ok(Some(ParsedCommands {
        repository_id: event.repository.id,
        commands,
    }))
}

fn issue_comment(
    integration_id: &str,
    action: &str,
    payload: &[u8],
) -> Result<Option<ParsedCommands>, GitHubPayloadError> {
    if !matches!(action, "created" | "edited" | "deleted") {
        return Ok(None);
    }
    let event: IssueCommentEvent = serde_json::from_slice(payload)?;
    let actor = actor(&event.comment.user)?;
    let thread = if event.issue.pull_request.is_some() {
        pull_thread(integration_id, event.repository.id, event.issue.number)
    } else {
        issue_thread(integration_id, event.repository.id, event.issue.number)
    };
    let external_channel = external_channel(integration_id, event.repository.id);
    let message = format!(
        "github:{integration_id}:comment:{}:{}",
        event.repository.id, event.comment.id
    );
    let version = version(&event.comment.updated_at, None)?;
    let scope = event.repository.scope(integration_id, event.installation.as_ref());
    let body = event.comment.body.as_deref().unwrap_or_default();
    let commands = match action {
        "created" => vec![GitHubCommand::ImportReply(GitHubImport {
            external_channel,
            thread,
            message: message.clone(),
            actor,
            content: text_content(body),
            labels: BTreeMap::new(),
            version,
            links: links(&scope, body),
            files: attachments(&scope, Container::CommentId(event.comment.id), &message, body),
        })],
        "edited" => edited(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Reply { message },
            text_content(body),
            links(&scope, body),
        ),
        "deleted" => vec![change(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Reply { message },
            GitHubChangeAction::Delete,
        )],
        _ => return Ok(None),
    };
    Ok(Some(ParsedCommands {
        repository_id: event.repository.id,
        commands,
    }))
}

fn review(integration_id: &str, action: &str, payload: &[u8]) -> Result<Option<ParsedCommands>, GitHubPayloadError> {
    if action != "submitted" {
        return Ok(None);
    }
    let event: PullRequestReviewEvent = serde_json::from_slice(payload)?;
    let actor = actor(&event.review.user)?;
    let thread = pull_thread(integration_id, event.repository.id, event.pull_request.number);
    let message = format!(
        "github:{integration_id}:review:{}:{}",
        event.repository.id, event.review.id
    );
    let submitted_at = event
        .review
        .submitted_at
        .as_deref()
        .ok_or_else(|| GitHubPayloadError("review.submitted_at is required".into()))?;
    let body = event.review.body.as_deref().unwrap_or_default();
    let scope = event.repository.scope(integration_id, event.installation.as_ref());
    let content = if body.is_empty() {
        text_content(&format!("Review state: {}", event.review.state))
    } else {
        text_content(body)
    };
    Ok(Some(ParsedCommands {
        repository_id: event.repository.id,
        commands: vec![GitHubCommand::ImportReply(GitHubImport {
            external_channel: external_channel(integration_id, event.repository.id),
            thread,
            message: message.clone(),
            actor,
            content,
            labels: BTreeMap::new(),
            version: version(submitted_at, None)?,
            links: links(&scope, body),
            files: attachments(
                &scope,
                Container::IssueNumber(event.pull_request.number),
                &message,
                body,
            ),
        })],
    }))
}

fn review_comment(
    integration_id: &str,
    action: &str,
    payload: &[u8],
) -> Result<Option<ParsedCommands>, GitHubPayloadError> {
    if !matches!(action, "created" | "edited" | "deleted") {
        return Ok(None);
    }
    let event: PullRequestReviewCommentEvent = serde_json::from_slice(payload)?;
    let actor = actor(&event.comment.user)?;
    let thread = pull_thread(integration_id, event.repository.id, event.pull_request.number);
    let external_channel = external_channel(integration_id, event.repository.id);
    let message = format!(
        "github:{integration_id}:review-comment:{}:{}",
        event.repository.id, event.comment.id
    );
    let version = version(&event.comment.updated_at, None)?;
    let scope = event.repository.scope(integration_id, event.installation.as_ref());
    let body = event.comment.body.as_deref().unwrap_or_default();
    let commands = match action {
        "created" => vec![GitHubCommand::ImportReply(GitHubImport {
            external_channel,
            thread,
            message: message.clone(),
            actor,
            content: text_content(body),
            labels: BTreeMap::new(),
            version,
            links: links(&scope, body),
            files: attachments(&scope, Container::CommentId(event.comment.id), &message, body),
        })],
        "edited" => edited(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Reply { message },
            text_content(body),
            links(&scope, body),
        ),
        "deleted" => vec![change(
            external_channel,
            thread,
            actor,
            version,
            GitHubTarget::Reply { message },
            GitHubChangeAction::Delete,
        )],
        _ => return Ok(None),
    };
    Ok(Some(ParsedCommands {
        repository_id: event.repository.id,
        commands,
    }))
}

fn actor(user: &User) -> Result<GitHubActor, GitHubPayloadError> {
    GitHubActor::new(user.id, user.login.clone(), user.kind.as_deref())
        .map(|actor| actor.with_avatar(user.avatar_url.as_deref()))
        .map_err(|_| GitHubPayloadError("invalid user".into()))
}

fn version(updated_at: &str, head_sha: Option<String>) -> Result<GitHubVersion, GitHubPayloadError> {
    let updated_at = DateTime::parse_from_rfc3339(updated_at)
        .map_err(|_| GitHubPayloadError("invalid updated_at timestamp".into()))?
        .with_timezone(&Utc);
    Ok(GitHubVersion::new(updated_at, head_sha))
}

fn change(
    external_channel: String,
    thread: String,
    actor: GitHubActor,
    version: GitHubVersion,
    target: GitHubTarget,
    action: GitHubChangeAction,
) -> GitHubCommand {
    GitHubCommand::Change(GitHubChange {
        external_channel,
        thread,
        target,
        actor,
        version,
        action,
    })
}

/// An edit rewrites the body, then refreshes what the new body links to.
fn edited(
    external_channel: String,
    thread: String,
    actor: GitHubActor,
    version: GitHubVersion,
    target: GitHubTarget,
    content: board_domain::thread::Content,
    links: Vec<super::types::GitHubLink>,
) -> Vec<GitHubCommand> {
    vec![
        change(
            external_channel.clone(),
            thread.clone(),
            actor.clone(),
            version.clone(),
            target.clone(),
            GitHubChangeAction::Edit { content },
        ),
        change(
            external_channel,
            thread,
            actor,
            version,
            target,
            GitHubChangeAction::Links { links },
        ),
    ]
}

fn issue_content(issue: &Issue) -> board_domain::thread::Content {
    titled_content(&issue.title, issue.body.as_deref().unwrap_or_default())
}

fn pull_content(pull_request: &PullRequest) -> board_domain::thread::Content {
    titled_content(&pull_request.title, pull_request.body.as_deref().unwrap_or_default())
}

fn titled_content(title: &str, body: &str) -> board_domain::thread::Content {
    let markdown = if body.is_empty() {
        format!("# {title}")
    } else {
        format!("# {title}\n\n{body}")
    };
    text_content(&markdown)
}

fn text_content(markdown: &str) -> board_domain::thread::Content {
    board_domain::thread::Content {
        markdown: markdown.to_owned(),
        ..Default::default()
    }
}

fn issue_labels(issue: &Issue) -> BTreeMap<String, String> {
    let mut labels = label_map(&issue.labels);
    labels.insert(STATE_LABEL.into(), issue.state.clone());
    labels
}

fn pull_labels(pull_request: &PullRequest) -> BTreeMap<String, String> {
    let mut labels = label_map(&pull_request.labels);
    let state = if pull_request.merged {
        "merged"
    } else {
        pull_request.state.as_str()
    };
    labels.insert(STATE_LABEL.into(), state.into());
    if pull_request.draft {
        labels.insert(DRAFT_LABEL.into(), "true".into());
    }
    labels.insert(HEAD_LABEL.into(), pull_request.head.sha.clone());
    labels
}

fn label_map(labels: &[Label]) -> BTreeMap<String, String> {
    labels
        .iter()
        .map(|label| (label_key(&label.name), label.name.clone()))
        .collect()
}

fn label_key(name: &str) -> String {
    let valid = !name.is_empty()
        && !name.starts_with("board.")
        && !name.starts_with(RESERVED_LABEL_PREFIX)
        && !name
            .chars()
            .any(|character| character.is_whitespace() || character == '=');
    if valid {
        return name.to_owned();
    }
    let digest = Sha256::digest(name.as_bytes());
    format!("github.label.{}", hex::encode(&digest[..8]))
}
