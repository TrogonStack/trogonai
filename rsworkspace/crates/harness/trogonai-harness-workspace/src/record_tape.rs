//! The file a session leaves behind when somebody asks it to record itself.

use std::path::{Path, PathBuf};

use trogonai_harness_host::Mode;
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_types::Profile;

mod constants;
use constants::{AUTOMATIC_TAPE_DIR, DEFAULT_TMPDIR, FIXED_HEADER_BYTES, FRAME_HEADER_BYTES, MAX_VERSION_BYTES};
pub use constants::{MAGIC, TAPE_EXTENSION};

/// What a frame carries.
///
/// The byte is part of the file format, so a tape written by a newer runtime can
/// name a kind this build has never heard of. That is [`Kind::Unrecognized`],
/// and a reader is expected to skip it rather than give up on the tape. Build
/// one only through [`Kind::from_byte`]: `Unrecognized` holds a byte no known
/// kind claims, and writing the variant by hand can break that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Bytes the session wrote to the terminal.
    Stdout,
    /// Bytes the person typed, recorded only when input capture was asked for.
    Stdin,
    /// The terminal changed size; the payload is the new columns and rows.
    Resize,
    /// The person pressed the interrupt key; the payload is empty.
    Sigint,
    /// A label the session placed in the tape to find its way back to a moment.
    Marker,
    /// A kind byte this build does not know.
    Unrecognized(u8),
}

impl Kind {
    /// The kind a tape byte names.
    #[must_use]
    pub fn from_byte(byte: u8) -> Self {
        match byte {
            1 => Self::Stdout,
            2 => Self::Stdin,
            3 => Self::Resize,
            4 => Self::Sigint,
            5 => Self::Marker,
            other => Self::Unrecognized(other),
        }
    }

    /// The byte a tape writes for this kind.
    #[must_use]
    pub fn as_byte(self) -> u8 {
        match self {
            Self::Stdout => 1,
            Self::Stdin => 2,
            Self::Resize => 3,
            Self::Sigint => 4,
            Self::Marker => 5,
            Self::Unrecognized(byte) => byte,
        }
    }
}

/// Why a tape could not be read.
///
/// Every variant is a shape question, never a content one: a frame whose
/// payload does not say what its kind implies is still a frame, because a
/// reader that rejected the tape there would lose everything recorded after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TapeError {
    /// The file is shorter than a header.
    #[error("the recording is too short to hold a header")]
    TooShort,
    /// The file does not begin with [`MAGIC`].
    #[error("the file is not an trogonai recording")]
    BadMagic,
    /// The header declares a version longer than the bytes that follow it.
    #[error("the recording header ends inside the version it declares")]
    TruncatedVersion,
    /// The declared version is not text.
    #[error("the recording header declares a version that is not text")]
    VersionNotText,
    /// The tape ends part way through a frame header.
    #[error("the recording ends inside a frame header")]
    TruncatedFrameHeader,
    /// A frame declares more payload than the tape holds.
    #[error("the recording ends inside a frame payload")]
    TruncatedFramePayload,
}

/// What the session looked like when the recording started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapeHeader<'a> {
    /// Terminal width at the first frame.
    pub cols: u16,
    /// Terminal height at the first frame.
    pub rows: u16,
    /// Wall-clock milliseconds the recording started at.
    pub epoch_ms: i64,
    /// The runtime version that wrote the tape.
    pub version: &'a str,
}

impl<'a> TapeHeader<'a> {
    /// A header for a session of this size starting at this moment.
    #[must_use]
    pub fn new(cols: u16, rows: u16, epoch_ms: i64, version: &'a str) -> Self {
        Self {
            cols,
            rows,
            epoch_ms,
            version,
        }
    }

    /// The version as the header can declare it.
    ///
    /// One byte holds the length, so a longer version is cut, and cut where a
    /// character ends: half a character is not a version anybody can read back.
    #[must_use]
    pub fn declared_version(&self) -> &'a str {
        prefix_by_bytes(self.version, MAX_VERSION_BYTES)
    }

    /// The header's bytes, ready to be written at the head of a tape.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let version = self.declared_version();
        let mut bytes = Vec::with_capacity(FIXED_HEADER_BYTES + version.len());
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&self.cols.to_le_bytes());
        bytes.extend_from_slice(&self.rows.to_le_bytes());
        bytes.extend_from_slice(&self.epoch_ms.to_le_bytes());
        let declared = u8::try_from(version.len()).unwrap_or(u8::MAX);
        bytes.push(declared);
        bytes.extend_from_slice(version.as_bytes());
        bytes
    }
}

