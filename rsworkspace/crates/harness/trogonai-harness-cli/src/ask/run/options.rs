//! Parses `trogonai-agent ask`'s command line and reads a prompt from stdin when the
//! command line does not supply one.

mod constants;

use std::io::{IsTerminal, Read};

use trogonai_harness_session::store_types::ResumeTarget;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ProviderOrder, ProviderRoutingOverride, SessionId};

use super::{AskOptions, STDIN_PROMPT_RESOURCE_BYTE_LIMIT, StdinSource};
use crate::json_object::{object, to_json};
pub(crate) use constants::PERMISSIONS_FILE_BYTE_LIMIT;
use trogonai_harness_agent::startup_state::RunRoute;
use trogonai_harness_contracts::permission::PermissionMode;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AskOptionsError {
    /// A flag was repeated, conflicted with another, had a bad value, or an
    /// unknown `-` argument was given. The message names the flag.
    #[error("InvalidAskArgs")]
    InvalidAskArgs(String),
    /// No prompt was given on the command line, and none could be read from
    /// stdin either.
    #[error("MissingPrompt")]
    MissingPrompt,
    /// `--image`, `--system` or `--timeout` was the last argument, so it had no
    /// value. The message names the flag. Its name is `MissingPrompt`, the name
    /// a JSON result has always reported for this case.
    #[error("MissingPrompt")]
    MissingFlagValue(String),
    /// The assembled prompt contains a NUL byte or is not valid UTF-8.
    #[error("InvalidPromptText")]
    InvalidPromptText,
    /// `--no-save` was given together with a resume target.
    #[error("NoSaveResumeConflict")]
    NoSaveResumeConflict,
    /// The prompt read from stdin is larger than
    /// [`STDIN_PROMPT_RESOURCE_BYTE_LIMIT`].
    #[error("PromptResourceLimitExceeded")]
    PromptResourceLimitExceeded,
    /// Reading stdin failed for a reason other than the size limit.
    #[error("PromptInputReadFailed")]
    PromptInputReadFailed,
    /// A `--permissions-file` could not be read, or is larger than
    /// [`PERMISSIONS_FILE_BYTE_LIMIT`].
    #[error("PermissionsFileReadFailed")]
    PermissionsFileReadFailed,
    /// A `--permissions-file` is not the JSON a settings `permission` value is.
    #[error("InvalidPermissionsFile")]
    InvalidPermissionsFile,
}

/// One place `trogonai-agent ask` was told a rule for this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunRuleSource {
    /// `--allow` or `--deny`, already parsed.
    Inline(trogonai_harness_permissions::PermissionRule),
    /// `--permissions-file`, read only by the full parse.
    File(std::path::PathBuf),
}

/// Parses `PERMISSION[:PATTERN]` into a rule with `action`.
///
/// The permission is a category such as `bash` or `edit`, or a tool name such
/// as `write_file`, exactly as a settings `permission` key is; no pattern
/// covers every target. The split is at the first `:` because a permission
/// name never holds one, while a pattern (a URL, a command) may.
fn inline_rule(
    flag: &str,
    raw: &str,
    action: trogonai_harness_contracts::PermissionAction,
) -> Result<RunRuleSource, AskOptionsError> {
    let (permission, pattern) = match raw.split_once(':') {
        Some((permission, pattern)) => (permission.trim(), pattern.trim()),
        None => (raw.trim(), "*"),
    };
    if permission.is_empty() || pattern.is_empty() {
        return Err(invalid(format!("{flag}: expected PERMISSION[:PATTERN]")));
    }
    Ok(RunRuleSource::Inline(
        trogonai_harness_permissions::PermissionRule::new(permission, pattern, action),
    ))
}

