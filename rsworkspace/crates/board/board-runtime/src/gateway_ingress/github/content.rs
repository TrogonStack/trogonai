//! The issues, pull requests and comments a GitHub body links to.
//!
//! Files a body names (uploads and release asset URLs) stay plain text: a
//! file reference must come from the verified webhook payload, never from what
//! someone wrote (ADR#0108).

use std::sync::LazyLock;

use regex::Regex;

use super::constants::{MAX_LINKS, MAX_URL};
use super::ids::{issue_thread, pull_thread};
use super::types::{GitHubLink, GitHubLinkTarget, GitHubTarget};

/// An issue or pull request URL, with an optional path, query, and comment or review anchor.
static ITEM: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r#"https://github\.com/([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+)/(pull|issues)/(\d+)\b(?:/[^\s?#)\]>"'<]*)?(?:\?[^\s#)\]>"'<]+)?(?:#(issuecomment-|discussion_r|pullrequestreview-)(\d+))?"#,
    )
});

/// The repository a webhook came from, so links inside it can name Board threads.
pub(crate) struct LinkScope<'a> {
    pub(crate) integration_id: &'a str,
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
