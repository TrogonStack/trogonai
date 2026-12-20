//! What a `SKILL.md` promises, and the one verdict every reader shares.
//!
//! The frontmatter is not YAML. It is the subset of YAML this file recognises:
//! `name` and `description`, one per document, optionally single- or
//! double-quoted, with block scalars in `>`, `>-` and `|` form. Anything else
//! recognisable as a key is ignored, and anything that looks like a recognised
//! key but is not one of those forms is a reason to refuse the file rather than
//! guess at it.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use thiserror::Error;
use trogonai_harness_host::OpenedRegularFile;
use trogonai_harness_host::fs::{FileSystem, FsError};

mod constants;
pub use constants::{MAX_DESCRIPTION_BYTES, MAX_FRONTMATTER_BYTES, MAX_NAME_BYTES};

/// What one load produced, and the notices that qualify it.
///
/// The `complete` flag marks a whole read rather than a chunk; callers that only
/// forward text to the model may ignore it, but a tool that promised complete
/// instructions needs to know when the promise was kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecuteOutput {
    /// What the model reads.
    pub model_output: String,
    /// What the person is told about a limit this load ran into.
    pub notice: Option<String>,
    /// What the person is told about what discovery could not read.
    pub diagnostic_notice: Option<String>,
    /// Whether the whole resource was read in one piece.
    pub complete: bool,
}

/// Returns the nonempty input unchanged, or the static main-document path.
#[must_use]
pub fn resource_path_or_main(resource: Option<&str>) -> &str {
    match resource {
        None | Some("") => "SKILL.md",
        Some(path) => path,
    }
}

/// Where a skill root came from.
///
/// The identity is what lets a listing say which tool's convention a skill
/// follows, and lets a policy exclude one convention without excluding a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillSource {
    /// This product's own directory in the workspace.
    WorkspaceTrogonai,
    /// A directory the workspace shares between tools.
    WorkspaceShared,
    /// The workspace's opencode directory.
    WorkspaceOpencode,
    /// The workspace's codex directory.
    WorkspaceCodex,
    /// The workspace's claude directory.
    WorkspaceClaude,
    /// The workspace's agents directory.
    WorkspaceAgents,
    /// The workspace's claw directory.
    WorkspaceClaw,
    /// The runtime's own directory under the home directory.
    GlobalTrogonai,
    /// The home directory's opencode directory.
    GlobalOpencode,
    /// The home directory's codex directory.
    GlobalCodex,
    /// The home directory's claude directory.
    GlobalClaude,
    /// The home directory's agents directory.
    GlobalAgents,
    /// The home directory's claw directory.
    GlobalClaw,
}

/// A path relative to whichever root the declaring table names.
///
/// Held as text rather than a [`Path`] so a policy table can be a constant,
/// which is what keeps the default roots one readable list instead of code that
/// runs at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RootRelativePath<'a>(&'a str);

impl<'a> RootRelativePath<'a> {
    /// Names a path relative to a root.
    #[must_use]
    pub const fn new(text: &'a str) -> Self {
        Self(text)
    }

    /// The path as text.
    #[must_use]
    pub const fn as_str(&self) -> &'a str {
        self.0
    }

    /// The path, to join onto a root.
    #[must_use]
    pub fn as_path(&self) -> &'a Path {
        Path::new(self.0)
    }
}

/// One default skill root, relative to a workspace ancestor or the home
/// directory depending on which table declares the spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootSpec<'a> {
    /// Which convention this root follows.
    pub source: SkillSource,
    /// Where the root sits.
    pub path: RootRelativePath<'a>,
}

impl<'a> RootSpec<'a> {
    /// Declares a root.
    #[must_use]
    pub const fn new(source: SkillSource, path: &'a str) -> Self {
        Self {
            source,
            path: RootRelativePath::new(path),
        }
    }
}

