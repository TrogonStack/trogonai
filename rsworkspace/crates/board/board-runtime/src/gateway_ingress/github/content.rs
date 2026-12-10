//! What a GitHub body carries beyond its markdown: the issues, pull requests
//! and comments it links to, and the files GitHub hosts for it.
//!
//! Both are read from the body text alone. Webhooks carry no attachment
//! metadata and Board holds no GitHub token, so a file is kept as a reference
//! for a later process to resolve.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use trogonai_proto::board::threads::v1::{
    __buffa::oneof::{git_hub_user_attachment_ref::Container, provider_file_ref::Kind},
    Attachment, GitHubReleaseAssetRef, GitHubUserAttachmentRef,
};

use super::constants::{MAX_LINKS, MAX_URL};
use super::ids::{issue_thread, pull_thread};
use super::types::{GitHubLink, GitHubLinkTarget, GitHubTarget};
use crate::attachments::ATTACHMENTS_PER_MESSAGE_LIMIT;
use crate::gateway_ingress::provider_files::ProviderFile;

/// An issue or pull request URL, with an optional comment or review anchor.
static ITEM: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r#"https://github\.com/([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+)/(pull|issues)/(\d+)\b(?:/[^\s#)\]>"'<]*)?(?:#(issuecomment-|discussion_r|pullrequestreview-)(\d+))?"#,
    )
});

/// A file uploaded into a body: `user-attachments/assets/{uuid}`.
static USER_ASSET: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#"https://github\.com/user-attachments/assets/([A-Za-z0-9-]+)"#));

/// A release asset by its API URL, the only form that names the asset id.
static RELEASE_ASSET: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r#"https://api\.github\.com/repos/([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+)/releases/assets/(\d+)\b"#,
    )
});

/// A markdown image or link to an upload, for the label it gives the file.
static MARKDOWN_LABEL: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#"!?\[([^\]\n]*)\]\(\s*<?(https://(?:api\.)?github\.com/[^\s)>]+)"#));

/// An HTML image tag, which GitHub's editor writes for pasted media.
static IMG: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r"(?i)<img\b[^>]*>"));
static IMG_ALT: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r#"(?i)\balt="([^"]*)""#));
static IMG_SRC: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r#"(?i)\bsrc="([^"]*)""#));

/// The repository a webhook came from, so links inside it can name Board threads.
pub(crate) struct LinkScope<'a> {
    pub(crate) integration_id: &'a str,
    /// The GitHub App installation the webhook came through, when it names one.
    pub(crate) installation_id: Option<u64>,
    pub(crate) repository_id: u64,
    pub(crate) full_name: Option<&'a str>,
}

/// Every issue, pull request, comment or review `body` links to, in order.
/// Links into the webhook's own repository name their Board thread; links
/// elsewhere keep only the URL, since a webhook names no other repository's id.
pub(crate) fn links(scope: &LinkScope<'_>, body: &str) -> Vec<GitHubLink> {
    let Ok(pattern) = ITEM.as_ref() else {
        return Vec::new();
    };
    let mut links: Vec<GitHubLink> = Vec::new();
    for found in pattern.captures_iter(body) {
        let url = found[0].to_owned();
        if links.len() == MAX_LINKS {
            break;
        }
        if url.encode_utf16().count() > MAX_URL || links.iter().any(|link| link.url == url) {
            continue;
        }
        let same_repository = scope
            .full_name
            .is_some_and(|full_name| full_name.eq_ignore_ascii_case(&format!("{}/{}", &found[1], &found[2])));
        let target = same_repository
            .then(|| {
                let number: u64 = found[4].parse().ok()?;
                let pull = pull_thread(scope.integration_id, scope.repository_id, number);
                // GitHub serves a pull request under `/issues/{n}` too.
                let threads = if &found[3] == "pull" {
                    vec![pull]
                } else {
                    vec![issue_thread(scope.integration_id, scope.repository_id, number), pull]
                };
                let message = match (found.get(5).map(|anchor| anchor.as_str()), found.get(6)) {
                    (Some(anchor), Some(id)) => {
                        let kind = match anchor {
                            "issuecomment-" => "comment",
                            "discussion_r" => "review-comment",
                            _ => "review",
                        };
                        GitHubTarget::Reply {
                            message: format!(
                                "{}:{}:{kind}:{}:{}",
                                super::constants::CONNECTOR_KEY,
                                scope.integration_id,
                                scope.repository_id,
                                id.as_str()
                            ),
                        }
                    }
                    _ => GitHubTarget::Root,
                };
                Some(GitHubLinkTarget { threads, message })
            })
            .flatten();
        links.push(GitHubLink { url, target });
    }
    links
}