/// Reads every source into rules, keeping the order they were given in.
fn resolve_rule_sources(
    sources: &[RunRuleSource],
) -> Result<Vec<trogonai_harness_permissions::PermissionRule>, AskOptionsError> {
    let mut rules = Vec::new();
    for source in sources {
        match source {
            RunRuleSource::Inline(rule) => rules.push(rule.clone()),
            RunRuleSource::File(path) => rules.extend(read_permissions_file(path)?),
        }
    }
    Ok(rules)
}

/// Reads a `--permissions-file` through the same parser a settings file's
/// `permission` value goes through, so the two can never disagree on a rule.
fn read_permissions_file(
    path: &std::path::Path,
) -> Result<Vec<trogonai_harness_permissions::PermissionRule>, AskOptionsError> {
    let file = std::fs::File::open(path).map_err(|_| AskOptionsError::PermissionsFileReadFailed)?;
    let mut bytes = Vec::new();
    file.take(PERMISSIONS_FILE_BYTE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AskOptionsError::PermissionsFileReadFailed)?;
    if bytes.len() as u64 > PERMISSIONS_FILE_BYTE_LIMIT {
        return Err(AskOptionsError::PermissionsFileReadFailed);
    }
    permission_rules_from_json(&bytes)
}

/// The rules a `--permissions-file`'s bytes state.
fn permission_rules_from_json(
    bytes: &[u8],
) -> Result<Vec<trogonai_harness_permissions::PermissionRule>, AskOptionsError> {
    let permission: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| AskOptionsError::InvalidPermissionsFile)?;
    let settings = trogonai_harness_config::SettingsReader::new(trogonai_harness_config::SettingsLayer::Profile)
        .read(&object([("permission", to_json(&permission))]))
        .map_err(|_| AskOptionsError::InvalidPermissionsFile)?;
    Ok(settings
        .permission_rules
        .map(|rules| rules.rules().to_vec())
        .unwrap_or_default())
}

/// The order one `--provider-order` value names; a blank list names nobody and
/// is refused like a malformed one.
fn provider_order(raw: &str) -> Result<ProviderOrder, AskOptionsError> {
    ProviderOrder::parse_list(raw)
        .ok()
        .flatten()
        .ok_or_else(|| invalid("--provider-order: expected a comma-separated list of provider names"))
}

/// Why `trogonai-agent ask`'s arguments were refused, and the JSON format the
/// error must be reported in (`None` for text).
#[derive(Debug)]
pub(crate) struct RefusedAskOptions {
    pub(crate) error: AskOptionsError,
    pub(crate) json_format: Option<OutputFormat>,
}

/// Parses `trogonai-agent ask`'s arguments, reading the prompt from `stdin` when none of them supply one.
///
/// A refusal found once the flags are read is reported in the format those
/// flags chose, so a `--` given as a flag's value cannot hide `--json`. Only
/// when the flags themselves are refused does the format come from
/// [`json_format_flag`], since the parse stopped before reaching every flag.
pub(crate) fn parse_options_with_stdin(args: &[String], stdin: StdinSource) -> Result<AskOptions, RefusedAskOptions> {
    let (opts, prompt_parts) = parse_flags(args).map_err(|error| RefusedAskOptions {
        error,
        json_format: json_format_flag(args),
    })?;
    let json_format = parsed_json_format(&opts);
    complete_options(opts, &prompt_parts, stdin).map_err(|error| RefusedAskOptions { error, json_format })
}

/// The JSON format parsed flags chose, or `None` for text.
fn parsed_json_format(opts: &AskOptions) -> Option<OutputFormat> {
    match (opts.stream_events, opts.json_output) {
        (true, _) => Some(OutputFormat::StreamJson),
        (false, true) => Some(OutputFormat::Json),
        (false, false) => None,
    }
}