/// Which roots a product wants searched, supplied by whoever owns that choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RootPolicy<'a> {
    /// Roots resolved against a workspace ancestor.
    pub workspace_roots: &'a [RootSpec<'a>],
    /// Source identity for the managed install directory passed to discovery.
    /// `None` excludes that directory from the policy.
    pub managed_root_source: Option<SkillSource>,
    /// Roots resolved against the home directory.
    pub global_roots: &'a [RootSpec<'a>],
}

/// Why a skill location string could not be turned into a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SkillLocationError {
    /// The namespace no longer matches the catalog that advertised this location.
    #[error("skill location namespace is stale")]
    Stale,
    /// The location string is not a skill location this catalog understands.
    #[error("skill location is invalid")]
    Invalid,
}

/// Borrows roots from the catalog retained by the active turn.
///
/// Skill and diagnostic slices live on [`crate::invocation::Catalog`] in this
/// port; only what [`SkillLocations::resolve`] needs is held here.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillLocations<'a> {
    /// Changes whenever discovery runs again, so stale locations are refused.
    pub namespace: u64,
    /// The roots that were searched, in the order their index encodes.
    pub roots: &'a [&'a Path],
}

impl SkillLocations<'_> {
    /// Turns a location into a filesystem path, or passes through a plain path.
    pub fn resolve(&self, location: &str) -> Result<PathBuf, SkillLocationError> {
        const PREFIX: &str = "skill:";
        if !location.starts_with(PREFIX) {
            return Ok(PathBuf::from(location));
        }
        let suffix = &location[PREFIX.len()..];
        if suffix.len() < 19 || suffix.as_bytes()[16] != b':' {
            return Err(SkillLocationError::Invalid);
        }
        let namespace = u64::from_str_radix(&suffix[..16], 16).map_err(|_| SkillLocationError::Invalid)?;
        if namespace != self.namespace {
            return Err(SkillLocationError::Stale);
        }
        let after_index = &suffix[17..];
        let slash = after_index.find('/').ok_or(SkillLocationError::Invalid)?;
        let index = after_index[..slash]
            .parse::<usize>()
            .map_err(|_| SkillLocationError::Invalid)?;
        if index >= self.roots.len() {
            return Err(SkillLocationError::Invalid);
        }
        let encoded_leaf = &after_index[slash + 1..];
        validate_percent_encoding(encoded_leaf)?;
        let leaf = percent_decode(encoded_leaf)?;
        validate_skill_location_leaf(&leaf)?;
        Ok(self.roots[index].join(leaf))
    }
}

fn validate_percent_encoding(encoded: &str) -> Result<(), SkillLocationError> {
    let bytes = encoded.as_bytes();
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] != b'%' {
            position += 1;
            continue;
        }
        if position + 2 >= bytes.len()
            || !bytes[position + 1].is_ascii_hexdigit()
            || !bytes[position + 2].is_ascii_hexdigit()
        {
            return Err(SkillLocationError::Invalid);
        }
        position += 3;
    }
    Ok(())
}

fn percent_decode(encoded: &str) -> Result<String, SkillLocationError> {
    let mut out = Vec::with_capacity(encoded.len());
    let bytes = encoded.as_bytes();
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] == b'%' {
            let hi = hex_digit(bytes[position + 1]).ok_or(SkillLocationError::Invalid)?;
            let lo = hex_digit(bytes[position + 2]).ok_or(SkillLocationError::Invalid)?;
            out.push((hi << 4) | lo);
            position += 3;
        } else {
            out.push(bytes[position]);
            position += 1;
        }
    }
    String::from_utf8(out).map_err(|_| SkillLocationError::Invalid)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn validate_skill_location_leaf(leaf: &str) -> Result<(), SkillLocationError> {
    if leaf.is_empty() || leaf == "." || leaf == ".." || leaf.contains(['/', '\\', '\0']) {
        return Err(SkillLocationError::Invalid);
    }
    Ok(())
}

