//! The line-numbered excerpt a file read hands to the model.

use std::fmt;

use trogonai_harness_types::ReadCoverage;

/// Which lines of a file a read asked for.
///
/// Both fields are one-based line numbers with no zero case, because "start at
/// line 0" and "give me 0 lines" are questions with no answer rather than
/// requests with an empty result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineWindow {
    start_line: usize,
    line_count: usize,
}

impl LineWindow {
    /// Lines returned when a call names no count.
    pub const DEFAULT_LINE_COUNT: usize = 400;

    /// The most lines any call may ask for, however it asks.
    ///
    /// Separate from the per-call default so a file of very short lines cannot
    /// spend a whole turn's context on one read.
    pub const MAX_LINE_COUNT: usize = 2000;

    /// The window a call describes, or why it describes none.
    ///
    /// A count above [`LineWindow::MAX_LINE_COUNT`] is lowered rather than
    /// refused: the caller asked for more than it may have, which is answerable,
    /// unlike asking for none.
    pub fn new(start_line: Option<usize>, line_count: Option<usize>) -> Result<Self, WindowError> {
        let start_line = match start_line {
            None => 1,
            Some(0) => {
                return Err(WindowError::NotPositive { field: "start_line" });
            }
            Some(value) => value,
        };
        let line_count = match line_count {
            None => Self::DEFAULT_LINE_COUNT,
            Some(0) => {
                return Err(WindowError::NotPositive { field: "line_count" });
            }
            Some(value) => value.min(Self::MAX_LINE_COUNT),
        };
        Ok(Self { start_line, line_count })
    }

    /// The whole file, as far as the default bounds reach.
    #[must_use]
    pub fn first_page() -> Self {
        Self {
            start_line: 1,
            line_count: Self::DEFAULT_LINE_COUNT,
        }
    }

    /// The first line the model sees, one-based.
    #[must_use]
    pub const fn start_line(self) -> usize {
        self.start_line
    }

    /// How many lines the model sees at most.
    #[must_use]
    pub const fn line_count(self) -> usize {
        self.line_count
    }

    /// The same window under a configured ceiling on lines per read.
    #[must_use]
    fn under(self, limits: ReadLimits) -> Self {
        Self {
            start_line: self.start_line,
            line_count: self.line_count.min(limits.max_lines),
        }
    }
}

/// Why a call described no window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WindowError {
    /// A line field was present and not a positive number.
    #[error("read_file field \"{field}\" must be a positive integer")]
    NotPositive {
        /// The field as the model named it.
        field: &'static str,
    },
}

/// What a read may spend on one result.
///
/// Three separate ceilings because a file can be too large in three unrelated
/// ways: too many lines, one line too long, or too many bytes across lines that
/// are each unremarkable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLimits {
    /// Lines returned at most, whatever the call asked for.
    pub max_lines: usize,
    /// Characters kept from any one line before it is clipped.
    pub max_line_length: usize,
    /// Bytes the rendered lines may occupy.
    pub max_output_bytes: usize,
}

impl ReadLimits {
    /// The ceilings applied when nothing is configured.
    ///
    /// `max_output_bytes` keeps one result inside common model input limits
    /// without a tokenizer: bytes are a poor proxy for tokens but a cheap one,
    /// and the notice explains the shortfall either way.
    pub const DEFAULT: Self = Self {
        max_lines: LineWindow::DEFAULT_LINE_COUNT,
        max_line_length: 2000,
        max_output_bytes: 256 * 1024,
    };
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What is appended to a line that did not fit.
const LINE_TRUNCATED_SUFFIX: &str = "... (line truncated)";

/// How much of a file the bytes in hand are.
///
/// A read stops at a byte ceiling long before it stops at a line ceiling, and the two are not
/// the same shortfall: a window that showed 400 of 900 lines can be widened by asking for more
/// lines, while a snapshot that stopped at ten megabytes has a line count that is only a floor.
/// The notice has to say which one happened, because the model decides what to ask for next
/// from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotExtent {
    /// The bytes are the whole file.
    WholeFile,
    /// Reading stopped at a ceiling before the end of the file.
    CappedBeforeEnd,
}

/// The bytes a read has in hand, and whether they are all of them.
///
/// The two travel together because neither answers anything alone: text without
/// its extent renders a notice that promises a total it does not have, and an
/// extent without text renders nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSnapshot<'a> {
    text: &'a str,
    extent: SnapshotExtent,
}

