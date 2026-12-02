use std::fmt;

use trogon_std::secret_string::SecretString;

use testcontainers_modules::testcontainers::core::{
    error::{TestcontainersError, WaitContainerError},
    logs::WaitLogError,
};

use super::ConfiguredFixtureStartupStageError;

#[derive(thiserror::Error)]
#[error("{stage}")]
pub struct ConfiguredFixtureStartupError {
    #[source]
    stage: ConfiguredFixtureStartupStageError,
    // Docker errors can contain credentials and complete container logs.
    _cause: TestcontainersError,
}

impl ConfiguredFixtureStartupError {
    pub(super) fn redacted_startup_logs(&self, secrets: &[SecretString]) -> Option<String> {
        const RAW_LIMIT: usize = 65_536;
        const TEXT_LIMIT: usize = 16_384;
        let TestcontainersError::WaitContainer(WaitContainerError::WaitLog(WaitLogError::EndOfStream(frames))) =
            &self._cause
        else {
            return None;
        };
        // Other credential characters may be escaped by startup log formatting.
        if secrets.is_empty()
            || secrets.len() > 32
            || secrets.iter().any(|secret| {
                secret.as_str().is_empty()
                    || secret.as_str().len() > 256
                    || !secret.as_str().bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
        {
            return None;
        }
        let lookahead = secrets.iter().map(|secret| secret.as_str().len()).max()?;
        let mut bytes = Vec::new();
        for frame in frames {
            let remaining = (RAW_LIMIT + lookahead).saturating_sub(bytes.len());
            bytes.extend_from_slice(&frame[..frame.len().min(remaining)]);
            if remaining <= frame.len() {
                break;
            }
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        let mut secrets: Vec<_> = secrets.iter().map(SecretString::as_str).collect();
        secrets.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        let mut tail = 0;
        for secret in &secrets {
            for size in (1..=secret.len()).rev() {
                if size > tail && secret.is_char_boundary(size) && text.ends_with(&secret[..size]) {
                    tail = size;
                    break;
                }
            }
        }
        if tail > 0 {
            text.truncate(text.len() - tail);
            text.push_str("[REDACTED]");
        }
        for secret in &secrets {
            text = text.replace(secret, "[REDACTED]");
        }
        if secrets.iter().any(|secret| text.contains(secret)) {
            return None;
        }
        if text.len() > TEXT_LIMIT {
            let mut end = TEXT_LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        Some(text)
    }
}

impl From<TestcontainersError> for ConfiguredFixtureStartupError {
    fn from(cause: TestcontainersError) -> Self {
        Self {
            stage: ConfiguredFixtureStartupStageError::from(&cause),
            _cause: cause,
        }
    }
}

impl fmt::Debug for ConfiguredFixtureStartupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfiguredFixtureStartupError")
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
