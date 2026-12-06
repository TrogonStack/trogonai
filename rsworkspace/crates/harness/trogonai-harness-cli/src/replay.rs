//! `trogonai-agent replay <tape>` implementation.
//!
//! A tape is read frame by frame and fed to a virtual terminal grid; what comes out is the
//! final screen, a per-frame narration, a JSON summary, or a directory of per-frame artifacts,
//! depending on what was asked for.

use std::fmt::Write as _;
use std::path::Path;

use std::io::Write as _;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::fs::FsError;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_output::command_failure::CommandFailureSnapshot;
use trogonai_harness_terminal::engine::snapshot::InvalidRenderCellError;
use trogonai_harness_terminal::engine::{Grid, InvalidGridSizeError};
use trogonai_harness_workspace::record_tape::{Frame, Kind, Tape, TapeHeader};

/// What `trogonai-agent replay` was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options<'a> {
    /// The tape to read.
    pub path: &'a str,
    /// Whether to narrate every frame as it plays.
    pub frames: bool,
    /// Whether to print a JSON summary instead of the final screen.
    pub json: bool,
    /// Where to write the final screen instead of printing it.
    pub golden_path: Option<&'a str>,
    /// Where to write a manifest and one artifact pair per frame.
    pub frames_dir: Option<&'a str>,
}

/// Why `trogonai-agent replay`'s arguments could not be understood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    /// No tape path was given.
    #[error(
        "trogonai-agent replay: missing tape path\nusage: trogonai-agent replay <tape> [--frames] [--json] [--golden <path>] [--frames-dir <path>]\n"
    )]
    MissingTapePath,
    /// More than one positional argument was given.
    #[error("trogonai-agent replay: too many positional arguments\n")]
    TooManyArgs,
    /// An argument starting with `--` matched none of the known flags.
    #[error("trogonai-agent replay: unknown flag\n")]
    UnknownFlag,
    /// `--golden` was the last argument.
    #[error("trogonai-agent replay: --golden requires a path\n")]
    MissingGoldenPath,
    /// `--frames-dir` was the last argument.
    #[error("trogonai-agent replay: --frames-dir requires a path\n")]
    MissingFramesDirPath,
}

impl ArgsError {
    /// The stable name a script can branch on.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::MissingTapePath => "MissingTapePath",
            Self::TooManyArgs => "TooManyArgs",
            Self::UnknownFlag => "UnknownFlag",
            Self::MissingGoldenPath => "MissingGoldenPath",
            Self::MissingFramesDirPath => "MissingFramesDirPath",
        }
    }
}

/// Reads the flags and the one positional tape path out of `args`.
///
/// # Errors
///
/// [`ArgsError`] when no tape path was given, more than one was, an unknown
/// `--` flag appears, or `--golden`/`--frames-dir` is the last argument.
pub fn parse_args<'a>(args: &'a [String]) -> Result<Options<'a>, ArgsError> {
    let mut opts = Options {
        path: "",
        frames: false,
        json: false,
        golden_path: None,
        frames_dir: None,
    };
    let mut positional_seen = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--frames" {
            opts.frames = true;
            i += 1;
            continue;
        }
        if arg == "--json" {
            opts.json = true;
            i += 1;
            continue;
        }
        if arg == "--golden" {
            i += 1;
            let path = args.get(i).ok_or(ArgsError::MissingGoldenPath)?;
            opts.golden_path = Some(path.as_str());
            i += 1;
            continue;
        }
        if arg == "--frames-dir" {
            i += 1;
            let path = args.get(i).ok_or(ArgsError::MissingFramesDirPath)?;
            opts.frames_dir = Some(path.as_str());
            i += 1;
            continue;
        }
        if arg.starts_with("--") {
            return Err(ArgsError::UnknownFlag);
        }
        if positional_seen {
            return Err(ArgsError::TooManyArgs);
        }
        opts.path = arg;
        positional_seen = true;
        i += 1;
    }
    if !positional_seen {
        return Err(ArgsError::MissingTapePath);
    }
    Ok(opts)
}