/// Fills in the prompt and permission rules once the flags are parsed.
fn complete_options(
    mut opts: AskOptions,
    prompt_parts: &[&str],
    stdin: StdinSource,
) -> Result<AskOptions, AskOptionsError> {
    opts.prompt = if opts.continue_recovery {
        if opts.resume_target.is_none() || opts.no_save || !prompt_parts.is_empty() || !opts.image_paths.is_empty() {
            return Err(invalid(
                "--continue-recovery needs --resume or --resume-id, and no prompt, --image or --no-save",
            ));
        }
        String::new()
    } else if !prompt_parts.is_empty() {
        prompt_from_arguments(prompt_parts)?
    } else {
        read_prompt_from_stdin_source(stdin)?
    };

    if !trogonai_harness_text::is_model_safe(opts.prompt.as_bytes()) {
        return Err(AskOptionsError::InvalidPromptText);
    }
    if opts.no_save && opts.resume_target.is_some() {
        return Err(AskOptionsError::NoSaveResumeConflict);
    }
    opts.permission_rules = resolve_rule_sources(&opts.permission_rule_sources)?;

    Ok(opts)
}

/// The provider and model `trogonai-agent ask`'s command line asks for, read without
/// touching stdin so startup can select through them before the prompt is
/// read. Arguments the full parse would refuse ask for nothing.
pub(crate) fn run_route(args: &[String]) -> RunRoute {
    let Ok((opts, _)) = parse_flags(args) else {
        return RunRoute::saved();
    };
    let mut route = RunRoute::saved();
    if let Some(provider) = opts.provider_override {
        route = route.on_provider(provider);
    }
    if let Some(model) = opts
        .model_override
        .and_then(|model| trogonai_harness_types::ModelId::new(model).ok())
    {
        route = route.with_model(model);
    }
    route
}

