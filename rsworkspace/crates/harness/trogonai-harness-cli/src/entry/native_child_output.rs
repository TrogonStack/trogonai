//! Operator-selected validation and retained evidence stay outside agent sessions.

mod constants;

use std::collections::BTreeMap;
use std::io::{self, BufRead as _, IsTerminal as _, Read as _, Write as _};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::json_object::{object, to_json};
use constants::{
    DEFAULT_REVIEW_BYTES, MAX_ARGUMENT_BYTES, MAX_ARGUMENTS, MAX_CONFIRMATION_BYTES, MAX_REVIEW_BYTES,
    MAX_TERMINAL_REVIEW_BYTES, OPERATION_TIME, USAGE, VALIDATION_TIME,
};
use serde_json::Value;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Command, ExitStatus};
use trogonai_harness_host_native::child_output::durable::{
    ChildOutputId, ChildOutputRegistry, HostValidationPolicyId, OutputReceipt, OutputRegistryError,
    OutputRegistryLimits, RetainedChildOutput,
};
use trogonai_harness_host_native::child_output::{
    CaptureRequest, ChildOutputError, ChildOutputLimits, GitRevision, NativeChildOutputs,
};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
use trogonai_harness_text::base64;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Usage(&'static str),
    #[error("registry must be an existing private directory owned by the current user")]
    RegistryPath,
    #[error("validation executable could not be resolved to a regular absolute program")]
    Program,
    #[error(transparent)]
    Capture(#[from] ChildOutputError),
    #[error(transparent)]
    Registry(#[from] OutputRegistryError),
    #[error("child output could not be written to the selected output stream")]
    Output,
    #[error("applying child output requires terminal input and output")]
    TerminalRequired,
    #[error("complete retained evidence exceeds the terminal review budget")]
    ReviewLimit,
    #[error("child output was not confirmed")]
    ConfirmationRefused,
    #[error("operator confirmation could not be read")]
    Input,
}

impl Error {
    const fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            _ => 1,
        }
    }

    const fn code(&self) -> &'static str {
        match self {
            Self::Usage(_) => "invalid_arguments",
            Self::RegistryPath => "unsafe_registry",
            Self::Program => "invalid_validation_program",
            Self::Capture(_) => "capture_refused",
            Self::Registry(_) => "registry_refused",
            Self::Output => "output_unavailable",
            Self::TerminalRequired => "terminal_required",
            Self::ReviewLimit => "complete_review_required",
            Self::ConfirmationRefused => "confirmation_refused",
            Self::Input => "confirmation_unavailable",
        }
    }
}

struct AbsolutePath(PathBuf);

impl AbsolutePath {
    pub fn parse(value: &str) -> Result<Self, Error> {
        if value.len() > 4096
            || value.chars().any(char::is_control)
            || !Path::new(value).is_absolute()
            || value.split('/').any(|part| matches!(part, "." | ".."))
        {
            return Err(Error::Usage(
                "paths must be absolute and contain no traversal or control characters",
            ));
        }
        Ok(Self(PathBuf::from(value)))
    }
}

struct CaptureArgs {
    registry: AbsolutePath,
    id: ChildOutputId,
    parent: AbsolutePath,
    child: AbsolutePath,
    base: GitRevision,
    policy: HostValidationPolicyId,
    program: AbsolutePath,
    arguments: Vec<String>,
}

struct ReviewArgs {
    registry: AbsolutePath,
    id: ChildOutputId,
    bytes: NonZeroUsize,
}

struct ApplyArgs {
    registry: AbsolutePath,
    id: ChildOutputId,
    parent: AbsolutePath,
}

enum Operation {
    Capture(CaptureArgs),
    Review(ReviewArgs),
    Apply(ApplyArgs),
    Help,
}

pub struct Request {
    operation: Operation,
    json: bool,
}

struct Options<'a> {
    values: BTreeMap<&'a str, &'a str>,
    json: bool,
}