/// Why `run_with_output` could not finish replaying a tape it had already
/// opened.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// The header declared a screen size the terminal engine will not build.
    #[error(transparent)]
    InvalidGridSizeError(#[from] InvalidGridSizeError),
    /// The terminal engine could not accept a stdout frame's bytes.
    #[error(transparent)]
    Feed(#[from] trogonai_harness_terminal::engine::FeedError),
    /// The grid could not be projected to read its cursor and size back.
    #[error(transparent)]
    Render(#[from] InvalidRenderCellError),
    /// Writing to the process output failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Replays the tape named by `args` to the real process output.
///
/// # Errors
///
/// See [`run_with_output`].
pub async fn run(args: &[String], files: &dyn FileSystem, tracer: &Tracer) -> Result<u8, ReplayError> {
    let mut output = ProcessOutput;
    run_with_output(args, files, tracer, &mut output).await
}

/// Replays the tape named by `args`, writing narration, summaries and errors
/// to `output` instead of assuming the real process streams.
///
/// # Errors
///
/// [`ReplayError`] when the terminal engine cannot accept what the tape says
/// happened, or writing to `output` fails. A tape that cannot be found,
/// opened, parsed, or an arguments or filesystem mistake around it, is
/// reported through `output` and an exit code of `1` rather than as an
/// error: only a tape that was already accepted and then defeats the
/// terminal engine itself propagates one.
pub async fn run_with_output(
    args: &[String],
    files: &dyn FileSystem,
    tracer: &Tracer,
    output: &mut dyn ReplayOutput,
) -> Result<u8, ReplayError> {
    let opts = match parse_args(args) {
        Ok(opts) => opts,
        Err(error) => return Ok(reply_parse_error(output, error, args_contain_json(args))?),
    };

    tracer.log(
        "render",
        &format!(
            "replay_start json={} frames={} golden={} frames_dir={}",
            opts.json,
            opts.frames,
            opts.golden_path.is_some(),
            opts.frames_dir.is_some(),
        ),
    );

    let bytes = match files.read(Path::new(opts.path)).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let code = fs_error_code(&error);
            let message = format!("trogonai-agent replay: cannot open {}: {code}\n", opts.path);
            return Ok(reply_error(output, opts.json, code, &message)?);
        }
    };

    let tape = match Tape::read(&bytes) {
        Ok(tape) => tape,
        Err(error) => {
            let code = format!("{error:?}");
            let message = format!("trogonai-agent replay: bad tape: {error}\n");
            return Ok(reply_error(output, opts.json, &code, &message)?);
        }
    };
    let header = tape.header();
    tracer.log(
        "render",
        &format!(
            "replay_header cols={} rows={} version_bytes={}",
            header.cols,
            header.rows,
            header.version.len(),
        ),
    );

    let mut grid = Grid::new(header.cols, header.rows)?;

    let mut summary = String::new();
    if opts.json {
        write!(
            summary,
            "{{\"cols\":{},\"rows\":{},\"epoch_ms\":{},\"version\":{}",
            header.cols,
            header.rows,
            header.epoch_ms,
            json_escape(header.version),
        )
        .expect("writing to a String never fails");
        summary.push_str(",\"frames\":[");
    }

    let mut frame_count: usize = 0;
    let mut resize_count: usize = 0;
    let mut stdout_bytes: usize = 0;
    let mut first_json_frame = true;
    let mut elapsed_ms: i64 = 0;
    let mut markers: Vec<&[u8]> = Vec::new();
    let mut ignored_incomplete_tail = false;

    if let Some(dir) = opts.frames_dir
        && let Err(error) = prepare_frames_dir(files, dir).await
    {
        let code = fs_error_code(&error);
        let message = format!("trogonai-agent replay: cannot prepare frames dir {dir}: {code}\n");
        return Ok(reply_error(output, opts.json, code, &message)?);
    }

    for result in tape.frames() {
        let frame = match result {
            Ok(frame) => frame,
            Err(_) => {
                ignored_incomplete_tail = true;
                break;
            }
        };
        frame_count += 1;
        elapsed_ms += i64::from(frame.delta_ms);

        match frame.kind {
            Kind::Stdout => {
                stdout_bytes += frame.payload.len();
                grid.feed(frame.payload)?;
            }
            Kind::Resize => {
                if frame.payload.len() >= 4 {
                    let cols = u16::from_le_bytes([frame.payload[0], frame.payload[1]]);
                    let rows = u16::from_le_bytes([frame.payload[2], frame.payload[3]]);
                    grid.resize(cols, rows)?;
                    resize_count += 1;
                }
            }
            Kind::Marker => markers.push(frame.payload),
            Kind::Stdin | Kind::Sigint | Kind::Unrecognized(_) => {}
        }

        if opts.json {
            if !first_json_frame {
                summary.push(',');
            }
            first_json_frame = false;
            write!(
                summary,
                "{{\"delta_ms\":{},\"kind\":{},\"len\":{}}}",
                frame.delta_ms,
                json_escape(frame_kind_name(frame.kind)),
                frame.payload.len(),
            )
            .expect("writing to a String never fails");
        }

        if opts.frames && frame.kind != Kind::Marker {
            let header_text = format!(
                "\n--- frame {frame_count} ({}, +{}ms) ---\n",
                frame_kind_name(frame.kind),
                frame.delta_ms,
            );
            output.write_stdout(&header_text)?;
            let mut snapshot = String::new();
            grid.snapshot(&mut snapshot);
            output.write_stdout(&snapshot)?;
        }

        if let Some(dir) = opts.frames_dir {
            let rendered = grid.render_snapshot()?;
            let mut snapshot = String::new();
            grid.snapshot(&mut snapshot);
            if let Err(error) = write_frame_artifacts(
                files,
                dir,
                frame_count,
                &frame,
                elapsed_ms,
                &rendered,
                &snapshot,
                &markers,
            )
            .await
            {
                let code = fs_error_code(&error);
                let message = format!("trogonai-agent replay: cannot write frame artifacts to {dir}: {code}\n");
                return Ok(reply_error(output, opts.json, code, &message)?);
            }
        }
    }

    if opts.json {
        writeln!(
            summary,
            "],\"frame_count\":{frame_count},\"resize_count\":{resize_count},\"stdout_bytes\":{stdout_bytes}}}",
        )
        .expect("writing to a String never fails");
        output.write_stdout(&summary)?;
    }
    if ignored_incomplete_tail {
        output.write_stderr("trogonai-agent replay: ignored incomplete final tape frame\n")?;
    }

    if let Some(dir) = opts.frames_dir
        && let Err(error) = write_frames_manifest(files, dir, header, frame_count, resize_count, stdout_bytes).await
    {
        let code = fs_error_code(&error);
        let message = format!("trogonai-agent replay: cannot write frames manifest to {dir}: {code}\n");
        return Ok(reply_error(output, opts.json, code, &message)?);
    }

    let mut final_snapshot = String::new();
    grid.snapshot(&mut final_snapshot);

    if let Some(out_path) = opts.golden_path {
        if let Err(error) = files.write(Path::new(out_path), final_snapshot.as_bytes()).await {
            let code = fs_error_code(&error);
            let message = format!("trogonai-agent replay: cannot write {out_path}: {code}\n");
            return Ok(reply_error(output, opts.json, code, &message)?);
        }
        return Ok(0);
    }

    if !opts.frames && !opts.json {
        output.write_stdout(&final_snapshot)?;
    }
    Ok(0)
}

/// The name a frame's kind is reported under.
fn frame_kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Stdout => "stdout",
        Kind::Stdin => "stdin",
        Kind::Resize => "resize",
        Kind::Sigint => "sigint",
        Kind::Marker => "marker",
        Kind::Unrecognized(_) => "unknown",
    }
}

