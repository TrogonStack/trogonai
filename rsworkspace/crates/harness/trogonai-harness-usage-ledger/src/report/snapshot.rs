//! What a usage report looks like when somebody asks to see it.
//!
//! Two of the facts here are absences. A window the runtime was not watching for the
//! whole of, and a total the runtime cannot fully account for, both say so in a sentence
//! above the numbers, because a number printed without that sentence reads as
//! the whole story. The JSON carries the same two as fields rather than
//! sentences, so a script can act on them.

use std::fmt::Write as _;

use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::OutputFormat;

use crate::generation::record_codec::push_json_string;
use crate::report::{Completeness, Coverage, Snapshot, Totals, UNKNOWN_DATE, utc_date_label};

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// A usage report, ready to be rendered.
///
/// The report is borrowed: it is rendered where it is built, and copying a
/// window's worth of per-model rows to describe it would only let the
/// description outlive the window.
#[derive(Debug, Clone, Copy)]
pub struct UsageSnapshot<'a> {
    report: &'a Snapshot,
}

impl<'a> UsageSnapshot<'a> {
    /// Describes this report.
    #[must_use]
    pub const fn new(report: &'a Snapshot) -> Self {
        Self { report }
    }

    /// Renders whichever way the caller asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The lines a person reads.
    ///
    /// A report with nothing to total stops after the caveats, because the
    /// caveats are the whole answer: there is no row of zeroes that would mean
    /// the same thing as "trogonai-agent was not watching".
    #[must_use]
    pub fn render_text(&self) -> String {
        let report = self.report;
        let mut out = String::new();

        writeln!(out, "Usage ({})", report.scope.label()).expect(WRITE_CANNOT_FAIL);
        self.write_coverage_caveat(&mut out);
        write_completeness_caveat(&mut out, report.completeness);

        let Some(totals) = report.totals else {
            return out;
        };
        write_totals_text(&mut out, &totals);

        if !report.models.is_empty() {
            out.push_str("\nBy model\n");
            for model in &report.models {
                out.push_str("- ");
                out.push_str(TerminalSafe::encode(model.model.as_str().as_bytes(), usize::MAX).as_str());
                writeln!(
                    out,
                    "  {} tokens  ${:.4}",
                    model.totals.tokens.total(),
                    model.totals.cost.amount()
                )
                .expect(WRITE_CANNOT_FAIL);
            }
        }
        out
    }

    /// Renders one JSON document in stable key order.
    #[must_use]
    pub fn render_json(&self) -> String {
        let report = self.report;
        let mut out = String::new();

        out.push_str("{\"kind\":\"usage\",\"schema_version\":1,\"period\":");
        push_json_string(&mut out, report.scope.cli_value().unwrap_or("session"));
        write!(
            out,
            ",\"snapshot_time_ms\":{},\"window_start_ms\":{},\"coverage\":{{\"status\":",
            report.snapshot_time.as_millis(),
            report.window_start.as_millis()
        )
        .expect(WRITE_CANNOT_FAIL);
        push_json_string(&mut out, coverage_status(report.coverage));
        out.push_str(",\"started_at_ms\":");
        match report.coverage_started_at {
            Some(started_at) => {
                write!(out, "{}", started_at.as_millis()).expect(WRITE_CANNOT_FAIL);
            }
            None => out.push_str("null"),
        }
        write!(
            out,
            ",\"full_window\":{}}},\"completeness\":",
            report.coverage == Coverage::Full
        )
        .expect(WRITE_CANNOT_FAIL);
        push_json_string(&mut out, completeness_status(report.completeness));

        out.push_str(",\"totals\":");
        match report.totals {
            Some(totals) => write_totals_json(&mut out, &totals),
            None => out.push_str("null"),
        }

        out.push_str(",\"models\":[");
        for (index, model) in report.models.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"model\":");
            push_json_string(&mut out, model.model.as_str());
            out.push_str(",\"totals\":");
            write_totals_json(&mut out, &model.totals);
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// Says how much of the window the runtime was watching, when it was not all of it.
    ///
    /// A start is only printed for a window the runtime started watching partway
    /// through, and only when the report carries the moment it started. Every
    /// report a builder produces carries one whenever it says partial; a report
    /// assembled by hand that does not is missing the fact, not printing a
    /// wrong one, so the sentence is left out rather than guessed at.
    fn write_coverage_caveat(&self, out: &mut String) {
        match (self.report.coverage, self.report.coverage_started_at) {
            (Coverage::NotStarted, _) => out.push_str("Tracking has not started.\n"),
            (Coverage::Partial, Some(started_at)) => {
                let date = utc_date_label(started_at).unwrap_or_else(|| String::from(UNKNOWN_DATE));
                writeln!(out, "Tracking since {date} (partial window).").expect(WRITE_CANNOT_FAIL);
            }
            (Coverage::Partial, None) | (Coverage::Full, _) => {}
        }
    }
}