/// One thing that happened during a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    /// Milliseconds between the previous frame and this one.
    pub delta_ms: i32,
    /// What this frame carries.
    pub kind: Kind,
    /// The bytes it carries.
    pub payload: &'a [u8],
}

impl Frame<'_> {
    /// The frame's bytes, header and payload together.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let length = u32::try_from(self.payload.len()).unwrap_or(u32::MAX);
        let written = length as usize;
        let mut bytes = Vec::with_capacity(FRAME_HEADER_BYTES + written);
        bytes.extend_from_slice(&self.delta_ms.to_le_bytes());
        bytes.push(self.kind.as_byte());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&self.payload[..written]);
        bytes
    }

    /// The size a [`Kind::Resize`] frame is reporting.
    ///
    /// A tape can be truncated or written by something that got the payload
    /// wrong, so the size is a question the caller has to ask rather than a
    /// field it can read.
    #[must_use]
    pub fn terminal_size(&self) -> Option<(u16, u16)> {
        if self.kind != Kind::Resize {
            return None;
        }
        let payload: [u8; 4] = self.payload.try_into().ok()?;
        let cols = u16::from_le_bytes([payload[0], payload[1]]);
        let rows = u16::from_le_bytes([payload[2], payload[3]]);
        Some((cols, rows))
    }
}

/// A recording being read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tape<'a> {
    header: TapeHeader<'a>,
    frames: &'a [u8],
}

impl<'a> Tape<'a> {
    /// Reads the header of a recording, leaving the frames for [`Tape::frames`].
    ///
    /// # Errors
    ///
    /// Returns [`TapeError`] when the bytes are not a recording, or are one
    /// that ends inside its own header.
    pub fn read(bytes: &'a [u8]) -> Result<Self, TapeError> {
        if bytes.len() < FIXED_HEADER_BYTES {
            return Err(TapeError::TooShort);
        }
        if bytes[..MAGIC.len()] != MAGIC {
            return Err(TapeError::BadMagic);
        }

        let mut at = MAGIC.len();
        let cols = read_u16(bytes, at);
        at += 2;
        let rows = read_u16(bytes, at);
        at += 2;
        let epoch_ms = read_i64(bytes, at);
        at += 8;
        let declared = usize::from(bytes[at]);
        at += 1;

        let end = at
            .checked_add(declared)
            .filter(|end| *end <= bytes.len())
            .ok_or(TapeError::TruncatedVersion)?;
        let version = std::str::from_utf8(&bytes[at..end]).map_err(|_| TapeError::VersionNotText)?;

        Ok(Self {
            header: TapeHeader {
                cols,
                rows,
                epoch_ms,
                version,
            },
            frames: &bytes[end..],
        })
    }

    /// What the session looked like when the recording started.
    #[must_use]
    pub fn header(&self) -> TapeHeader<'a> {
        self.header
    }

    /// Every frame in the recording, in the order it was written.
    #[must_use]
    pub fn frames(&self) -> Frames<'a> {
        Frames {
            bytes: self.frames,
            at: 0,
        }
    }
}

/// The frames of a recording, read one at a time.
///
/// A tape is often read while it is still being written, so the iterator ends
/// on the first frame it cannot read whole and reports why. It never resumes
/// after that: bytes past a bad length are not frames, they are wreckage.
#[derive(Debug, Clone, Copy)]
pub struct Frames<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Iterator for Frames<'a> {
    type Item = Result<Frame<'a>, TapeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.at >= self.bytes.len() {
            return None;
        }
        if self.at + FRAME_HEADER_BYTES > self.bytes.len() {
            self.at = self.bytes.len();
            return Some(Err(TapeError::TruncatedFrameHeader));
        }

        let delta_ms = read_i32(self.bytes, self.at);
        let kind = Kind::from_byte(self.bytes[self.at + 4]);
        let length = read_u32(self.bytes, self.at + 5) as usize;
        let start = self.at + FRAME_HEADER_BYTES;
        let Some(end) = start.checked_add(length).filter(|end| *end <= self.bytes.len()) else {
            self.at = self.bytes.len();
            return Some(Err(TapeError::TruncatedFramePayload));
        };

        self.at = end;
        Some(Ok(Frame {
            delta_ms,
            kind,
            payload: &self.bytes[start..end],
        }))
    }
}

/// The frame side of a recording in progress.
///
/// The recorder owns no file.
#[derive(Debug, Clone, Copy)]
pub struct TapeRecorder {
    last_ms: i64,
    stdin: bool,
}

impl TapeRecorder {
    /// A recorder for a tape whose header was just written at `started_ms`.
    #[must_use]
    pub fn started(started_ms: i64) -> Self {
        Self {
            last_ms: started_ms,
            stdin: false,
        }
    }

