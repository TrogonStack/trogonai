use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, ensure};
use board_domain::board::{is_project_id, project_workload_id};
use http::{HeaderValue, header};
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;

use crate::{VercelWakeDelivery, VercelWakeTarget};

#[cfg(test)]
mod tests;

const CONTROL_ORIGIN: &str = "https://api.vercel.com";
const PROTECTION_HEADER: &str = "x-vercel-protection-bypass";
const WATCHERS_HEADER: &str = "x-board-watchers";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const WAKE_TIMEOUT: Duration = Duration::from_millis(4_500);
const CONTROL_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;
const DEPLOYMENT_PAGE_LIMIT: usize = 8;

pub struct VercelWakeCredential {
    pub team_id: String,
    pub project_id: String,
    pub protection_secret: String,
    pub production_alias: Option<String>,
}

struct ProjectCredential {
    protection: HeaderValue,
    production_alias: Option<String>,
}

pub struct VercelHttpWakeDelivery {
    client: reqwest::Client,
    authorization: HeaderValue,
    credentials: BTreeMap<String, BTreeMap<String, ProjectCredential>>,
    #[cfg(test)]
    loopback: Option<Url>,
}

impl VercelHttpWakeDelivery {
    pub fn new(api_token: String, credentials: Vec<VercelWakeCredential>) -> Result<Self> {
        ensure!(
            !api_token.is_empty() && !api_token.chars().any(char::is_whitespace),
            "invalid Vercel API token"
        );
        let authorization = secret_header(&format!("Bearer {api_token}"))?;
        ensure!(!credentials.is_empty(), "no Vercel wake credentials configured");
        let mut configured: BTreeMap<String, BTreeMap<String, ProjectCredential>> = BTreeMap::new();
        for credential in credentials {
            ensure!(
                credential.team_id.len() <= 200
                    && credential.team_id.strip_prefix("team_").is_some_and(|suffix| {
                        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
                    && is_project_id(&credential.project_id),
                "invalid Vercel wake credential scope"
            );
            ensure!(
                credential.production_alias.as_deref().is_none_or(dns_host),
                "invalid Vercel wake production alias"
            );
            ensure!(
                !credential.protection_secret.is_empty()
                    && !credential.protection_secret.chars().any(char::is_whitespace),
                "invalid Vercel deployment protection credential"
            );
            let credential_for_project = ProjectCredential {
                protection: secret_header(&credential.protection_secret)?,
                production_alias: credential.production_alias,
            };
            ensure!(
                configured
                    .entry(credential.team_id)
                    .or_default()
                    .insert(credential.project_id, credential_for_project)
                    .is_none(),
                "duplicate Vercel wake credential scope"
            );
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(REQUEST_TIMEOUT)
                .build()?,
            authorization,
            credentials: configured,
            #[cfg(test)]
            loopback: None,
        })
    }

    #[cfg(test)]
    pub(super) fn with_loopback(mut self, origin: Url) -> Self {
        self.loopback = Some(origin);
        self
    }

    fn credential(&self, target: &VercelWakeTarget) -> Option<&ProjectCredential> {
        self.credentials.get(&target.team_id)?.get(&target.project_id)
    }

    fn endpoint(&self, url: Url) -> Url {
        #[cfg(test)]
        if let Some(origin) = &self.loopback {
            let mut endpoint = origin.clone();
            endpoint.set_path(url.path());
            endpoint.set_query(url.query());
            return endpoint;
        }
        url
    }

    async fn control<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let mut response = self
            .client
            .get(self.endpoint(url))
            .header(header::AUTHORIZATION, self.authorization.clone())
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Vercel deployment lookup failed")?;
        ensure!(
            response.status().is_success(),
            "Vercel deployment lookup returned {}",
            response.status()
        );
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)
            .context("unable to read Vercel deployment lookup")?
        {
            ensure!(
                chunk.len() <= CONTROL_RESPONSE_LIMIT - body.len(),
                "Vercel deployment lookup response exceeded its size limit"
            );
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| anyhow::anyhow!("invalid Vercel deployment lookup response"))
    }

    async fn project(&self, target: &VercelWakeTarget) -> Result<Project> {
        let mut url = Url::parse(CONTROL_ORIGIN)?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid Vercel control origin"))?
            .extend(["v9", "projects", target.project_id.as_str()]);
        url.query_pairs_mut().append_pair("teamId", &target.team_id);
        let project: Project = self.control(url).await?;
        ensure!(
            project.id == target.project_id && project.account_id == target.team_id,
            "Vercel project lookup returned a different project or team"
        );
        Ok(project)
    }

    async fn deployment(&self, target: &VercelWakeTarget, credential: &ProjectCredential) -> Result<Url> {
        if target.environment == "production" {
            let project = self.project(target).await?;
            let alias = project
                .aliases
                .into_iter()
                .filter(|alias| {
                    alias.environment == "production"
                        && alias.target == "PRODUCTION"
                        && alias.redirect.is_none()
                        && credential
                            .production_alias
                            .as_deref()
                            .is_none_or(|selected| selected.eq_ignore_ascii_case(&alias.domain))
                        && alias.deployment.as_ref().is_some_and(|deployment| {
                            deployment.ready_state == "READY"
                                && deployment.team_id.as_deref().is_none_or(|team| team == target.team_id)
                        })
                })
                .min_by(|left, right| {
                    (!vercel_host(&left.domain), &left.domain).cmp(&(!vercel_host(&right.domain), &right.domain))
                })
                .context("no READY Vercel production alias for the project")?;
            let deployment = alias.deployment.context("Vercel production alias has no deployment")?;
            return [deployment.deployment_hostname, deployment.url]
                .into_iter()
                .flatten()
                .find_map(|hostname| vercel_origin(&hostname))
                .context("Vercel production deployment has no trusted HTTPS origin");
        }

        let custom_environment = if target.environment == "preview" {
            None
        } else {
            let project = self.project(target).await?;
            Some(
                project
                    .custom_environments
                    .into_iter()
                    .find(|environment| environment.slug == target.environment)
                    .context("Vercel custom environment is not configured for the project")?
                    .id,
            )
        };
        let mut lookup = Url::parse(CONTROL_ORIGIN)?;
        lookup.set_path("/v7/deployments");
        lookup
            .query_pairs_mut()
            .append_pair("teamId", &target.team_id)
            .append_pair("projectId", &target.project_id)
            .append_pair("state", "READY")
            .append_pair("limit", "100");
        if let Some(branch) = &target.branch {
            lookup.query_pairs_mut().append_pair("branch", branch);
        }

        let mut until = None;
        let mut newest: Option<Deployment> = None;
        for _ in 0..DEPLOYMENT_PAGE_LIMIT {
            let mut page_url = lookup.clone();
            if let Some(cursor) = until {
                page_url
                    .query_pairs_mut()
                    .append_pair("until", &u64::to_string(&cursor));
            }
            let page: Deployments = self.control(page_url).await?;
            for candidate in page.deployments {
                if candidate.matches(target, custom_environment.as_deref())
                    && newest
                        .as_ref()
                        .is_none_or(|best| candidate.created_at > best.created_at)
                {
                    newest = Some(candidate);
                }
            }
            let following = page.pagination.and_then(|pagination| pagination.next);
            if following.is_none_or(|cursor| newest.as_ref().is_some_and(|best| best.created_at >= cursor)) {
                return newest
                    .and_then(|deployment| deployment.url)
                    .as_deref()
                    .and_then(vercel_origin)
                    .context("no READY Vercel deployment on a trusted HTTPS origin");
            }
            ensure!(
                until.is_none_or(|current| following.is_some_and(|next| next < current)),
                "Vercel deployment lookup did not advance"
            );
            until = following;
        }
        anyhow::bail!("Vercel deployment lookup exceeded its page limit")
    }

    async fn deliver(&self, target: &VercelWakeTarget, hash: &str) -> Result<()> {
        ensure!(self.supports(target), "Vercel wake target has no eligible credential");
        ensure!(
            hash.len() == 32
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
            "invalid Vercel watcher hash"
        );
        ensure!(
            target.path.starts_with('/')
                && !target.path.starts_with("//")
                && !target.path.contains(['?', '#', '\\'])
                && !target.path.chars().any(char::is_control)
                && target.path.encode_utf16().count() <= 300,
            "invalid Vercel wake path"
        );
        let credential = self.credential(target).context("missing Vercel wake credential")?;
        let mut origin = self.deployment(target, credential).await?;
        origin.set_path(&format!("{}/wake", target.path.trim_end_matches('/')));
        let host = origin.host_str().context("missing Vercel deployment host")?;
        let response = self
            .client
            .post(self.endpoint(origin.clone()))
            .header(header::HOST, host)
            .header(PROTECTION_HEADER, credential.protection.clone())
            .header(WATCHERS_HEADER, hash)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("Vercel wake request failed")?;
        ensure!(
            response.status().is_success(),
            "Vercel wake returned {}",
            response.status()
        );
        Ok(())
    }
}