/// The labels the body gives its uploads, keyed by URL.
fn upload_labels(body: &str) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    if let Ok(pattern) = MARKDOWN_LABEL.as_ref() {
        for found in pattern.captures_iter(body) {
            let label = found[1].trim();
            if !label.is_empty() {
                labels.entry(found[2].to_owned()).or_insert_with(|| label.to_owned());
            }
        }
    }
    if let (Ok(img), Ok(alt), Ok(src)) = (IMG.as_ref(), IMG_ALT.as_ref(), IMG_SRC.as_ref()) {
        for tag in img.find_iter(body) {
            let tag = tag.as_str();
            if let (Some(alt), Some(src)) = (alt.captures(tag), src.captures(tag)) {
                let label = alt[1].trim();
                if !label.is_empty() {
                    labels.entry(src[1].to_owned()).or_insert_with(|| label.to_owned());
                }
            }
        }
    }
    labels
}

/// The files `body` carries that GitHub hosts, as pending attachments Board
/// keeps without fetching: uploads into the body, and assets of a release in
/// the webhook's own repository. A release asset in another repository is
/// left out, since a webhook names no other repository's id, and so is a
/// release download URL, which names no asset id.
pub(crate) fn attachments(scope: &LinkScope<'_>, container: Container, message: &str, body: &str) -> Vec<Attachment> {
    let labels = upload_labels(body);
    let mut found: Vec<(usize, String, Kind, String)> = Vec::new();
    if let Ok(pattern) = USER_ASSET.as_ref() {
        for upload in pattern.captures_iter(body) {
            let asset = upload[1].to_owned();
            let file_ref = GitHubUserAttachmentRef {
                installation_id: scope.installation_id,
                repository_id: scope.repository_id,
                asset_uuid: asset.clone(),
                container: Some(container.clone()),
            };
            found.push((
                upload.get(0).map_or(0, |whole| whole.start()),
                upload[0].to_owned(),
                Kind::GithubUserAttachment(Box::new(file_ref)),
                format!("user-attachment:{asset}"),
            ));
        }
    }
    if let (Ok(pattern), Some(full_name)) = (RELEASE_ASSET.as_ref(), scope.full_name) {
        for asset in pattern.captures_iter(body) {
            let in_repository = full_name.eq_ignore_ascii_case(&format!("{}/{}", &asset[1], &asset[2]));
            let Ok(asset_id) = asset[3].parse::<u64>() else {
                continue;
            };
            if !in_repository {
                continue;
            }
            let file_ref = GitHubReleaseAssetRef {
                installation_id: scope.installation_id,
                repository_id: scope.repository_id,
                asset_id,
            };
            found.push((
                asset.get(0).map_or(0, |whole| whole.start()),
                asset[0].to_owned(),
                Kind::GithubReleaseAsset(Box::new(file_ref)),
                format!("release-asset:{asset_id}"),
            ));
        }
    }
    found.sort_by_key(|(start, ..)| *start);
    let mut seen = BTreeSet::new();
    found
        .into_iter()
        .filter(|(_, _, _, identity)| seen.insert(identity.clone()))
        .map(|(_, url, kind, identity)| {
            let name = labels
                .get(&url)
                .cloned()
                .unwrap_or_else(|| identity.rsplit(':').next().unwrap_or_default().to_owned());
            ProviderFile {
                kind,
                url: Some(&url),
                file_name: &name,
                media_type: None,
                size: None,
            }
            .attachment(message, &identity)
        })
        .take(ATTACHMENTS_PER_MESSAGE_LIMIT)
        .collect()
}