fn parse_flags(args: &[String]) -> Result<(AskOptions, Vec<&str>), AskOptionsError> {
    let mut opts = AskOptions {
        offered_tools: super::offered_tools::OfferedTools::unattended(),
        provider_override: None,
        run_settings: trogonai_harness_config::settings_registry::RunSettings::default(),
        service_tier_override: None,
        prompt: String::new(),
        resume_target: None,
        permission_override: None,
        model_override: None,
        effort_override: None,
        fast_override: None,
        provider_routing: ProviderRoutingOverride::default(),
        image_paths: Vec::new(),
        images: Vec::new(),
        system_prompt_override: None,
        json_output: false,
        stream_events: false,
        max_duration: None,
        permission_rule_sources: Vec::new(),
        permission_rules: Vec::new(),
        contract_path: None,
        prompt_permissions: false,
        timeout_ms: None,
        quiet: false,
        verbose: false,
        no_save: false,
        no_color: false,
        continue_recovery: false,
    };

    let mut prompt_parts: Vec<&str> = Vec::new();
    let mut output_format: Option<OutputFormat> = None;
    // The flag that set `permission_override`, so a conflict can name both flags.
    let mut permission_flag: &str = "";
    let mut options_ended = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if options_ended {
            prompt_parts.push(arg);
        } else if arg == "--" {
            options_ended = true;
        } else if arg == "--config" || arg.starts_with("--config=") {
            let value = if let Some(value) = arg.strip_prefix("--config=") {
                value
            } else {
                i += 1;
                args.get(i).ok_or_else(|| needs_value("--config"))?
            };
            // The value is not echoed: a preference can hold a credential.
            opts.run_settings
                .push_assignment(value)
                .map_err(|_| invalid("--config: expected KEY=VALUE naming a preference this run can set"))?;
        } else if arg == "--provider" || arg.starts_with("--provider=") {
            let value = if let Some(value) = arg.strip_prefix("--provider=") {
                value
            } else {
                i += 1;
                args.get(i).ok_or_else(|| needs_value("--provider"))?
            };
            opts.provider_override = Some(
                trogonai_harness_types::ProviderId::parse(value)
                    .ok_or_else(|| invalid(format!("--provider: {value:?} is not a provider name")))?,
            );
        } else if arg == "--permission-mode" || arg.starts_with("--permission-mode=") || arg == "--full-access" {
            let value = if arg == "--full-access" {
                "full-access"
            } else if let Some(value) = arg.strip_prefix("--permission-mode=") {
                value
            } else {
                i += 1;
                args.get(i).ok_or_else(|| needs_value("--permission-mode"))?
            };
            let mode = PermissionMode::parse(value).ok_or_else(|| {
                invalid(format!(
                    "--permission-mode: expected ask, auto or full-access, got {value:?}"
                ))
            })?;
            if opts.permission_override.is_some_and(|current| current != mode) {
                return Err(conflict(permission_flag, flag_name(arg)));
            }
            opts.permission_override = Some(mode);
            permission_flag = flag_name(arg);
        } else if arg == "--auto" {
            if opts.permission_override.is_some() {
                return Err(conflict(permission_flag, arg));
            }
            opts.permission_override = Some(PermissionMode::Auto);
            permission_flag = arg;
        } else if arg == "--yolo" {
            if opts.permission_override.is_some() {
                return Err(conflict(permission_flag, arg));
            }
            opts.permission_override = Some(PermissionMode::Yolo);
            permission_flag = arg;
        } else if let Some(value) = arg.strip_prefix("--model=") {
            let model = value.trim_matches([' ', '\t', '\r', '\n']);
            if model.is_empty() {
                return Err(needs_value("--model"));
            }
            opts.model_override = Some(model.to_owned());
        } else if let Some(value) = arg.strip_prefix("--effort=") {
            opts.effort_override = Some(effort(value)?);
        } else if arg == "--model" {
            i += 1;
            let model = args
                .get(i)
                .ok_or_else(|| needs_value("--model"))?
                .trim_matches([' ', '\t', '\r', '\n']);
            if model.is_empty() {
                return Err(needs_value("--model"));
            }
            opts.model_override = Some(model.to_owned());
        } else if arg == "--effort" {
            i += 1;
            let value = args.get(i).ok_or_else(|| needs_value("--effort"))?;
            opts.effort_override = Some(effort(value)?);
        } else if arg == "--ultrafast" || arg == "--no-ultrafast" {
            let tier = trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(arg == "--ultrafast");
            if opts.service_tier_override.is_some_and(|current| current != tier) {
                return Err(invalid(format!(
                    "{arg} conflicts with an earlier --ultrafast, --no-ultrafast or --fast"
                )));
            }
            opts.service_tier_override = Some(tier);
            if tier.enabled() {
                opts.fast_override = Some(false);
            }
        } else if arg == "--fast" || arg == "--no-fast" {
            let enabled = arg == "--fast";
            if opts.fast_override.is_some_and(|current| current != enabled) {
                return Err(invalid(format!(
                    "{arg} conflicts with an earlier --fast, --no-fast or --ultrafast"
                )));
            }
            opts.fast_override = Some(enabled);
            if enabled {
                opts.service_tier_override = Some(trogonai_harness_types::service_tier::ServiceTierPreference::Off);
            }
        } else if arg == "--provider-order" {
            i += 1;
            let raw = args.get(i).ok_or_else(|| needs_value("--provider-order"))?;
            opts.provider_routing.set_order(provider_order(raw)?);
        } else if let Some(raw) = arg.strip_prefix("--provider-order=") {
            opts.provider_routing.set_order(provider_order(raw)?);
        } else if arg == "--provider-strict" || arg == "--no-provider-strict" {
            opts.provider_routing
                .set_strict(arg == "--provider-strict")
                .map_err(|_| conflict("--provider-strict", "--no-provider-strict"))?;
        } else if arg == "--resume" || arg == "--resume-id" {
            if opts.resume_target.is_some() {
                return Err(invalid("--resume or --resume-id can be given only once"));
            }
            let exact_id = arg == "--resume-id";
            i += 1;
            let raw = args
                .get(i)
                .ok_or_else(|| invalid(format!("{arg} needs a session id")))?;
            let target = raw.trim();
            if target.is_empty() {
                return Err(invalid(format!("{arg} needs a session id")));
            }
            opts.resume_target = Some(if !exact_id && target == "last" {
                ResumeTarget::Last
            } else {
                ResumeTarget::Id(
                    SessionId::new(target).map_err(|_| invalid(format!("{arg}: {target:?} is not a session id")))?,
                )
            });
        } else if arg == "--image" {
            i += 1;
            let path = args
                .get(i)
                .ok_or_else(|| AskOptionsError::MissingFlagValue("--image needs a path".to_owned()))?;
            opts.image_paths.push(std::path::PathBuf::from(path.as_str()));
        } else if arg == "--system" {
            i += 1;
            let value = args
                .get(i)
                .ok_or_else(|| AskOptionsError::MissingFlagValue("--system needs the system prompt text".to_owned()))?;
            opts.system_prompt_override = Some(value.clone());
        } else if arg == "--json" {
            if output_format.is_some_and(|format| format != OutputFormat::Json) {
                return Err(invalid("--json conflicts with an earlier --output-format"));
            }
            opts.json_output = true;
        } else if arg == "--output-format" || arg.starts_with("--output-format=") {
            let raw = match arg.strip_prefix("--output-format=") {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i).ok_or_else(|| needs_value("--output-format"))?.as_str()
                }
            };
            let format = OutputFormat::parse(raw).ok_or_else(|| {
                invalid(format!(
                    "--output-format: expected text, json or stream-json, got {raw:?}"
                ))
            })?;
            if output_format.is_some_and(|current| current != format)
                || (opts.json_output && format != OutputFormat::Json && output_format.is_none())
            {
                return Err(invalid(format!(
                    "--output-format {raw} conflicts with an earlier --json or --output-format"
                )));
            }
            output_format = Some(format);
            opts.json_output = format != OutputFormat::Text;
            opts.stream_events = format == OutputFormat::StreamJson;
        } else if let Some((flag, action)) = [
            ("--allow", trogonai_harness_contracts::PermissionAction::Allow),
            ("--deny", trogonai_harness_contracts::PermissionAction::Deny),
        ]
        .into_iter()
        .find(|(flag, _)| arg == *flag || arg.starts_with(&format!("{flag}=")))
        {
            let raw = match arg.strip_prefix(&format!("{flag}=")) {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i).ok_or_else(|| needs_value(flag))?.as_str()
                }
            };
            opts.permission_rule_sources.push(inline_rule(flag, raw, action)?);
        } else if arg == "--permissions-file" || arg.starts_with("--permissions-file=") {
            let raw = match arg.strip_prefix("--permissions-file=") {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i).ok_or_else(|| needs_path("--permissions-file"))?.as_str()
                }
            };
            if raw.is_empty() {
                return Err(needs_path("--permissions-file"));
            }
            opts.permission_rule_sources
                .push(RunRuleSource::File(std::path::PathBuf::from(raw)));
        } else if arg == "--contract" || arg.starts_with("--contract=") {
            let raw = match arg.strip_prefix("--contract=") {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i).ok_or_else(|| needs_path("--contract"))?.as_str()
                }
            };
            if raw.is_empty() {
                return Err(needs_path("--contract"));
            }
            // One run is held to one contract; a second would leave it unclear
            // which definition of done the run was judged against.
            if opts.contract_path.is_some() {
                return Err(invalid("--contract can be given only once"));
            }
            opts.contract_path = Some(std::path::PathBuf::from(raw));
        } else if arg == "--prompt-permissions" {
            opts.prompt_permissions = true;
        } else if arg == "--timeout" || arg.starts_with("--timeout=") {
            let value = match arg.strip_prefix("--timeout=") {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i)
                        .ok_or_else(|| AskOptionsError::MissingFlagValue(seconds_expected("--timeout", None)))?
                        .as_str()
                }
            };
            opts.timeout_ms = Some(
                parse_timeout_ms(value)
                    .filter(|ms| *ms > 0)
                    .ok_or_else(|| invalid(seconds_expected("--timeout", Some(value))))?,
            );
        } else if arg == "--max-duration" || arg.starts_with("--max-duration=") {
            let value = match arg.strip_prefix("--max-duration=") {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i)
                        .ok_or_else(|| invalid(seconds_expected("--max-duration", None)))?
                        .as_str()
                }
            };
            opts.max_duration = Some(
                value
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .map(std::time::Duration::from_secs)
                    .ok_or_else(|| invalid(seconds_expected("--max-duration", Some(value))))?,
            );
        } else if arg == "--tools" || arg.starts_with("--tools=") {
            let value = match arg.strip_prefix("--tools=") {
                Some(value) => value,
                None => {
                    i += 1;
                    args.get(i).ok_or_else(|| needs_value("--tools"))?.as_str()
                }
            };
            opts.offered_tools = super::offered_tools::OfferedTools::parse(value).map_err(|_| {
                invalid(format!(
                    "--tools: expected all, or a comma-separated list of +name and -name, got {value:?}"
                ))
            })?;
        } else if arg == "--quiet" {
            opts.quiet = true;
        } else if arg == "--verbose" {
            // Accepted so a script that passes it is not refused, but it
            // changes nothing, so the `ask` help leaves it out on purpose
            // (see `every_flag_ask_parses_is_in_its_help`).
            opts.verbose = true;
        } else if arg == "--no-save" {
            opts.no_save = true;
        } else if arg == "--no-color" {
            opts.no_color = true;
        } else if arg == "--continue-recovery" {
            if opts.continue_recovery {
                return Err(invalid("--continue-recovery can be given only once"));
            }
            opts.continue_recovery = true;
        } else if arg.len() > 1 && arg.starts_with('-') {
            // Only the name: whatever follows `=` may be a credential.
            return Err(invalid(format!("unknown flag {}", flag_name(arg))));
        } else {
            prompt_parts.push(arg);
        }
        i += 1;
    }
    Ok((opts, prompt_parts))
}