#[async_trait::async_trait]
impl VercelWakeDelivery for VercelHttpWakeDelivery {
    fn supports(&self, target: &VercelWakeTarget) -> bool {
        target.environment != "development"
            && project_workload_id(&target.project_id, &target.environment).is_some()
            && target.branch.as_deref().is_none_or(|branch| {
                target.environment == "preview" && (1..=255).contains(&branch.encode_utf16().count())
            })
            && self.credential(target).is_some()
    }

    async fn wake(&self, target: &VercelWakeTarget, hash: &str) -> Result<()> {
        tokio::time::timeout(WAKE_TIMEOUT, self.deliver(target, hash))
            .await
            .context("Vercel wake deadline exceeded")?
    }
}

fn secret_header(value: &str) -> Result<HeaderValue> {
    let mut value = HeaderValue::from_str(value).context("invalid Vercel credential header")?;
    value.set_sensitive(true);
    Ok(value)
}

fn dns_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|label| {
            label.len() <= 63
                && label.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && label.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn vercel_host(host: &str) -> bool {
    dns_host(host) && host.to_ascii_lowercase().ends_with(".vercel.app")
}

fn vercel_origin(value: &str) -> Option<Url> {
    let host = match value.strip_prefix("https://") {
        Some(origin) => origin.strip_suffix('/').unwrap_or(origin),
        None => value,
    };
    vercel_host(host)
        .then(|| Url::parse(&format!("https://{host}")).ok())
        .flatten()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: String,
    account_id: String,
    #[serde(default, rename = "alias")]
    aliases: Vec<ProjectAlias>,
    #[serde(default)]
    custom_environments: Vec<CustomEnvironment>,
}

#[derive(Deserialize)]
struct ProjectAlias {
    domain: String,
    environment: String,
    target: String,
    redirect: Option<String>,
    deployment: Option<AliasDeployment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AliasDeployment {
    deployment_hostname: Option<String>,
    ready_state: String,
    team_id: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize)]
struct CustomEnvironment {
    id: String,
    slug: String,
}

#[derive(Deserialize)]
struct Deployments {
    deployments: Vec<Deployment>,
    pagination: Option<Pagination>,
}

#[derive(Deserialize)]
struct Pagination {
    next: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Deployment {
    project_id: String,
    ready_state: String,
    created_at: u64,
    url: Option<String>,
    target: Option<String>,
    custom_environment: Option<DeploymentEnvironment>,
    meta: Option<DeploymentGit>,
}

impl Deployment {
    fn matches(&self, target: &VercelWakeTarget, custom_environment: Option<&str>) -> bool {
        self.project_id == target.project_id
            && self.ready_state == "READY"
            && self
                .custom_environment
                .as_ref()
                .map(|environment| environment.id.as_str())
                == custom_environment
            && (custom_environment.is_some() || self.target.is_none())
            && target.branch.as_deref().is_none_or(|branch| {
                self.meta.as_ref().is_none_or(|meta| {
                    [
                        meta.github_commit_ref.as_deref(),
                        meta.gitlab_commit_ref.as_deref(),
                        meta.bitbucket_commit_ref.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .all(|reference| reference.strip_prefix("refs/heads/").unwrap_or(reference) == branch)
                })
            })
    }
}

#[derive(Deserialize)]
struct DeploymentEnvironment {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeploymentGit {
    github_commit_ref: Option<String>,
    gitlab_commit_ref: Option<String>,
    bitbucket_commit_ref: Option<String>,
}