/// The single reason a file's metadata may not be acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidMetadataCause {
    /// Frontmatter opened and never closed.
    MissingClosingDelimiter,
    /// No name was declared, or the declared name was empty.
    MissingName,
    /// A recognised key was declared twice.
    DuplicateRecognizedKey,
    /// The name is not usable as a directory name.
    InvalidName,
    /// The name is longer than [`MAX_NAME_BYTES`].
    NameTooLong,
    /// The description is longer than [`MAX_DESCRIPTION_BYTES`].
    DescriptionTooLong,
    /// A value opened a quote it did not close.
    MalformedQuote,
    /// A value used a YAML form this parser does not recognise.
    UnsupportedMultiline,
    /// A value was not valid UTF-8.
    InvalidUtf8,
    /// A value carried a control byte.
    ControlByte,
}

/// What a parse found at the top of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataStatus {
    /// The file did not open with frontmatter, so it has no declared metadata.
    NoFrontmatter,
    /// The frontmatter parsed, and the declared metadata may be acted on.
    Valid,
    /// The frontmatter parsed to a refusal.
    Invalid(InvalidMetadataCause),
}

/// Which block scalar form a description used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockStyle {
    /// `>`: fold lines together, keep one trailing newline.
    FoldedClip,
    /// `>-`: fold lines together, no trailing newline.
    FoldedStrip,
    /// `|`: keep the line breaks, keep one trailing newline.
    LiteralClip,
}

/// How to turn a block scalar's raw lines into the description they mean.
///
/// A recipe rather than the decoded text, because a directory scan measures
/// hundreds of descriptions and keeps a handful: [`BlockDescription::decode`]
/// is the only thing here that allocates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockDescription {
    style: BlockStyle,
    base_indent: usize,
    decoded_len: usize,
}

impl BlockDescription {
    /// How many bytes decoding will produce.
    #[must_use]
    pub const fn decoded_len(&self) -> usize {
        self.decoded_len
    }

    /// Decodes the raw block this recipe was measured from.
    ///
    /// `raw` must be the slice [`ParsedSkillFile::description`] reported
    /// alongside this recipe. A recipe only survives on a valid parse, and a
    /// valid parse has already rejected invalid UTF-8, so the replacement path
    /// is unreachable; it is here because the alternative is a panic reachable
    /// from a file on disk.
    #[must_use]
    pub fn decode(&self, raw: &[u8]) -> String {
        let mut bytes = Vec::with_capacity(self.decoded_len);
        let written = decode_block_description(raw, self.base_indent, self.style, Some(&mut bytes));
        debug_assert_eq!(written, self.decoded_len);
        String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }
}

/// What one skill file says, borrowed out of the bytes it was parsed from.
///
/// The values stay bytes because a file that declares an invalid name is still
/// reported with the name it declared, and that is what makes the refusal
/// legible to whoever has to fix the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedSkillFile<'a> {
    /// The declared name, if any line declared one.
    pub name: Option<&'a [u8]>,
    /// The declared description: the value for a plain scalar, the raw block
    /// for a block scalar.
    pub description: Option<&'a [u8]>,
    /// How to decode [`ParsedSkillFile::description`], when it is a block.
    pub description_block: Option<BlockDescription>,
    /// Everything after the frontmatter, or the whole file when there is none.
    pub body: &'a [u8],
    /// Whether the metadata may be acted on.
    pub status: MetadataStatus,
}

/// Metadata a caller may act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillMetadata<'a> {
    name: &'a str,
    description: &'a [u8],
    description_block: Option<BlockDescription>,
}

impl<'a> SkillMetadata<'a> {
    /// The skill's name.
    #[must_use]
    pub const fn name(&self) -> &'a str {
        self.name
    }

    /// How many bytes the description decodes to.
    #[must_use]
    pub fn description_len(&self) -> usize {
        match self.description_block {
            Some(block) => block.decoded_len(),
            None => self.description.len(),
        }
    }

    /// The description, decoded if it was a block.
    ///
    /// Borrowed for a plain scalar, which is the common case, so listing a
    /// directory of skills does not copy every description it shows.
    #[must_use]
    pub fn description(&self) -> Cow<'a, str> {
        match self.description_block {
            Some(block) => Cow::Owned(block.decode(self.description)),
            None => String::from_utf8_lossy(self.description),
        }
    }
}