async fn prepare_frames_dir(files: &dyn FileSystem, root: &str) -> Result<(), FsError> {
    files.create_dir_all(Path::new(root)).await?;
    files.create_dir_all(&Path::new(root).join("frames")).await
}

#[allow(clippy::too_many_arguments)]
async fn write_frame_artifacts(
    files: &dyn FileSystem,
    root: &str,
    index: usize,
    frame: &Frame<'_>,
    elapsed_ms: i64,
    rendered: &trogonai_harness_terminal::RenderSnapshot,
    snapshot: &str,
    markers: &[&[u8]],
) -> Result<(), FsError> {
    let stem = format!("{index:04}");
    let json_path = Path::new(root).join("frames").join(format!("{stem}.json"));
    let grid_path = Path::new(root).join("frames").join(format!("{stem}.grid.txt"));

    let dimensions = rendered.dimensions();
    let cursor = rendered.cursor();

    let mut out = String::new();
    write!(
        out,
        "{{\"index\":{index},\"delta_ms\":{},\"elapsed_ms\":{elapsed_ms},\"kind\":{},\"payload_len\":{},\"size\":{{\"cols\":{},\"rows\":{}}},\"cursor\":{{\"row\":{},\"col\":{},\"visible\":{}}},\"footer_candidates\":",
        frame.delta_ms,
        json_escape(frame_kind_name(frame.kind)),
        frame.payload.len(),
        dimensions.columns(),
        dimensions.rows(),
        cursor.row,
        cursor.column,
        cursor.visible,
    )
    .expect("writing to a String never fails");
    write_footer_candidates(&mut out, snapshot);
    out.push_str(",\"visible_markers\":");
    write_visible_markers(&mut out, snapshot, markers);
    out.push_str("}\n");

    files.write(&json_path, out.as_bytes()).await?;
    files.write(&grid_path, snapshot.as_bytes()).await
}

async fn write_frames_manifest(
    files: &dyn FileSystem,
    root: &str,
    header: TapeHeader<'_>,
    frame_count: usize,
    resize_count: usize,
    stdout_bytes: usize,
) -> Result<(), FsError> {
    let mut out = String::new();
    write!(
        out,
        "{{\"cols\":{},\"rows\":{},\"epoch_ms\":{},\"version\":{}",
        header.cols,
        header.rows,
        header.epoch_ms,
        json_escape(header.version),
    )
    .expect("writing to a String never fails");
    writeln!(
        out,
        ",\"frame_count\":{frame_count},\"resize_count\":{resize_count},\"stdout_bytes\":{stdout_bytes},\"frames_dir\":\"frames\"}}",
    )
    .expect("writing to a String never fails");
    files
        .write(&Path::new(root).join("manifest.json"), out.as_bytes())
        .await
}