impl<'a> Options<'a> {
    pub fn parse(args: &'a [String], allowed: &[&str]) -> Result<Self, Error> {
        let mut values = BTreeMap::new();
        let mut json = false;
        let mut index = 0;
        while let Some(argument) = args.get(index) {
            if argument == "--json" {
                if json {
                    return Err(Error::Usage("duplicate child-output option"));
                }
                json = true;
                index += 1;
                continue;
            }
            let (name, value) = match argument.split_once('=') {
                Some(pair) => pair,
                None => {
                    index += 1;
                    let value = args
                        .get(index)
                        .ok_or(Error::Usage("missing child-output option value"))?;
                    (argument.as_str(), value.as_str())
                }
            };
            if !allowed.contains(&name) || value.is_empty() || values.insert(name, value).is_some() {
                return Err(Error::Usage("unknown, empty or duplicate child-output option"));
            }
            index += 1;
        }
        Ok(Self { values, json })
    }

    fn required(&self, name: &str) -> Result<&'a str, Error> {
        self.values
            .get(name)
            .copied()
            .ok_or(Error::Usage("missing required child-output option"))
    }
}

pub fn parse(args: &[String]) -> Result<Request, Error> {
    if args.len() > MAX_ARGUMENTS
        || args
            .iter()
            .try_fold(0_usize, |total, arg| total.checked_add(arg.len()))
            .is_none_or(|bytes| bytes > MAX_ARGUMENT_BYTES)
    {
        return Err(Error::Usage("child-output arguments exceed the admitted bound"));
    }
    if args.is_empty() || args == ["--help"] || args == ["-h"] {
        return Ok(Request {
            operation: Operation::Help,
            json: false,
        });
    }
    let (name, args) = args
        .split_first()
        .ok_or(Error::Usage("missing child-output operation"))?;
    match name.as_str() {
        "capture" => {
            let separator = args
                .iter()
                .position(|arg| arg == "--")
                .ok_or(Error::Usage("capture requires an absolute validation program after --"))?;
            let options = Options::parse(
                &args[..separator],
                &[
                    "--registry",
                    "--id",
                    "--parent",
                    "--child",
                    "--base",
                    "--validation-policy",
                ],
            )?;
            let (program, arguments) = args[separator + 1..]
                .split_first()
                .ok_or(Error::Usage("capture requires an absolute validation program after --"))?;
            let revision = options.required("--base")?;
            if !matches!(revision.len(), 40 | 64)
                || !revision
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(Error::Usage(
                    "base must be a complete lowercase hexadecimal commit identity",
                ));
            }
            let operation = Operation::Capture(CaptureArgs {
                registry: AbsolutePath::parse(options.required("--registry")?)?,
                id: ChildOutputId::new(options.required("--id")?)
                    .map_err(|_| Error::Usage("invalid output identity"))?,
                parent: AbsolutePath::parse(options.required("--parent")?)?,
                child: AbsolutePath::parse(options.required("--child")?)?,
                base: GitRevision::expected(revision),
                policy: HostValidationPolicyId::new(options.required("--validation-policy")?)
                    .map_err(|_| Error::Usage("invalid validation policy identity"))?,
                program: AbsolutePath::parse(program)?,
                arguments: arguments.to_vec(),
            });
            Ok(Request {
                operation,
                json: options.json,
            })
        }
        "review" => {
            let options = Options::parse(args, &["--registry", "--id", "--max-bytes"])?;
            let bytes = options
                .values
                .get("--max-bytes")
                .map_or(Ok(DEFAULT_REVIEW_BYTES), |value| value.parse::<usize>())
                .ok()
                .filter(|bytes| *bytes <= MAX_REVIEW_BYTES)
                .and_then(NonZeroUsize::new)
                .ok_or(Error::Usage("review byte budget must be between 1 and 262144"))?;
            let operation = Operation::Review(ReviewArgs {
                registry: AbsolutePath::parse(options.required("--registry")?)?,
                id: ChildOutputId::new(options.required("--id")?)
                    .map_err(|_| Error::Usage("invalid output identity"))?,
                bytes,
            });
            Ok(Request {
                operation,
                json: options.json,
            })
        }
        "apply" => {
            let options = Options::parse(args, &["--registry", "--id", "--parent"])?;
            if options.json {
                return Err(Error::Usage("apply requires a fresh terminal review"));
            }
            Ok(Request {
                operation: Operation::Apply(ApplyArgs {
                    registry: AbsolutePath::parse(options.required("--registry")?)?,
                    id: ChildOutputId::new(options.required("--id")?)
                        .map_err(|_| Error::Usage("invalid output identity"))?,
                    parent: AbsolutePath::parse(options.required("--parent")?)?,
                }),
                json: false,
            })
        }
        _ => Err(Error::Usage("child-output supports capture, review and apply")),
    }
}