/// One validity answer, shared by discovery and installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillMetadataResult<'a> {
    /// Metadata a caller may act on.
    Valid(SkillMetadata<'a>),
    /// Why the file was refused.
    Invalid(InvalidMetadataCause),
}

/// Turns a parse into the metadata a caller acts on, or the reason it cannot.
///
/// `fallback_name` names the file's own directory, which is what a skill
/// written before frontmatter existed is called. It is validated the same way a
/// declared name is, so a directory name that would escape the skills root is
/// refused rather than followed.
#[must_use]
pub fn resolve_metadata<'a>(parsed: ParsedSkillFile<'a>, fallback_name: &'a str) -> SkillMetadataResult<'a> {
    match parsed.status {
        MetadataStatus::NoFrontmatter => match invalid_skill_name_cause(fallback_name.as_bytes()) {
            Some(cause) => SkillMetadataResult::Invalid(cause),
            None => SkillMetadataResult::Valid(SkillMetadata {
                name: fallback_name,
                description: b"",
                description_block: None,
            }),
        },
        MetadataStatus::Valid => {
            let declared = parsed.name.unwrap_or(b"");
            match std::str::from_utf8(declared) {
                Ok(name) => SkillMetadataResult::Valid(SkillMetadata {
                    name,
                    description: parsed.description.unwrap_or(b""),
                    description_block: parsed.description_block,
                }),
                Err(_) => SkillMetadataResult::Invalid(InvalidMetadataCause::InvalidUtf8),
            }
        }
        MetadataStatus::Invalid(cause) => SkillMetadataResult::Invalid(cause),
    }
}

/// Reads one skill file's frontmatter.
///
/// Every reported slice borrows `content`, so a scan that rejects a candidate
/// has allocated nothing for it.
#[must_use]
pub fn parse_skill_file(content: &[u8]) -> ParsedSkillFile<'_> {
    let Some(header_start) = frontmatter_header_start(content) else {
        return ParsedSkillFile {
            name: None,
            description: None,
            description_block: None,
            body: content,
            status: MetadataStatus::NoFrontmatter,
        };
    };
    let Some(closing) = find_closing_delimiter(content, header_start) else {
        return ParsedSkillFile {
            name: None,
            description: None,
            description_block: None,
            body: content,
            status: MetadataStatus::Invalid(InvalidMetadataCause::MissingClosingDelimiter),
        };
    };

    let header = &content[header_start..closing.header_end];
    let body = trim_start_line_breaks(&content[closing.body_start..]);

    let mut name: Option<&[u8]> = None;
    let mut description: Option<&[u8]> = None;
    let mut description_block: Option<BlockDescription> = None;
    let mut invalid_cause: Option<InvalidMetadataCause> = None;
    let mut saw_name = false;
    let mut saw_description = false;
    let mut previous_line_recognized = false;

    let mut line_offset = 0;
    while let Some(line) = header_line_at(header, line_offset) {
        line_offset = line.next;
        let trimmed = trim_inline_space(line.bytes);
        if trimmed.is_empty() || trimmed[0] == b'#' {
            continue;
        }
        if previous_line_recognized && matches!(line.bytes[0], b' ' | b'\t') {
            set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::UnsupportedMultiline);
            previous_line_recognized = false;
            continue;
        }

        let Some(colon_idx) = trimmed.iter().position(|byte| *byte == b':') else {
            previous_line_recognized = false;
            continue;
        };
        let key = trim_inline_space(&trimmed[..colon_idx]);
        let raw_value = trim_inline_space(&trimmed[colon_idx + 1..]);

        if key == b"name" {
            previous_line_recognized = true;
            if saw_name {
                set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::DuplicateRecognizedKey);
            }
            saw_name = true;
            let parsed_value = parse_recognized_value(raw_value);
            name = Some(parsed_value.value);
            if let Some(cause) = parsed_value.invalid_cause {
                set_first_invalid_cause(&mut invalid_cause, cause);
            }
        } else if key == b"description" {
            if saw_description {
                set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::DuplicateRecognizedKey);
            }
            saw_description = true;
            if let Some(style) = block_description_style(raw_value) {
                let parsed_block = parse_block_description(header, line_offset, style);
                description = Some(parsed_block.value);
                description_block = Some(parsed_block.block);
                line_offset = parsed_block.next_offset;
                previous_line_recognized = false;
                if let Some(cause) = parsed_block.invalid_cause {
                    set_first_invalid_cause(&mut invalid_cause, cause);
                }
            } else {
                previous_line_recognized = true;
                let parsed_value = parse_recognized_value(raw_value);
                description = Some(parsed_value.value);
                description_block = None;
                if let Some(cause) = parsed_value.invalid_cause {
                    set_first_invalid_cause(&mut invalid_cause, cause);
                }
            }
        } else {
            previous_line_recognized = false;
        }
    }

    match name {
        Some(skill_name) => {
            if let Some(cause) = invalid_skill_name_cause(skill_name) {
                set_first_invalid_cause(&mut invalid_cause, cause);
            }
        }
        None => set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::MissingName),
    }
    if description_block.is_none()
        && let Some(skill_description) = description
    {
        if skill_description.len() > MAX_DESCRIPTION_BYTES {
            set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::DescriptionTooLong);
        } else if let Some(cause) = invalid_text_cause(skill_description) {
            set_first_invalid_cause(&mut invalid_cause, cause);
        }
    }
    if invalid_cause.is_some() {
        description_block = None;
    }

    ParsedSkillFile {
        name,
        description,
        description_block,
        body,
        status: match invalid_cause {
            Some(cause) => MetadataStatus::Invalid(cause),
            None => MetadataStatus::Valid,
        },
    }
}