fn write_footer_candidates(out: &mut String, snapshot: &str) {
    let lines: Vec<&str> = snapshot.split('\n').filter(|line| !line.is_empty()).collect();
    out.push('[');
    let mut first = true;
    for (i, line) in lines.iter().enumerate() {
        if !is_input_snapshot_row(line) {
            continue;
        }
        if i == 0 || i + 1 >= lines.len() {
            continue;
        }
        if !is_divider_snapshot_row(lines[i - 1]) || !is_divider_snapshot_row(lines[i + 1]) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        write!(
            out,
            "{{\"top_divider\":{i},\"input\":{},\"bottom_divider\":{}}}",
            i + 1,
            i + 2,
        )
        .expect("writing to a String never fails");
    }
    out.push(']');
}

fn write_visible_markers(out: &mut String, snapshot: &str, markers: &[&[u8]]) {
    out.push('[');
    let mut first = true;
    for marker in markers {
        let text = String::from_utf8_lossy(marker);
        if text.is_empty() || !snapshot.contains(text.as_ref()) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&json_escape(&text));
    }
    out.push(']');
}

fn is_input_snapshot_row(line: &str) -> bool {
    let text = trim_snapshot_frame(line);
    text.starts_with('❯')
        || text.starts_with('>')
        || (text.starts_with('[') && (text.contains("] ❯") || text.contains("] >")))
}

fn is_divider_snapshot_row(line: &str) -> bool {
    let text = trim_snapshot_frame(line);
    text.contains("──") || text.contains("━━") || text.contains("══")
}

fn trim_snapshot_frame(line: &str) -> &str {
    let bytes = line.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'|' && bytes[bytes.len() - 1] == b'|' {
        line[1..line.len() - 1].trim_end_matches(' ')
    } else {
        line.trim_end_matches(' ')
    }
}

/// The stable name a script can branch on for a filesystem failure.
fn fs_error_code(error: &FsError) -> &'static str {
    match error {
        FsError::Unsupported => "Unsupported",
        FsError::NotFound(_) => "FileNotFound",
        FsError::PermissionDenied(_) => "PermissionDenied",
        FsError::WrongKind(_) => "WrongKind",
        FsError::NotUtf8(_) => "NotUtf8",
        FsError::AlreadyExists(_) => "AlreadyExists",
        FsError::NotEmpty(_) => "NotEmpty",
        FsError::Other { .. } => "Other",
    }
}

fn json_escape(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

fn reply_error(output: &mut dyn ReplayOutput, json: bool, code: &str, message: &str) -> Result<u8, std::io::Error> {
    if !json {
        let _ = output.write_stderr(message);
        return Ok(1);
    }
    let trimmed = message.trim_end_matches(['\r', '\n']);
    let rendered = CommandFailureSnapshot::new("replay", trimmed, code).render_json();
    let _ = output.write_stdout(&rendered);
    let _ = output.write_stdout("\n");
    Ok(1)
}

fn reply_parse_error(output: &mut dyn ReplayOutput, error: ArgsError, json: bool) -> Result<u8, std::io::Error> {
    let message = error.to_string();
    reply_error(output, json, error.label(), &message)
}

fn args_contain_json(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--json")
}

/// Where `run_with_output` writes narration, summaries and error replies.
pub trait ReplayOutput {
    /// Writes to standard output.
    ///
    /// # Errors
    ///
    /// Whatever the underlying stream reports.
    fn write_stdout(&mut self, text: &str) -> std::io::Result<()>;

    /// Writes to standard error.
    ///
    /// # Errors
    ///
    /// Whatever the underlying stream reports.
    fn write_stderr(&mut self, text: &str) -> std::io::Result<()>;
}

/// Writes to the real process output.
struct ProcessOutput;

impl ReplayOutput for ProcessOutput {
    fn write_stdout(&mut self, text: &str) -> std::io::Result<()> {
        std::io::stdout().write_all(text.as_bytes())
    }

    fn write_stderr(&mut self, text: &str) -> std::io::Result<()> {
        std::io::stderr().write_all(text.as_bytes())
    }
}

/// Captures what would have gone to the process output, for tests.
#[cfg(test)]
#[derive(Debug, Default)]
struct CaptureOutput {
    stdout: String,
    stderr: String,
}

#[cfg(test)]
impl ReplayOutput for CaptureOutput {
    fn write_stdout(&mut self, text: &str) -> std::io::Result<()> {
        self.stdout.push_str(text);
        Ok(())
    }

    fn write_stderr(&mut self, text: &str) -> std::io::Result<()> {
        self.stderr.push_str(text);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