    /// The same recorder, also recording what the person types.
    #[must_use]
    pub fn including_stdin(self) -> Self {
        Self { stdin: true, ..self }
    }

    /// Bytes the session wrote to the terminal.
    pub fn stdout(&mut self, now_ms: i64, bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes.is_empty() {
            return None;
        }
        Some(self.frame(now_ms, Kind::Stdout, bytes))
    }

    /// Bytes the person typed, dropped unless input capture was asked for.
    pub fn stdin(&mut self, now_ms: i64, bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes.is_empty() || !self.stdin {
            return None;
        }
        Some(self.frame(now_ms, Kind::Stdin, bytes))
    }

    /// A new terminal size.
    pub fn resize(&mut self, now_ms: i64, cols: u16, rows: u16) -> Vec<u8> {
        let mut payload = [0_u8; 4];
        payload[..2].copy_from_slice(&cols.to_le_bytes());
        payload[2..].copy_from_slice(&rows.to_le_bytes());
        self.frame(now_ms, Kind::Resize, &payload)
    }

    /// The interrupt key.
    pub fn sigint(&mut self, now_ms: i64) -> Vec<u8> {
        self.frame(now_ms, Kind::Sigint, &[])
    }

    /// A label to find this moment by on the way back.
    pub fn marker(&mut self, now_ms: i64, label: &str) -> Vec<u8> {
        self.frame(now_ms, Kind::Marker, label.as_bytes())
    }

    fn frame(&mut self, now_ms: i64, kind: Kind, payload: &[u8]) -> Vec<u8> {
        let delta_ms = i32::try_from(now_ms.saturating_sub(self.last_ms).max(0)).unwrap_or(i32::MAX);
        self.last_ms = now_ms;
        Frame {
            delta_ms,
            kind,
            payload,
        }
        .encode()
    }
}

/// Whether a debug-recording environment value turns recording on.
#[must_use]
pub fn debug_recording_requested(value: &str) -> bool {
    env_truthy(value, true)
}

/// Whether an `TROGONAI_AGENT_RECORD_INPUT` value asks for what the person types.
///
/// Recording input records whatever was typed into the session, passwords
/// included, so it is off unless the value says otherwise in as many words.
#[must_use]
pub fn stdin_capture_requested(value: &str) -> bool {
    env_truthy(value, false)
}

/// The environment knobs that decide whether a session records itself.
///
/// Each field is the raw value the environment holds, not a parsed decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TapeStartupInput<'a> {
    /// `TROGONAI_AGENT_DEBUG_RECORD`, when set.
    pub debug_record: Option<&'a str>,
    /// `TROGONAI_AGENT_RECORD`, when set.
    pub configured_path: Option<&'a str>,
    /// `TROGONAI_AGENT_RECORD_INPUT`, when set.
    pub record_input: Option<&'a str>,
    /// `TROGONAI_AGENT_DEBUG_RECORD_SILENT_BANNER`, when set.
    pub silent_banner: Option<&'a str>,
}

/// Where a session's tape goes before anything is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapeStartupDestination {
    /// Nobody asked to record.
    Inactive,
    /// `TROGONAI_AGENT_DEBUG_RECORD` asked the runtime to name a file.
    Automatic,
    /// `TROGONAI_AGENT_RECORD` named the file.
    Explicit(PathBuf),
}

/// What `configureFromEnv` decides before it touches the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapeStartupPolicy {
    /// Where the tape goes, if anywhere.
    pub destination: TapeStartupDestination,
    /// Whether keystrokes are recorded as well as output.
    pub record_stdin: bool,
    /// Whether a named tape that cannot be opened stops the session.
    pub strict_start: bool,
    /// Whether the session should say it is recording inline.
    pub show_inline_notice: bool,
}

/// Resolves recording environment without opening a file.
#[must_use]
pub fn tape_startup_policy(input: TapeStartupInput<'_>) -> TapeStartupPolicy {
    let configured = input.configured_path.map(trimmed).unwrap_or("").to_owned();
    let debug_record = input.debug_record.is_some_and(debug_recording_requested);
    let destination = if !configured.is_empty() {
        TapeStartupDestination::Explicit(PathBuf::from(configured))
    } else if debug_record {
        TapeStartupDestination::Automatic
    } else {
        TapeStartupDestination::Inactive
    };
    let active = !matches!(destination, TapeStartupDestination::Inactive);
    TapeStartupPolicy {
        destination,
        record_stdin: active && input.record_input.is_some_and(stdin_capture_requested),
        strict_start: debug_record,
        show_inline_notice: active && !input.silent_banner.is_some_and(debug_recording_requested),
    }
}