impl<'a> FileSnapshot<'a> {
    /// A snapshot that reached the end of the file.
    #[must_use]
    pub const fn whole(text: &'a str) -> Self {
        Self {
            text,
            extent: SnapshotExtent::WholeFile,
        }
    }

    /// A snapshot that stopped at a ceiling before the end of the file.
    #[must_use]
    pub const fn capped(text: &'a str) -> Self {
        Self {
            text,
            extent: SnapshotExtent::CappedBeforeEnd,
        }
    }

    /// How much of the file these bytes are.
    #[must_use]
    pub const fn extent(&self) -> SnapshotExtent {
        self.extent
    }
}

/// One line as the model will see it, already clipped.
#[derive(Debug)]
struct LineRecord {
    number: usize,
    text: String,
}

/// The running cost of what has been kept so far.
#[derive(Debug)]
struct DisplayBudget {
    bytes: usize,
}

/// A rendered excerpt of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    text: String,
    coverage: ReadCoverage,
}

impl Excerpt {
    /// Reads a window out of already-decoded text and renders it.
    ///
    /// `path` is quoted back verbatim, so it should be workspace-relative where
    /// the file is inside the workspace and absolute where it is not: the model
    /// uses it to name the file again in the next call.
    #[must_use]
    pub fn render(path: &str, snapshot: FileSnapshot<'_>, window: LineWindow, limits: ReadLimits) -> Self {
        let window = window.under(limits);
        let scan = select_lines(snapshot.text, window, limits);
        let whole_snapshot = snapshot.extent == SnapshotExtent::WholeFile;
        let model_view_covers_snapshot =
            !scan.display_truncated && window.start_line == 1 && scan.records.len() == scan.total_lines;
        let coverage = if !whole_snapshot {
            ReadCoverage::Partial
        } else if model_view_covers_snapshot {
            ReadCoverage::FileShown
        } else {
            ReadCoverage::FileHashed
        };

        let mut text = format!("<path>{path}</path>\n<content>\n");
        if scan.records.is_empty() {
            if scan.total_lines > 0 && window.start_line > scan.total_lines {
                text.push_str(&format!(
                    "... [start_line {} is beyond end of file; total lines {}]\n",
                    window.start_line, scan.total_lines
                ));
            }
        } else {
            write_records(&mut text, &scan.records);
        }

        if !coverage.covers_model_view() && (!scan.records.is_empty() || scan.display_truncated) {
            let shown = scan.records.len();
            let total = scan.total_lines;
            text.push_str(&if whole_snapshot {
                format!("... [showing {shown} of {total} lines; use start_line/line_count to read more.]\n")
            } else {
                format!("... [showing {shown} of at least {total} lines; file snapshot was capped before EOF.]\n")
            });
        }
        text.push_str("</content>");

        Self { text, coverage }
    }

    /// The envelope the model receives.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the model saw every line of the file.
    ///
    /// False whenever anything was left out, including a single line clipped for
    /// length. What reads this is the freshness record behind an edit: a mutation
    /// authorized against a partial view is authorized against something the
    /// model never saw.
    #[must_use]
    pub fn covers_whole_file(&self) -> bool {
        self.coverage.covers_model_view()
    }

    /// How much of the file this excerpt and the snapshot behind it covered.
    ///
    /// What a later overwrite is checked against. Distinct from
    /// [`Excerpt::covers_whole_file`] in the case that matters: a snapshot cut
    /// off at a byte ceiling covers neither the view nor the file, and its digest
    /// describes a prefix that no longer stands for the file at all.
    #[must_use]
    pub const fn coverage(&self) -> ReadCoverage {
        self.coverage
    }

    /// The envelope, owned.
    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }
}

impl fmt::Display for Excerpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// What one pass over the file found.
struct Scan {
    records: Vec<LineRecord>,
    total_lines: usize,
    display_truncated: bool,
}

fn select_lines(contents: &str, window: LineWindow, limits: ReadLimits) -> Scan {
    let mut records: Vec<LineRecord> = Vec::new();
    let mut budget = DisplayBudget { bytes: 0 };
    let mut total_lines = 0;
    let mut display_truncated = false;
    let mut stopped = false;

    // The scan runs to the end of the file even once it has stopped keeping
    // lines, because the notice quotes a total, and a total counted only as far
    // as the window reached would always equal the window.
    for (number, line) in numbered_lines(contents) {
        total_lines = number;
        if stopped || number < window.start_line {
            continue;
        }
        if records.len() >= window.line_count {
            display_truncated = true;
            stopped = true;
            continue;
        }

        let kept = crate::backward_boundary(line, limits.max_line_length);
        let clipped = kept < line.len();
        let display_len = kept + if clipped { LINE_TRUNCATED_SUFFIX.len() } else { 0 };
        let rendered = budget.bytes + rendered_line_bytes(digit_count(number), display_len);
        if rendered > limits.max_output_bytes {
            display_truncated = true;
            stopped = true;
            continue;
        }

        let mut text = line[..kept].to_string();
        if clipped {
            display_truncated = true;
            text.push_str(LINE_TRUNCATED_SUFFIX);
        }
        records.push(LineRecord { number, text });
        budget.bytes = rendered;
    }

    Scan {
        records,
        total_lines,
        display_truncated,
    }
}