async fn registry(path: &AbsolutePath) -> Result<ChildOutputRegistry, Error> {
    let handle = open_private_dir(&path.0).map_err(|_| Error::RegistryPath)?;
    let stat = handle.stat().await.map_err(|_| Error::RegistryPath)?;
    if !stat.is_private_dir()
        || stat.owner.map(trogonai_harness_host::current_process::UserId::get)
            != Some(rustix::process::getuid().as_raw())
    {
        return Err(Error::RegistryPath);
    }
    let limits = OutputRegistryLimits::new(2 * 1024 * 1024, 64, 16 * 1024 * 1024, Duration::from_secs(3))?;
    Ok(ChildOutputRegistry::new(
        PrivateStore::new(handle),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        limits,
    ))
}

fn receipt(receipt: &OutputReceipt) -> Value {
    object([
        ("id", to_json(&receipt.id.as_str())),
        ("patch_digest", to_json(&receipt.patch_digest.to_string())),
        ("evidence_digest", to_json(&receipt.evidence_digest.to_string())),
    ])
}

struct Projection<'a> {
    bytes: &'a [u8],
    total: usize,
}

impl<'a> Projection<'a> {
    pub fn new(bytes: &'a [u8], remaining: &mut usize) -> Self {
        let shown = bytes.len().min(*remaining);
        *remaining -= shown;
        Self {
            bytes: &bytes[..shown],
            total: bytes.len(),
        }
    }

    fn truncated(&self) -> bool {
        self.bytes.len() != self.total
    }

    fn json(&self) -> Value {
        object([
            ("encoding", Value::from("base64")),
            ("data", to_json(&base64::encode(self.bytes))),
            ("total_bytes", to_json(&self.total)),
            ("shown_bytes", to_json(&self.bytes.len())),
            ("truncated", to_json(&self.truncated())),
        ])
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for byte in self.bytes {
            if *byte == b'\n' {
                text.push('\n');
            } else {
                text.extend(std::ascii::escape_default(*byte).map(char::from));
            }
        }
        text
    }
}

fn escaped_path(path: &Path) -> String {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .flat_map(|byte| std::ascii::escape_default(*byte))
        .map(char::from)
        .collect()
}

struct Document {
    json: Value,
    text: String,
}