/// A usage error with `message`, which names the flag that was wrong.
fn invalid(message: impl Into<String>) -> AskOptionsError {
    AskOptionsError::InvalidAskArgs(message.into())
}

/// `flag` was given with no value after it.
fn needs_value(flag: &str) -> AskOptionsError {
    invalid(format!("{flag} needs a value"))
}

/// `flag`, which names a file, was given with no path or an empty one.
fn needs_path(flag: &str) -> AskOptionsError {
    invalid(format!("{flag} needs a path"))
}

/// `earlier` and `later` were both given, and they ask for different things.
fn conflict(earlier: &str, later: &str) -> AskOptionsError {
    if earlier == later {
        return invalid(format!("{later} can be given only once"));
    }
    invalid(format!("{earlier} and {later} cannot be used together"))
}

/// What a whole-seconds flag expects, with the value it got when there was one.
fn seconds_expected(flag: &str, got: Option<&str>) -> String {
    match got {
        Some(value) => format!("{flag}: expected a whole number of seconds above 0, got {value:?}"),
        None => format!("{flag} needs a whole number of seconds above 0"),
    }
}

/// The reasoning effort one `--effort` value names.
fn effort(value: &str) -> Result<ReasoningEffort, AskOptionsError> {
    value
        .parse::<ReasoningEffort>()
        .map_err(|_| invalid(format!("--effort: {value:?} is not an effort level")))
}