/// The file's lines, numbered from one.
///
/// A file ending in a newline has no empty last line: the newline terminates the
/// line before it rather than opening another. `str::lines` agrees about that but
/// also strips a carriage return, which would silently convert a CRLF file into
/// an LF one in the only view the model gets of it.
fn numbered_lines(contents: &str) -> impl Iterator<Item = (usize, &str)> {
    let body = contents.strip_suffix('\n').unwrap_or(contents);
    (!contents.is_empty())
        .then(|| body.split('\n'))
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, line)| (index + 1, line))
}

/// Renders each kept line as its number, a colon and a space, then its text.
///
/// The separator is chosen so that it cannot be taken for file content. A tab after the number
/// read as part of the line: models copied it into the code they wrote, indenting every line of
/// the file, and counted the number as the first column of a data file.
fn write_records(out: &mut String, records: &[LineRecord]) {
    for record in records {
        out.push_str(&record.number.to_string());
        out.push_str(LINE_NUMBER_SEPARATOR);
        out.push_str(&record.text);
        out.push('\n');
    }
}

/// What follows a line's number in the rendered excerpt.
const LINE_NUMBER_SEPARATOR: &str = ": ";

/// What one line costs once rendered: the number, the separator, the text, the break.
const fn rendered_line_bytes(digits: usize, text_len: usize) -> usize {
    digits + LINE_NUMBER_SEPARATOR.len() + text_len + 1
}