/// Says what the totals below leave out, when they leave anything out.
fn write_completeness_caveat(out: &mut String, completeness: Completeness) {
    let caveat = match completeness {
        Completeness::Complete => return,
        Completeness::Pending => "Known totals exclude pending Gateway reconciliation.\n",
        Completeness::Incomplete => "Known totals may be incomplete.\n",
        Completeness::Legacy => "This session predates complete usage tracking.\n",
    };
    out.push_str(caveat);
}

/// The aligned block of numbers under the caveats.
fn write_totals_text(out: &mut String, totals: &Totals) {
    let tokens = totals.tokens;
    write!(
        out,
        "Total tokens  {}\nInput         {}\nOutput        {}\n",
        tokens.total(),
        tokens.input(),
        tokens.output()
    )
    .expect(WRITE_CANNOT_FAIL);
    writeln!(
        out,
        "Cache         {} read \u{b7} {} write",
        tokens.cache_read(),
        tokens.cache_write()
    )
    .expect(WRITE_CANNOT_FAIL);
    if let Some(reasoning) = tokens.reasoning() {
        writeln!(out, "Reasoning     {reasoning}").expect(WRITE_CANNOT_FAIL);
    }
    if let Some(requests) = totals.requests {
        writeln!(out, "Requests      {requests}").expect(WRITE_CANNOT_FAIL);
    }
    writeln!(out, "Spend         ${:.4}", totals.cost.amount()).expect(WRITE_CANNOT_FAIL);
}

/// One set of totals as a JSON object, used for the report and each model row.
fn write_totals_json(out: &mut String, totals: &Totals) {
    let tokens = totals.tokens;
    write!(
        out,
        "{{\"total_tokens\":{},\"input_tokens\":{},\"output_tokens\":{},\"cache_read_tokens\":{},\"cache_write_tokens\":{},\"reasoning_tokens\":",
        tokens.total(),
        tokens.input(),
        tokens.output(),
        tokens.cache_read(),
        tokens.cache_write()
    )
    .expect(WRITE_CANNOT_FAIL);
    match tokens.reasoning() {
        Some(reasoning) => write!(out, "{reasoning}").expect(WRITE_CANNOT_FAIL),
        None => out.push_str("null"),
    }
    out.push_str(",\"request_count\":");
    match totals.requests {
        Some(requests) => write!(out, "{requests}").expect(WRITE_CANNOT_FAIL),
        None => out.push_str("null"),
    }
    write!(out, ",\"spend\":{}}}", totals.cost.amount()).expect(WRITE_CANNOT_FAIL);
}

/// How much of the window the runtime was watching, as a script reads it.
#[must_use]
pub const fn coverage_status(coverage: Coverage) -> &'static str {
    match coverage {
        Coverage::NotStarted => "not_started",
        Coverage::Partial => "partial",
        Coverage::Full => "full",
    }
}

/// How much of what the runtime watched it can account for, as a script reads it.
#[must_use]
pub const fn completeness_status(completeness: Completeness) -> &'static str {
    match completeness {
        Completeness::Complete => "complete",
        Completeness::Pending => "pending",
        Completeness::Incomplete => "incomplete",
        Completeness::Legacy => "legacy",
    }
}

#[cfg(test)]
mod tests;