/// One frontmatter line, with its trailing carriage return already gone.
struct HeaderLine<'a> {
    start: usize,
    bytes: &'a [u8],
    next: usize,
}

fn header_line_at(header: &[u8], start: usize) -> Option<HeaderLine<'_>> {
    if start >= header.len() {
        return None;
    }
    let newline_offset = header[start..].iter().position(|byte| *byte == b'\n');
    let line_end = newline_offset.map_or(header.len(), |offset| start + offset);
    let raw_line = &header[start..line_end];
    let bytes = match raw_line.split_last() {
        Some((b'\r', head)) => head,
        _ => raw_line,
    };
    Some(HeaderLine {
        start,
        bytes,
        next: if newline_offset.is_some() {
            line_end + 1
        } else {
            line_end
        },
    })
}

/// A block scalar, measured but not decoded.
struct ParsedBlockDescription<'a> {
    value: &'a [u8],
    block: BlockDescription,
    next_offset: usize,
    invalid_cause: Option<InvalidMetadataCause>,
}

fn parse_block_description(header: &[u8], start: usize, style: BlockStyle) -> ParsedBlockDescription<'_> {
    let mut base_indent: Option<usize> = None;
    let mut invalid_cause: Option<InvalidMetadataCause> = None;
    let mut can_decode = true;
    let mut line_offset = start;
    let mut block_end = header.len();

    while let Some(line) = header_line_at(header, line_offset) {
        line_offset = line.next;
        if is_structural_blank(line.bytes) {
            continue;
        }

        let indent = leading_space_count(line.bytes);
        if indent == 0 {
            if line.bytes[0] == b'\t' {
                set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::UnsupportedMultiline);
                can_decode = false;
                continue;
            }
            block_end = line.start;
            line_offset = line.start;
            break;
        }
        if line.bytes.get(indent) == Some(&b'\t') {
            set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::UnsupportedMultiline);
            can_decode = false;
            continue;
        }

        match base_indent {
            Some(established_indent) if indent < established_indent => {
                set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::UnsupportedMultiline);
                can_decode = false;
                continue;
            }
            Some(_) => {}
            None => base_indent = Some(indent),
        }

        let content_line = &line.bytes[base_indent.unwrap_or(indent)..];
        if let Some(cause) = invalid_text_cause(content_line) {
            set_first_invalid_cause(&mut invalid_cause, cause);
        }
    }

    let raw_value = &header[start..block_end];
    let decoded_len = if can_decode {
        decode_block_description(raw_value, base_indent.unwrap_or(0), style, None)
    } else {
        0
    };
    if decoded_len > MAX_DESCRIPTION_BYTES {
        set_first_invalid_cause(&mut invalid_cause, InvalidMetadataCause::DescriptionTooLong);
    }

    ParsedBlockDescription {
        value: raw_value,
        block: BlockDescription {
            style,
            base_indent: base_indent.unwrap_or(0),
            decoded_len,
        },
        next_offset: line_offset,
        invalid_cause,
    }
}

