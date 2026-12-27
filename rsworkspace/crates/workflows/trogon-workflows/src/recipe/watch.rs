use super::Bindings;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Watch {
    pub id: String,
    pub handler: String,
    pub config: Value,
    pub idle_timeout_sec: Option<u64>,
}

impl Watch {
    pub(crate) fn render(&self, bindings: &Bindings) -> Result<Value> {
        let mut config = self.config.clone();
        let fields = config.as_object_mut().context("expected watch config object")?;
        let required = |key: &str| {
            fields
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        };
        let minimum = match self.handler.as_str() {
            "command" => {
                ensure!(
                    required("command")
                        && !fields.contains_key("args")
                        && !fields["command"].as_str().is_some_and(|s| s.contains("{{")),
                    "expected static command"
                );
                10
            }
            "github-pr" => {
                ensure!(
                    (fields.contains_key("url") ^ fields.contains_key("prRef"))
                        && (required("url") || required("prRef")),
                    "expected github-pr url or prRef"
                );
                ensure!(
                    fields.keys().all(|key| matches!(
                        key.as_str(),
                        "url"
                            | "prRef"
                            | "includeOwnActivity"
                            | "ignoreAuthors"
                            | "pollIntervalSec"
                            | "commandTimeoutSec"
                    )) && fields.get("includeOwnActivity").is_none_or(Value::is_boolean)
                        && fields
                            .get("ignoreAuthors")
                            .is_none_or(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string))),
                    "invalid github-pr config"
                );
                30
            }
            _ => bail!("unsupported watch handler"),
        };
        ensure!(
            fields
                .get("pollIntervalSec")
                .is_none_or(|v| v.as_u64().is_some_and(|n| n >= minimum))
                && fields
                    .get("commandTimeoutSec")
                    .is_none_or(|v| v.as_u64().is_some_and(|n| n > 0))
                && self.idle_timeout_sec.is_none_or(|n| (1..=u32::MAX as u64).contains(&n)),
            "invalid watch timing"
        );
        for value in fields.values_mut() {
            if let Value::String(text) = value {
                *text = bindings.render(text)?;
            }
        }
        Ok(config)
    }
}