const fn digit_count(value: usize) -> usize {
    let mut remaining = value;
    let mut count = 1;
    while remaining >= 10 {
        remaining /= 10;
        count += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(contents: &str, window: LineWindow) -> String {
        Excerpt::render("a.txt", FileSnapshot::whole(contents), window, ReadLimits::DEFAULT).into_text()
    }

    #[test]
    fn a_file_the_model_sees_whole_carries_no_notice() {
        let excerpt = Excerpt::render(
            "a.txt",
            FileSnapshot::whole("one\ntwo\n"),
            LineWindow::first_page(),
            ReadLimits::DEFAULT,
        );
        assert_eq!(
            excerpt.as_str(),
            "<path>a.txt</path>\n<content>\n1: one\n2: two\n</content>"
        );
        assert!(excerpt.covers_whole_file());
    }

    #[test]
    fn a_window_that_stops_short_says_how_much_it_left() {
        let contents = (1..=5).map(|n| format!("line{n}\n")).collect::<String>();
        let window = LineWindow::new(Some(2), Some(2)).expect("a positive window");
        let excerpt = Excerpt::render("a.txt", FileSnapshot::whole(&contents), window, ReadLimits::DEFAULT);
        assert!(excerpt.as_str().contains("2: line2\n3: line3\n"));
        assert!(
            excerpt
                .as_str()
                .contains("... [showing 2 of 5 lines; use start_line/line_count to read more.]\n")
        );
        assert!(!excerpt.covers_whole_file());
    }

    #[test]
    fn a_line_number_is_set_off_by_a_colon_that_no_line_of_the_file_carries() {
        let contents = (1..=11).map(|n| format!("\tline{n}\n")).collect::<String>();
        let text = render(&contents, LineWindow::first_page());
        assert!(text.contains("\n8: \tline8\n"), "{text}");
        assert!(text.contains("\n10: \tline10\n"), "{text}");
    }

    #[test]
    fn a_window_beginning_past_the_end_says_where_the_end_is() {
        let text = render("one\ntwo\n", LineWindow::new(Some(9), None).expect("positive"));
        assert!(
            text.contains("... [start_line 9 is beyond end of file; total lines 2]\n"),
            "{text}"
        );
        assert!(
            !text.contains("showing 0 of"),
            "nothing was shown, so there is nothing to say was shortened: {text}"
        );
    }

    #[test]
    fn an_empty_file_is_shown_whole_rather_than_reported_as_missing_lines() {
        let excerpt = Excerpt::render(
            "a.txt",
            FileSnapshot::whole(""),
            LineWindow::first_page(),
            ReadLimits::DEFAULT,
        );
        assert_eq!(excerpt.as_str(), "<path>a.txt</path>\n<content>\n</content>");
        assert!(excerpt.covers_whole_file());
    }

    #[test]
    fn a_line_too_long_to_show_is_clipped_and_marked_as_clipped() {
        let limits = ReadLimits {
            max_line_length: 4,
            ..ReadLimits::DEFAULT
        };
        let excerpt = Excerpt::render(
            "a.txt",
            FileSnapshot::whole("abcdefgh\n"),
            LineWindow::first_page(),
            limits,
        );
        assert!(
            excerpt.as_str().contains("1: abcd... (line truncated)\n"),
            "{}",
            excerpt.as_str()
        );
        assert!(
            !excerpt.covers_whole_file(),
            "every line was shown but not all of one of them"
        );
    }

    #[test]
    fn clipping_a_line_never_splits_a_character() {
        let limits = ReadLimits {
            max_line_length: 5,
            ..ReadLimits::DEFAULT
        };
        let excerpt = Excerpt::render("a.txt", FileSnapshot::whole("🙂🙂\n"), LineWindow::first_page(), limits);
        assert!(
            excerpt.as_str().contains("1: 🙂... (line truncated)\n"),
            "{}",
            excerpt.as_str()
        );
    }

    #[test]
    fn a_carriage_return_survives_into_what_the_model_reads() {
        let text = render("one\r\ntwo\r\n", LineWindow::first_page());
        assert!(text.contains("1: one\r\n"), "{text:?}");
    }

    #[test]
    fn lines_that_are_each_small_still_stop_at_the_byte_ceiling() {
        let contents = (1..=100).map(|n| format!("line{n}\n")).collect::<String>();
        let limits = ReadLimits {
            max_output_bytes: 40,
            ..ReadLimits::DEFAULT
        };
        let excerpt = Excerpt::render(
            "a.txt",
            FileSnapshot::whole(&contents),
            LineWindow::first_page(),
            limits,
        );
        assert!(!excerpt.covers_whole_file());
        assert!(
            excerpt.as_str().contains("of 100 lines"),
            "the total is counted past where the window stopped: {}",
            excerpt.as_str()
        );
    }

    #[test]
    fn asking_for_no_lines_at_all_is_refused_rather_than_answered_with_nothing() {
        assert_eq!(
            LineWindow::new(Some(0), None).unwrap_err().to_string(),
            "read_file field \"start_line\" must be a positive integer"
        );
        assert_eq!(
            LineWindow::new(None, Some(0)).unwrap_err().to_string(),
            "read_file field \"line_count\" must be a positive integer"
        );
    }

    #[test]
    fn asking_for_more_lines_than_a_read_may_return_is_lowered_not_refused() {
        let window = LineWindow::new(None, Some(10_000)).expect("a positive count");
        assert_eq!(window.line_count(), LineWindow::MAX_LINE_COUNT);
    }

    #[test]
    fn a_snapshot_cut_off_before_the_end_says_its_line_count_is_a_floor() {
        let contents = (1..=5).map(|n| format!("line{n}\n")).collect::<String>();

        let excerpt = Excerpt::render(
            "a.txt",
            FileSnapshot::capped(&contents),
            LineWindow::first_page(),
            ReadLimits::DEFAULT,
        );

        assert!(
            excerpt
                .as_str()
                .contains("... [showing 5 of at least 5 lines; file snapshot was capped before EOF.]\n"),
            "every line of the snapshot was shown, and the snapshot was not the file: {}",
            excerpt.as_str()
        );
        assert_eq!(excerpt.coverage(), ReadCoverage::Partial);
        assert!(!excerpt.covers_whole_file());
    }

    #[test]
    fn a_digest_of_the_whole_file_survives_a_window_that_showed_part_of_it() {
        let contents = (1..=5).map(|n| format!("line{n}\n")).collect::<String>();
        let window = LineWindow::new(Some(2), Some(2)).expect("a positive window");

        let excerpt = Excerpt::render("a.txt", FileSnapshot::whole(&contents), window, ReadLimits::DEFAULT);

        assert_eq!(excerpt.coverage(), ReadCoverage::FileHashed);
        assert!(
            excerpt.coverage().covers_file(),
            "an overwrite is checked against the digest, and the digest is of the whole file"
        );
    }
}
