//! Checks the person declares, which `run_check` runs and may reuse.
//!
//! A check is a command and the files its result depends on. Because a
//! passing result is reused while those files, the program and its arguments
//! are unchanged, the declaration is the whole of what a pass is trusted to
//! cover: an input left out is an input whose edits are not noticed. So checks
//! come only from the person's own settings. A project file cannot declare
//! one, as it cannot name a program for the runtime to start.
//!
//! ```json
//! "checks": {
//!   "format": {
//!     "description": "Checks src/lib.rs formatting.",
//!     "program": "/home/me/.rustup/toolchains/stable/bin/rustfmt",
//!     "args": ["--check", "src/lib.rs"],
//!     "inputs": ["src/lib.rs", "rustfmt.toml"],
//!     "timeout_secs": 60
//!   }
//! }
//! ```

use serde_json::Value;

use crate::settings_parse::SettingsParseError;

/// The settings key for declared checks.
pub const CHECKS_KEY: &str = "checks";

/// The most checks one file may declare.
const MAX_CHECKS: usize = 32;
/// The most inputs one check may declare.
const MAX_INPUTS: usize = 256;
/// How long a check runs when it does not say.
const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// The longest a check may say it runs.
const MAX_TIMEOUT_SECS: u64 = 600;

/// One declared check, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The name the model calls it by.
    pub name: String,
    /// What it verifies, for the model.
    pub description: String,
    /// The executable, by absolute path.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Workspace-relative files the result depends on.
    pub inputs: Vec<String>,
    /// How long it may run.
    pub timeout_secs: u64,
}

/// The checks a file declares, in the order it declares them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checks(Vec<Check>);

impl Checks {
    /// The declared checks.
    #[must_use]
    pub fn checks(&self) -> &[Check] {
        &self.0
    }

    /// Reads the value of [`CHECKS_KEY`].
    ///
    /// # Errors
    ///
    /// A value of the wrong shape, a program that is not an absolute path, or
    /// an input that could leave the workspace.
    pub fn parse(value: &Value) -> Result<Self, SettingsParseError> {
        let object = value.as_object().ok_or_else(|| wrong("an object of named checks"))?;
        if object.len() > MAX_CHECKS {
            return Err(wrong("at most 32 checks"));
        }
        object
            .iter()
            .map(|(name, check)| parse_check(name, check))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
}

fn parse_check(name: &str, value: &Value) -> Result<Check, SettingsParseError> {
    let valid_name = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !valid_name {
        return Err(wrong("checks named by 1-64 ASCII letters, digits, `-` or `_`"));
    }
    let object = value.as_object().ok_or_else(|| wrong("an object for each check"))?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "description" | "program" | "args" | "inputs" | "timeout_secs"
        ) {
            return Err(SettingsParseError::UnknownValue {
                key: CHECKS_KEY,
                expected: "description, program, args, inputs or timeout_secs",
            });
        }
    }
    let program = object
        .get("program")
        .and_then(Value::as_str)
        .filter(|program| program.starts_with('/') && !program.contains('\0'))
        .ok_or_else(|| wrong("a check with an absolute `program` path"))?
        .to_owned();
    let description = match object.get("description") {
        None => format!("Runs {program}."),
        Some(value) => value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| wrong("a check whose `description` is a non-empty string"))?
            .to_owned(),
    };
    let args = strings(object.get("args"), "a check whose `args` are strings")?;
    let inputs = strings(object.get("inputs"), "a check whose `inputs` are paths")?;
    if inputs.is_empty() || inputs.len() > MAX_INPUTS {
        return Err(wrong("a check with 1-256 `inputs`"));
    }
    if !inputs.iter().all(|input| contained(input)) {
        return Err(wrong("a check whose `inputs` are relative paths inside the workspace"));
    }
    let timeout_secs = match object.get("timeout_secs") {
        None => DEFAULT_TIMEOUT_SECS,
        Some(value) => value
            .as_u64()
            .filter(|secs| (1..=MAX_TIMEOUT_SECS).contains(secs))
            .ok_or_else(|| wrong("a check whose `timeout_secs` is 1-600"))?,
    };
    Ok(Check {
        name: name.to_owned(),
        description,
        program,
        args,
        inputs,
        timeout_secs,
    })
}

fn contained(input: &str) -> bool {
    !input.is_empty()
        && !input.starts_with('/')
        && !input.contains('\0')
        && input
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn strings(value: Option<&Value>, expected: &'static str) -> Result<Vec<String>, SettingsParseError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(|| wrong(expected))?
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|text| !text.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| wrong(expected))
        })
        .collect()
}

fn wrong(expected: &'static str) -> SettingsParseError {
    SettingsParseError::WrongType {
        key: CHECKS_KEY,
        expected,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_declared_check_is_read_with_its_defaults() {
        let checks = Checks::parse(&json!({
            "format": {"program": "/bin/rustfmt", "args": ["--check", "a.rs"], "inputs": ["a.rs"]}
        }))
        .expect("valid");
        let check = &checks.checks()[0];
        assert_eq!(check.name, "format");
        assert_eq!(check.description, "Runs /bin/rustfmt.");
        assert_eq!(check.args, ["--check", "a.rs"]);
        assert_eq!(check.timeout_secs, 120);
    }

    #[test]
    fn a_check_that_could_cover_less_than_it_claims_is_refused() {
        for declaration in [
            json!({"program": "rustfmt", "inputs": ["a.rs"]}),
            json!({"program": "/bin/rustfmt"}),
            json!({"program": "/bin/rustfmt", "inputs": []}),
            json!({"program": "/bin/rustfmt", "inputs": ["../a.rs"]}),
            json!({"program": "/bin/rustfmt", "inputs": ["/etc/a.rs"]}),
            json!({"program": "/bin/rustfmt", "inputs": ["./a.rs"]}),
            json!({"program": "/bin/rustfmt", "inputs": ["a.rs"], "timeout_secs": 0}),
            json!({"program": "/bin/rustfmt", "inputs": ["a.rs"], "cwd": "src"}),
            json!({"program": "/bin/rustfmt", "inputs": ["a.rs"], "env": {"A": "1"}}),
        ] {
            assert!(Checks::parse(&json!({"format": declaration})).is_err(), "{declaration}");
        }
        assert!(Checks::parse(&json!({"a/b": {"program": "/x", "inputs": ["a"]}})).is_err());
        assert!(Checks::parse(&json!(["format"])).is_err());
    }
}
