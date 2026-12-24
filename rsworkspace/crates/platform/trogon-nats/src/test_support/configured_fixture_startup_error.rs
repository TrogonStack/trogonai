use std::fmt;

use trogon_std::secret_string::SecretString;

use testcontainers_modules::testcontainers::core::{
    error::{TestcontainersError, WaitContainerError},
    logs::WaitLogError,
};

use super::{ConfiguredFixtureStartupStageError, ContainerStartError};

#[derive(thiserror::Error)]
#[error("{stage} (attempts made: {attempts})")]
pub struct ConfiguredFixtureStartupError {
    #[source]
    stage: ConfiguredFixtureStartupStageError,
    attempts: u32,
    // Docker errors can contain credentials and complete container logs.
    _cause: TestcontainersError,
}

impl ConfiguredFixtureStartupError {
    pub(super) const fn stage(&self) -> &ConfiguredFixtureStartupStageError {
        &self.stage
    }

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
        let original = String::from_utf8_lossy(&bytes);
        let mut secrets: Vec<_> = secrets.iter().map(SecretString::as_str).collect();
        secrets.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        let mut ranges = Vec::new();
        let mut tail = 0;
        for secret in &secrets {
            let mut offset = 0;
            while let Some(found) = original[offset..].find(secret) {
                let start = offset + found;
                ranges.push(start..start + secret.len());
                // Matches may overlap, including occurrences of the same secret.
                offset = start + 1;
            }
            for size in (1..=secret.len()).rev() {
                if size > tail && original.ends_with(&secret[..size]) {
                    tail = size;
                    break;
                }
            }
        }
        if tail > 0 {
            ranges.push(original.len() - tail..original.len());
        }
        ranges.sort_unstable_by_key(|range| range.start);
        let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
        for range in ranges {
            if let Some(previous) = merged.last_mut()
                && range.start < previous.end
            {
                previous.end = previous.end.max(range.end);
            } else {
                merged.push(range);
            }
        }
        let mut text = String::new();
        let mut offset = 0;
        for range in merged {
            text.push_str(&original[offset..range.start]);
            text.push_str("[REDACTED]");
            offset = range.end;
        }
        text.push_str(&original[offset..]);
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

impl From<ContainerStartError> for ConfiguredFixtureStartupError {
    fn from(error: ContainerStartError) -> Self {
        Self {
            stage: ConfiguredFixtureStartupStageError::from(&error.source),
            attempts: error.attempts,
            _cause: error.source,
        }
    }
}

impl fmt::Debug for ConfiguredFixtureStartupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfiguredFixtureStartupError")
            .field("stage", &self.stage)
            .field("attempts", &self.attempts)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