fn review(output: &RetainedChildOutput, bytes: NonZeroUsize) -> Document {
    let mut remaining = bytes.get();
    let patch = Projection::new(output.patch(), &mut remaining);
    let validation = output.validation();
    let stdout = Projection::new(&validation.stdout, &mut remaining);
    let stderr = Projection::new(&validation.stderr, &mut remaining);
    let truncated = patch.truncated() || stdout.truncated() || stderr.truncated();
    let status = status_json(&validation.status);
    let json = object([
        ("kind", Value::from("child_output_review")),
        ("receipt", to_json(&receipt(output.receipt()))),
        ("base", to_json(&output.base().as_str())),
        ("source_revision", to_json(&output.source_revision().as_str())),
        ("truncated", to_json(&truncated)),
        ("patch", to_json(&patch.json())),
        (
            "validation",
            object([
                ("policy", to_json(&validation.policy.as_str())),
                ("program", to_json(&validation.program)),
                ("cwd", to_json(&validation.cwd)),
                ("timeout_ms", to_json(&validation.timeout.as_millis())),
                ("status", to_json(&status)),
                ("stdout", to_json(&stdout.json())),
                ("stderr", to_json(&stderr.json())),
            ]),
        ),
    ]);
    let mut text = format!(
        "Output: {}\nEvidence digest: {}\nPatch digest: {}\nParent: {}\nChild workspace: {}\nBase: {}\nSource revision: {}\nValidation policy: {}\nValidation program: {}\nValidation directory: {}\nValidation timeout: {:?}\nValidation status: {:?}\nTruncated: {truncated}\nPatch ({}/{} bytes):\n{}\nValidation stdout ({}/{} bytes):\n{}\nValidation stderr ({}/{} bytes):\n{}\n",
        output.receipt().id.as_str(),
        output.receipt().evidence_digest,
        output.receipt().patch_digest,
        escaped_path(output.parent()),
        escaped_path(output.workspace()),
        output.base().as_str(),
        output.source_revision().as_str(),
        validation.policy.as_str(),
        escaped_path(&validation.program),
        escaped_path(&validation.cwd),
        validation.timeout,
        validation.status,
        patch.bytes.len(),
        patch.total,
        patch.text(),
        stdout.bytes.len(),
        stdout.total,
        stdout.text(),
        stderr.bytes.len(),
        stderr.total,
        stderr.text(),
    );
    text.push_str("Expected postimages:\n");
    for (path, image) in output.postimages() {
        let state = match image {
            Some(image) => format!("{} executable={}", image.digest, image.executable),
            None => "deleted".to_owned(),
        };
        text.push_str(&format!("{}: {state}\n", escaped_path(path)));
    }
    Document { json, text }
}

fn native_outputs() -> NativeChildOutputs {
    NativeChildOutputs::new(
        "/usr/bin/git".into(),
        ChildOutputLimits {
            patch_bytes: 256 * 1024,
            process_output_bytes: 512 * 1024,
            wall_time: OPERATION_TIME,
        },
    )
}

fn confirm(output: &RetainedChildOutput, parent: &Path) -> Result<(), Error> {
    let total = output
        .patch()
        .len()
        .checked_add(output.validation().stdout.len())
        .and_then(|bytes| bytes.checked_add(output.validation().stderr.len()))
        .ok_or(Error::ReviewLimit)?;
    if total > MAX_REVIEW_BYTES {
        return Err(Error::ReviewLimit);
    }
    let document = review(output, NonZeroUsize::new(MAX_REVIEW_BYTES).ok_or(Error::ReviewLimit)?);
    if document.text.len() > MAX_TERMINAL_REVIEW_BYTES {
        return Err(Error::ReviewLimit);
    }
    let expected = format!(
        "apply {} {}",
        output.receipt().id.as_str(),
        output.receipt().evidence_digest
    );
    {
        let mut stdout = io::stdout().lock();
        stdout.write_all(document.text.as_bytes()).map_err(|_| Error::Output)?;
        writeln!(
            stdout,
            "Selected parent: {}\nType {expected} to apply:",
            escaped_path(parent)
        )
        .map_err(|_| Error::Output)?;
        stdout.flush().map_err(|_| Error::Output)?;
    }
    let stdin = io::stdin();
    let mut input = stdin.lock().take(MAX_CONFIRMATION_BYTES + 1);
    let mut answer = Vec::new();
    input.read_until(b'\n', &mut answer).map_err(|_| Error::Input)?;
    if answer.len() as u64 > MAX_CONFIRMATION_BYTES || answer.pop() != Some(b'\n') {
        return Err(Error::ConfirmationRefused);
    }
    if answer.last() == Some(&b'\r') {
        answer.pop();
    }
    if answer != expected.as_bytes() {
        return Err(Error::ConfirmationRefused);
    }
    Ok(())
}