/// The flag part of `--name=value`, or the whole argument when it has no `=`.
fn flag_name(arg: &str) -> &str {
    arg.split_once('=').map_or(arg, |(name, _)| name)
}

/// What `--output-format` names: the default text stream, one JSON result at
/// the end, or one observation envelope per line followed by that result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

impl OutputFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "stream-json" => Some(Self::StreamJson),
            _ => None,
        }
    }
}

/// The JSON format the command line asks for, ignoring anything after a
/// literal `--`, so a parse failure can still answer in the shape asked for.
pub(crate) fn json_format_flag(args: &[String]) -> Option<OutputFormat> {
    let mut found = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        let format = if arg == "--json" {
            Some(OutputFormat::Json)
        } else if arg == "--output-format" {
            iter.next().and_then(|value| OutputFormat::parse(value))
        } else {
            arg.strip_prefix("--output-format=").and_then(OutputFormat::parse)
        };
        match format {
            Some(OutputFormat::Text) => found = None,
            Some(format) => found = Some(format),
            None => {}
        }
    }
    found
}

/// Whether `--json` or a JSON `--output-format` was given, ignoring anything
/// after a literal `--`.
pub(crate) fn has_json_flag(args: &[String]) -> bool {
    json_format_flag(args).is_some()
}

/// Parses a `--timeout` value, given in whole seconds, into milliseconds.
pub(crate) fn parse_timeout_ms(raw: &str) -> Option<usize> {
    let seconds: usize = raw.parse().ok()?;
    seconds.checked_mul(1000)
}

