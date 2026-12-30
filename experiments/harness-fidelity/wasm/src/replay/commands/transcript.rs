//! The only writable shell target is the session's editable transcript.

use super::{Capture, Commands};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use trogonai_harness_host::{ExitStatus, FileReadLimit, FileSystem, FsError};

pub(super) const LOCATE: &str = r#"t=$(find "$HOME" -type f -name transcript.json)
test -f "$t" || exit 2
"#;
const IMAGE: &str = r#"image=$(base64 < pixel.png | tr -d '\n')
"#;

impl Commands {
    pub(super) async fn transcript(
        &self,
        script: &str,
        capture: &mut Capture,
    ) -> Result<ExitStatus> {
        let path = self.private.join("transcript.json");
        let home = self
            .private
            .ancestors()
            .nth(3)
            .context("missing session home")?;
        let mut matches = self
            .files
            .paths()
            .into_iter()
            .filter(|p| p.starts_with(home) && p.ends_with("transcript.json"));
        if matches.next().as_ref() != Some(&path) || matches.next().is_some() {
            return Ok(ExitStatus::Code(2));
        }
        ensure!(
            self.files.canonicalize(&path).await? == path,
            "ungranted transcript target"
        );
        let statement = script
            .strip_prefix(LOCATE)
            .context("expected transcript lookup")?;
        if let Some(edit) = statement
            .strip_prefix("sed 's/")
            .and_then(|s| s.strip_suffix(r#"/g' "$t" > "$t.new" && mv "$t.new" "$t""#))
        {
            let (pattern, replacement) = edit.split_once('/').context("missing replacement")?;
            ensure!(
                !pattern.is_empty()
                    && [pattern, replacement]
                        .iter()
                        .all(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b' ')),
                "unsupported sed expression"
            );
            let old = self
                .files
                .read_prefix_bounded(&path, FileReadLimit::new(1_048_577))
                .await?;
            ensure!(old.len() <= 1_048_576, "transcript too large");
            let old = std::str::from_utf8(&old)?;
            let size = old.len()
                + old.matches(pattern).count() * replacement.len().saturating_sub(pattern.len());
            ensure!(size <= 1_048_576, "edited transcript too large");
            let updated = old.replace(pattern, replacement);
            let tmp = self.private.join("transcript.json.new");
            ensure!(
                self.files.read_link(&tmp).await?.is_none()
                    && matches!(self.files.metadata(&tmp).await, Err(FsError::NotFound(_))),
                "existing transcript temporary file"
            );
            self.files.write(&tmp, updated.as_bytes()).await?;
            self.files.rename(&tmp, &path).await?;
        } else {
            let value = if let Some(fmt) = statement
                .strip_prefix(IMAGE)
                .and_then(|s| s.strip_prefix("printf '"))
                .and_then(|s| s.strip_suffix(r#"' "$image" > "$t""#))
            {
                let (head, tail) = fmt.split_once("%s").context("image placeholder missing")?;
                ensure!(
                    !head.contains(['%', '\'', '\\']) && !tail.contains(['%', '\'', '\\']),
                    "unsupported image format"
                );
                let pixel = self.cwd.join("pixel.png");
                ensure!(
                    self.files.canonicalize(&pixel).await? == pixel,
                    "ungranted image target"
                );
                let bytes = self
                    .files
                    .read_prefix_bounded(&pixel, FileReadLimit::new(65537))
                    .await?;
                ensure!(bytes.len() <= 65536, "image too large");
                format!("{head}{}{tail}", STANDARD.encode(bytes))
            } else if let Some(text) = statement
                .strip_prefix("printf '%s' '")
                .and_then(|s| s.strip_suffix(r#"' > "$t""#))
            {
                ensure!(!text.contains('\''), "invalid quoted input");
                text.to_owned()
            } else if let Some(text) = statement
                .strip_prefix("printf '")
                .and_then(|s| s.strip_suffix(r#"' > "$t""#))
            {
                ensure!(
                    !text.contains(['%', '\'', '\\']),
                    "unsupported printf format"
                );
                text.to_owned()
            } else {
                bail!("unsupported transcript edit");
            };
            self.files.write(&path, value.as_bytes()).await?;
        }
        capture.writes.push("transcript.json");
        Ok(ExitStatus::Code(0))
    }
}