fn block_description_style(value: &[u8]) -> Option<BlockStyle> {
    match value {
        b">" => Some(BlockStyle::FoldedClip),
        b">-" => Some(BlockStyle::FoldedStrip),
        b"|" => Some(BlockStyle::LiteralClip),
        _ => None,
    }
}

fn is_structural_blank(line: &[u8]) -> bool {
    trim_inline_space(line).is_empty()
}

fn leading_space_count(line: &[u8]) -> usize {
    line.iter().position(|byte| *byte != b' ').unwrap_or(line.len())
}

fn trim_inline_space(value: &[u8]) -> &[u8] {
    let start = value
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
        .map_or(start, |index| index + 1);
    &value[start..end]
}

fn trim_start_line_breaks(value: &[u8]) -> &[u8] {
    let start = value
        .iter()
        .position(|byte| !matches!(byte, b'\r' | b'\n'))
        .unwrap_or(value.len());
    &value[start..]
}

/// Measures and writes the same decode, so the two can never disagree.
struct DescriptionEmitter<'a> {
    output: Option<&'a mut Vec<u8>>,
    len: usize,
}

impl DescriptionEmitter<'_> {
    fn write(&mut self, value: &[u8]) {
        self.len = self.len.saturating_add(value.len());
        if let Some(output) = self.output.as_mut() {
            output.extend_from_slice(value);
        }
    }
}

fn decode_block_description(raw: &[u8], base_indent: usize, style: BlockStyle, output: Option<&mut Vec<u8>>) -> usize {
    let mut last_nonblank_next = 0;
    let mut line_offset = 0;
    while let Some(line) = header_line_at(raw, line_offset) {
        line_offset = line.next;
        if !is_structural_blank(line.bytes) {
            last_nonblank_next = line.next;
        }
    }
    if last_nonblank_next == 0 {
        return 0;
    }

    let mut emitter = DescriptionEmitter { output, len: 0 };
    let mut previous_nonblank = false;
    let mut first = true;
    line_offset = 0;
    while line_offset < last_nonblank_next {
        let Some(line) = header_line_at(raw, line_offset) else {
            break;
        };
        line_offset = line.next;
        let nonblank = !is_structural_blank(line.bytes);
        if !first {
            let separator: &[u8] = match style {
                BlockStyle::LiteralClip => b"\n",
                BlockStyle::FoldedClip | BlockStyle::FoldedStrip => {
                    if previous_nonblank && nonblank {
                        b" "
                    } else {
                        b"\n"
                    }
                }
            };
            emitter.write(separator);
        }
        if nonblank {
            emitter.write(line.bytes.get(base_indent..).unwrap_or(b""));
        }
        previous_nonblank = nonblank;
        first = false;
    }
    match style {
        BlockStyle::FoldedClip | BlockStyle::LiteralClip => emitter.write(b"\n"),
        BlockStyle::FoldedStrip => {}
    }
    emitter.len
}

/// Where the frontmatter ends and the body begins.
struct ClosingDelimiter {
    header_end: usize,
    body_start: usize,
}

/// Where the frontmatter's first line starts, if the file opens with one.
#[must_use]
pub fn frontmatter_header_start(content: &[u8]) -> Option<usize> {
    if content.starts_with(b"---\r\n") {
        return Some(5);
    }
    if content.starts_with(b"---\n") {
        return Some(4);
    }
    if content == b"---" {
        return Some(3);
    }
    None
}