fn env_truthy(value: &str, accept_yes: bool) -> bool {
    let value = trimmed(value);
    if accept_yes {
        ["1", "true", "yes", "on"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
    } else {
        ["1", "true", "on"].iter().any(|word| value.eq_ignore_ascii_case(word))
    }
}

/// How the file behind a tape has to be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapeCreation {
    /// Whatever is at the path is replaced.
    ///
    /// The person named this file, so writing it is what they asked for.
    Replace,
    /// The file is created, and only if nothing is there.
    ///
    /// A name the runtime invented is a name nobody agreed to overwrite, so a collision
    /// has to fail rather than land on another session's tape.
    Fresh,
}

impl TapeCreation {
    /// The permissions the file is created with, when it is created at all.
    ///
    /// A tape is a transcript of a session, which is not for the rest of the machine to read.
    #[must_use]
    pub const fn mode(self) -> Option<Mode> {
        match self {
            Self::Replace => None,
            Self::Fresh => Some(Mode::PRIVATE_FILE),
        }
    }
}

/// Where a session's tape goes, and what creating the file has to mean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapeDestination {
    /// The file to write.
    pub path: PathBuf,
    /// What creating it has to mean.
    pub creation: TapeCreation,
}

/// What a session was asked to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapeRequest {
    /// Nobody asked, so nothing is recorded.
    Declined,
    /// A person named the file, so that is the file.
    Named {
        /// Where the tape goes.
        destination: TapeDestination,
        /// Whether a tape that cannot be opened stops the session.
        ///
        /// False when only the environment named it. `TROGONAI_AGENT_RECORD` left in a
        /// shell profile is a standing preference rather than this session's
        /// ask, and a session refusing to start over one is worse than a
        /// session that does not record. A person who asked on the command
        /// line is owed the failure, because otherwise they believe they have
        /// a tape.
        required: bool,
    },
    /// A person asked to record without naming a file, so the runtime names one.
    Automatic,
}

/// Whether this session records itself, and where.
///
/// `configured` is `TROGONAI_AGENT_RECORD` as the environment holds it.
#[must_use]
pub fn tape_request(configured: Option<&str>, record_requested: bool) -> TapeRequest {
    let named = configured.map(trimmed).filter(|value| !value.is_empty());
    match (named, record_requested) {
        (Some(path), required) => TapeRequest::Named {
            destination: TapeDestination {
                path: PathBuf::from(path),
                creation: TapeCreation::Replace,
            },
            required,
        },
        (None, true) => TapeRequest::Automatic,
        (None, false) => TapeRequest::Declined,
    }
}

/// Where the runtime keeps the tapes it names itself.
///
/// A home directory puts the tape with the rest of a person's runtime state. Without one there is no
/// such place, and a temporary directory is where a file nobody will come looking for belongs.
#[must_use]
pub fn automatic_tape_root(home: Option<&str>, tmpdir: Option<&str>) -> PathBuf {
    match home.map(trimmed).filter(|value| !value.is_empty()) {
        Some(home) => Profile::in_home(home).recordings_dir(),
        None => Path::new(tmpdir.unwrap_or(DEFAULT_TMPDIR)).join(AUTOMATIC_TAPE_DIR),
    }
}

/// A name for a tape the runtime is naming itself.
///
/// Both halves of the name matter. The moment orders the tapes a person has, and
/// the six random bytes are why two sessions starting in the same millisecond do
/// not land on one name. A collision is still possible, which is why the file is
/// created [`TapeCreation::Fresh`] and why a caller draws another name rather
/// than writing over what it found.
#[must_use]
pub fn automatic_tape_name(at_ms: i64, seed: [u8; 6]) -> String {
    let hex = trogonai_harness_types::hex::encode(&seed);
    format!("trogonai-record-{at_ms}-{hex}.{TAPE_EXTENSION}")
}

/// Where a tape the runtime named itself goes.
#[must_use]
pub fn automatic_tape_destination(root: &Path, at_ms: i64, seed: [u8; 6]) -> TapeDestination {
    TapeDestination {
        path: root.join(automatic_tape_name(at_ms, seed)),
        creation: TapeCreation::Fresh,
    }
}

fn trimmed(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn read_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn read_i32(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_i64(bytes: &[u8], at: usize) -> i64 {
    let mut octet = [0_u8; 8];
    octet.copy_from_slice(&bytes[at..at + 8]);
    i64::from_le_bytes(octet)
}

#[cfg(test)]
mod tests;
