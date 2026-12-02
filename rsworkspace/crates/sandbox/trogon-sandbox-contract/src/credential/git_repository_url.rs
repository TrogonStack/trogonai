use serde::{Deserialize, Serialize};
use url::Url;

/// The exact, credential-free HTTPS URL of one Git repository.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct GitRepositoryUrl(String);

#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("Git credential target must be a canonical HTTPS repository URL")]
pub struct GitRepositoryUrlError;

impl GitRepositoryUrl {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for GitRepositoryUrl {
    type Error = GitRepositoryUrlError;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        let url = Url::parse(&raw).map_err(|_| GitRepositoryUrlError)?;
        let valid_path_segment = |segment: &str| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-~".contains(&byte))
        };
        if url.scheme() != "https"
            || url.as_str() != raw
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !url
                .path_segments()
                .is_some_and(|mut segments| segments.all(valid_path_segment))
        {
            return Err(GitRepositoryUrlError);
        }
        Ok(Self(raw))
    }
}

impl From<GitRepositoryUrl> for String {
    fn from(repository: GitRepositoryUrl) -> Self {
        repository.0
    }
}

#[cfg(test)]
mod tests {
    use super::GitRepositoryUrl;

    #[test]
    fn accepts_only_an_exact_https_repository_url() {
        let exact = "https://git.example.test:8443/team/nested/project.git";
        let repository = GitRepositoryUrl::try_from(exact.to_string());
        assert!(repository.is_ok_and(|repository| repository.as_str() == exact));
        for ambiguous in [
            "http://git.example.test/team/project.git",
            "https://user:synthetic@git.example.test/team/project.git",
            "https://git.example.test/team/project.git/",
            "https://git.example.test/team/project.git?query",
            "https://git.example.test/team/project.git#ref",
            "https://git.example.test/team/%2Fproject.git",
            "https://git.example.test/team/../other/project.git",
            "https://git.example.test/",
            "https://GIT.example.test/team/project.git",
        ] {
            assert!(GitRepositoryUrl::try_from(ambiguous.to_string()).is_err());
        }
    }
}