/// Joins positional prompt words with single spaces.
fn join_prompt_slices(parts: &[&str]) -> String {
    parts.join(" ")
}

/// The prompt the command line supplies, refused when it is only whitespace so a blank
/// argument (`""`, spaces, tabs, newlines) is a missing prompt, exactly as blank stdin is.
fn prompt_from_arguments(parts: &[&str]) -> Result<String, AskOptionsError> {
    let prompt = join_prompt_slices(parts);
    if prompt.trim().is_empty() {
        return Err(AskOptionsError::MissingPrompt);
    }
    Ok(prompt)
}

/// Reads the prompt from `stdin` when the command line supplied none.
fn read_prompt_from_stdin_source(stdin: StdinSource) -> Result<String, AskOptionsError> {
    read_prompt_from_stdin_source_with_limit(stdin, STDIN_PROMPT_RESOURCE_BYTE_LIMIT)
}

fn read_prompt_from_stdin_source_with_limit(
    stdin: StdinSource,
    resource_byte_limit: usize,
) -> Result<String, AskOptionsError> {
    let input = match stdin {
        StdinSource::Real => {
            if std::io::stdin().is_terminal() {
                return Err(AskOptionsError::MissingPrompt);
            }
            read_prompt_from_stdin(resource_byte_limit)?
        }
        StdinSource::Tty => return Err(AskOptionsError::MissingPrompt),
        StdinSource::Bytes(bytes) => {
            if bytes.len() > resource_byte_limit {
                return Err(AskOptionsError::PromptResourceLimitExceeded);
            }
            String::from_utf8(bytes).map_err(|_| AskOptionsError::PromptInputReadFailed)?
        }
        StdinSource::ReadError => return Err(AskOptionsError::PromptInputReadFailed),
    };

    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AskOptionsError::MissingPrompt);
    }
    if trimmed.len() == input.len() {
        return Ok(input);
    }
    Ok(trimmed.to_string())
}

/// Reads the real process stdin.
fn read_prompt_from_stdin(resource_byte_limit: usize) -> Result<String, AskOptionsError> {
    read_prompt_from_reader(&mut std::io::stdin(), resource_byte_limit)
}

/// Reads up to `resource_byte_limit` bytes plus one, so a stream that is too long is detected rather than silently truncated.
fn read_prompt_from_reader<R: Read>(reader: &mut R, resource_byte_limit: usize) -> Result<String, AskOptionsError> {
    let detection_limit = resource_byte_limit
        .checked_add(1)
        .ok_or(AskOptionsError::PromptResourceLimitExceeded)?;
    let mut buf = Vec::new();
    reader
        .take(detection_limit as u64)
        .read_to_end(&mut buf)
        .map_err(|_| AskOptionsError::PromptInputReadFailed)?;
    if buf.len() > resource_byte_limit {
        return Err(AskOptionsError::PromptResourceLimitExceeded);
    }
    String::from_utf8(buf).map_err(|_| AskOptionsError::PromptInputReadFailed)
}

#[cfg(test)]
mod tests;