/// Finds the closing delimiter one chunk at a time, without buffering the file.
///
/// A reader that only wants metadata must not pay for a body, so the scan
/// remembers the four bytes that could make the current line a delimiter and
/// nothing else. Its answer agrees with [`find_closing_delimiter`] on every
/// input, which is what lets the bounded read hand its result to
/// [`parse_skill_file`].
struct SkillMetadataScanner {
    offset: usize,
    line_prefix: [u8; 4],
    line_len: usize,
}

impl SkillMetadataScanner {
    const fn new(header_start: usize) -> Self {
        Self {
            offset: header_start,
            line_prefix: [0; 4],
            line_len: 0,
        }
    }

    fn scan(&mut self, content: &[u8], complete: bool) -> bool {
        while let Some(byte) = content.get(self.offset).copied() {
            self.offset += 1;
            if byte == b'\n' {
                let closing = self.is_closing_line(true);
                self.line_len = 0;
                if closing {
                    return true;
                }
                continue;
            }
            if let Some(slot) = self.line_prefix.get_mut(self.line_len) {
                *slot = byte;
            }
            self.line_len += 1;
        }
        complete && self.is_closing_line(false)
    }

    fn is_closing_line(&self, newline_terminated: bool) -> bool {
        if self.line_len == 3 && &self.line_prefix[..3] == b"---" {
            return true;
        }
        newline_terminated && self.line_len == 4 && self.line_prefix == *b"---\r"
    }
}

/// A bounded metadata read that did not happen.
#[derive(Debug, thiserror::Error)]
pub enum MetadataPrefixError {
    /// The host refused the read.
    #[error(transparent)]
    Read(#[from] FsError),
    /// The file ended before the size it reported.
    #[error("file ended before its reported size")]
    UnexpectedEndOfFile,
    /// The frontmatter did not close within [`MAX_FRONTMATTER_BYTES`].
    #[error("frontmatter is longer than {MAX_FRONTMATTER_BYTES} bytes")]
    StreamTooLong,
}

/// Reads enough of a file to parse its frontmatter, and no more.
///
/// `file_size` is what the caller's stat reported. A file whose frontmatter
/// does not close inside [`MAX_FRONTMATTER_BYTES`] is refused rather than read,
/// because a scan walking a workspace must not be made to buffer whatever
/// happens to be sitting in a directory it was pointed at.
pub async fn read_metadata_prefix(
    files: &dyn FileSystem,
    path: &Path,
    file_size: u64,
) -> Result<Vec<u8>, MetadataPrefixError> {
    let content = files.read_prefix(path, metadata_prefix_len(file_size)).await?;
    bounded_metadata(content, file_size)
}

/// [`read_metadata_prefix`] for a file already held open, sized by the handle.
pub(crate) async fn read_opened_metadata_prefix(file: &dyn OpenedRegularFile) -> Result<Vec<u8>, MetadataPrefixError> {
    let file_size = file.metadata().await?.len;
    let content = file.read_prefix(metadata_prefix_len(file_size)).await?;
    bounded_metadata(content, file_size)
}

/// How much of a file its metadata may need: one byte past the bound shows that
/// the file goes on.
fn metadata_prefix_len(file_size: u64) -> usize {
    let bound = MAX_FRONTMATTER_BYTES + 1;
    usize::try_from(file_size).unwrap_or(bound).min(bound)
}

/// `content` once it is known to be whole and to close its frontmatter.
fn bounded_metadata(content: Vec<u8>, file_size: u64) -> Result<Vec<u8>, MetadataPrefixError> {
    if content.len() < metadata_prefix_len(file_size) {
        return Err(MetadataPrefixError::UnexpectedEndOfFile);
    }

    let complete = u64::try_from(content.len()).is_ok_and(|read| read == file_size);
    let metadata_complete = match frontmatter_header_start(&content) {
        Some(header_start) => SkillMetadataScanner::new(header_start).scan(&content, complete),
        None => true,
    };
    if !metadata_complete && !complete {
        return Err(MetadataPrefixError::StreamTooLong);
    }
    Ok(content)
}

fn find_closing_delimiter(content: &[u8], header_start: usize) -> Option<ClosingDelimiter> {
    let mut line_start = header_start;
    while line_start <= content.len() {
        let newline_offset = content[line_start..].iter().position(|byte| *byte == b'\n');
        let line_end = newline_offset.map_or(content.len(), |offset| line_start + offset);
        let raw_line = &content[line_start..line_end];
        let line = match raw_line.split_last() {
            Some((b'\r', head)) if newline_offset.is_some() => head,
            _ => raw_line,
        };

        if line == b"---" {
            return Some(ClosingDelimiter {
                header_end: line_start,
                body_start: if newline_offset.is_some() {
                    line_end + 1
                } else {
                    line_end
                },
            });
        }
        newline_offset?;
        line_start = line_end + 1;
    }
    None
}

/// A recognised key's value, and whatever made it unusable.
struct ParsedRecognizedValue<'a> {
    value: &'a [u8],
    invalid_cause: Option<InvalidMetadataCause>,
}