async fn execute(operation: Operation) -> Result<Document, Error> {
    match operation {
        Operation::Capture(args) => {
            let registry = registry(&args.registry).await?;
            let program = std::fs::canonicalize(&args.program.0).map_err(|_| Error::Program)?;
            if !program.is_file() {
                return Err(Error::Program);
            }
            let mut validation = Command::new(program.to_str().ok_or(Error::Program)?)
                .with_only(BTreeMap::new())
                .timeout(VALIDATION_TIME);
            validation.args = args.arguments;
            let native = native_outputs();
            let captured = native
                .capture(
                    CaptureRequest {
                        parent: args.parent.0,
                        child: args.child.0,
                        base: args.base,
                        validation,
                    },
                    CancelToken::new(),
                )
                .await?;
            let retained = registry.retain(args.id, &captured, args.policy).await?;
            native.close(&captured).await?;
            Ok(Document {
                json: object([
                    ("kind", Value::from("child_output_capture")),
                    ("receipt", to_json(&receipt(&retained))),
                ]),
                text: format!(
                    "Retained output: {}\nEvidence digest: {}\nPatch digest: {}\n",
                    retained.id.as_str(),
                    retained.evidence_digest,
                    retained.patch_digest
                ),
            })
        }
        Operation::Review(args) => {
            let registry = registry(&args.registry).await?;
            let retained = registry.reopen(&args.id).await?;
            Ok(review(&retained, args.bytes))
        }
        Operation::Apply(args) => {
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                return Err(Error::TerminalRequired);
            }
            let registry = registry(&args.registry).await?;
            let retained = registry.reopen(&args.id).await?;
            confirm(&retained, &args.parent.0)?;
            let native = native_outputs();
            let authority = registry
                .admit_integration(&native, &args.parent.0, &retained, retained.receipt().evidence_digest)
                .await?;
            let applied = registry
                .apply(&native, &args.parent.0, &retained, Some(&authority))
                .await?;
            Ok(Document {
                json: Value::Null,
                text: format!(
                    "Applied output: {}\nPatch digest: {}\n",
                    retained.receipt().id.as_str(),
                    applied.output_digest
                ),
            })
        }
        Operation::Help => Ok(Document {
            json: Value::Null,
            text: USAGE.to_owned(),
        }),
    }
}

/// The document `--json` prints when a command fails.
fn error_document(error: &Error) -> Document {
    Document {
        json: object([
            ("kind", Value::from("child_output_error")),
            ("error", to_json(&error.code())),
            ("message", to_json(&error.to_string())),
        ]),
        text: String::new(),
    }
}

/// How the validation command ended.
fn status_json(status: &ExitStatus) -> Value {
    match status {
        ExitStatus::Code(code) => object([("code", to_json(code))]),
        ExitStatus::Signal(signal) => object([("signal", to_json(signal))]),
    }
}

fn write_document(document: &Document, json: bool) -> Result<(), Error> {
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer(&mut stdout, &document.json).map_err(|_| Error::Output)?;
        stdout.write_all(b"\n").map_err(|_| Error::Output)?;
    } else {
        stdout.write_all(document.text.as_bytes()).map_err(|_| Error::Output)?;
    }
    stdout.flush().map_err(|_| Error::Output)
}

pub(super) fn dispatch(args: &[String]) -> u8 {
    let json = args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--json");
    let result = parse(args).and_then(|request| {
        let document = futures_executor::block_on(execute(request.operation))?;
        write_document(&document, request.json)
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            if json {
                let document = error_document(&error);
                let _ = write_document(&document, true);
            } else {
                let _ = writeln!(io::stderr().lock(), "trogonai-agent child-output: {error}");
            }
            error.exit_code()
        }
    }
}

#[cfg(test)]
mod tests;
