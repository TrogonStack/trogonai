use super::Step;
use crate::constants::MAX_BYTES;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Default, Clone)]
pub(crate) struct Bindings {
    pub(crate) values: BTreeMap<String, Arc<str>>,
    pub(crate) previous: Option<Arc<str>>,
}

impl Bindings {
    pub(crate) fn resolve(&self, name: &str) -> Result<&str> {
        let name = name.trim();
        let value = match name {
            "previous.output" => self.previous.as_deref(),
            _ => {
                let key = name
                    .strip_prefix("steps.")
                    .filter(|s| s.ends_with(".output"))
                    .unwrap_or(name);
                self.values.get(key).map(AsRef::as_ref)
            }
        };
        value.with_context(|| format!("unavailable workflow binding {name}"))
    }

    pub(crate) fn render(&self, mut template: &str) -> Result<String> {
        let mut rendered = String::new();
        while let Some((prefix, tail)) = template.split_once("{{") {
            let (name, suffix) = tail.split_once("}}").context("unclosed workflow template")?;
            let value = self.resolve(name)?;
            ensure!(
                rendered.len() + prefix.len() + value.len() <= MAX_BYTES,
                "template too large"
            );
            rendered.push_str(prefix);
            rendered.push_str(value);
            template = suffix;
        }
        ensure!(rendered.len() + template.len() <= MAX_BYTES, "template too large");
        rendered.push_str(template);
        Ok(rendered)
    }

    pub(crate) fn stop(&self, condition: &str) -> Result<bool> {
        if condition.ends_with(".terminal") && !condition.contains(" contains ") {
            return Ok(self.resolve(condition)? == "true");
        }
        let (reference, needle) = condition.split_once(" contains ").context("unsupported stopWhen")?;
        let name = reference
            .strip_prefix("{{")
            .and_then(|v| v.strip_suffix("}}"))
            .context("invalid stopWhen")?;
        ensure!(
            name.trim().ends_with(".output") && !needle.trim().is_empty(),
            "invalid stopWhen"
        );
        Ok(self.resolve(name)?.contains(needle))
    }

    pub(crate) fn output(&mut self, id: &str, value: String) -> Result<()> {
        ensure!(value.len() <= MAX_BYTES, "output too large");
        let value: Arc<str> = value.into();
        self.previous = Some(value.clone());
        self.values.insert(format!("{id}.output"), value);
        Ok(())
    }

    pub(crate) fn capture(&mut self, step: &Step, output: String) -> Result<()> {
        ensure!(output.len() <= MAX_BYTES, "step output too large");
        let mut artifacts = Vec::new();
        for (name, path) in &step.artifacts {
            let path = self.render(path)?;
            ensure!(path.len() <= 4096, "artifact path too large");
            artifacts.push((format!("artifacts.{name}"), Arc::<str>::from(path)));
        }
        self.values.extend(artifacts);
        self.previous = step.capture_output.then(|| Arc::from(output));
        if let Some(value) = &self.previous {
            self.values.insert(format!("{}.output", step.id), value.clone());
        }
        Ok(())
    }
}