fn parse_recognized_value(value: &[u8]) -> ParsedRecognizedValue<'_> {
    if matches!(value.first(), Some(b'|' | b'>')) {
        return ParsedRecognizedValue {
            value,
            invalid_cause: Some(InvalidMetadataCause::UnsupportedMultiline),
        };
    }

    let starts_with_quote = matches!(value.first(), Some(b'\'' | b'"'));
    let ends_with_quote = matches!(value.last(), Some(b'\'' | b'"'));
    if starts_with_quote || ends_with_quote {
        if value.len() >= 2 && value.first() == value.last() {
            return ParsedRecognizedValue {
                value: &value[1..value.len() - 1],
                invalid_cause: None,
            };
        }
        return ParsedRecognizedValue {
            value,
            invalid_cause: Some(InvalidMetadataCause::MalformedQuote),
        };
    }
    ParsedRecognizedValue {
        value,
        invalid_cause: None,
    }
}

/// Keeps the first refusal, because the first one is the one a person can act
/// on: a later cause is usually a consequence of the earlier one.
fn set_first_invalid_cause(current: &mut Option<InvalidMetadataCause>, cause: InvalidMetadataCause) {
    if current.is_none() {
        *current = Some(cause);
    }
}

fn invalid_text_cause(value: &[u8]) -> Option<InvalidMetadataCause> {
    if std::str::from_utf8(value).is_err() {
        return Some(InvalidMetadataCause::InvalidUtf8);
    }
    if value.iter().any(|byte| *byte < 0x20 || *byte == 0x7f) {
        return Some(InvalidMetadataCause::ControlByte);
    }
    None
}

/// Why a name may not be used, or `None` when it may.
#[must_use]
pub fn invalid_skill_name_cause(name: &[u8]) -> Option<InvalidMetadataCause> {
    if name.is_empty() {
        return Some(InvalidMetadataCause::MissingName);
    }
    if name.len() > MAX_NAME_BYTES {
        return Some(InvalidMetadataCause::NameTooLong);
    }
    if let Some(cause) = invalid_text_cause(name) {
        return Some(cause);
    }
    if validate_managed_skill_name(name).is_err() {
        return Some(InvalidMetadataCause::InvalidName);
    }
    None
}

/// A name that cannot be a directory under the managed skills root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a usable skill directory name")]
pub struct InvalidSkillNameError;

/// The former name of [`InvalidSkillNameError`].
pub type InvalidSkillName = InvalidSkillNameError;

/// Checks that a name can only ever name a directory directly inside the root
/// it is joined to.
///
/// A skill's name becomes a path, so a name carrying a separator or a parent
/// reference is a write outside the skills root wearing a skill's clothes.
pub fn validate_managed_skill_name(name: &[u8]) -> Result<(), InvalidSkillNameError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(InvalidSkillNameError);
    }
    if name == b"." || name == b".." {
        return Err(InvalidSkillNameError);
    }
    if name.iter().any(|byte| matches!(byte, b'/' | b'\\')) {
        return Err(InvalidSkillNameError);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
