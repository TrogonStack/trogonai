//! Requests whose provider credentials are supplied only by an explicitly authorized host.

use trogonai_harness_host::HttpRequest;

use crate::day::UtcDay;
use crate::policy::DayRange;
use crate::report::{Scope, report_path};

mod constants;
use constants::ORIGIN;

/// A bounded AI Gateway report range. This contains no credential or account selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    range: DayRange,
}

impl Request {
    /// A range of at most a calendar month's days, in the supported civil calendar.
    #[must_use]
    pub fn new(range: DayRange) -> Option<Self> {
        (range.first >= UtcDay::civil(1970, 1, 1)
            && range.last < UtcDay::civil(10000, 1, 1)
            && range.first <= range.last
            && range.last.days() - range.first.days() < 31)
            .then_some(Self { range })
    }

    /// The report days.
    #[must_use]
    pub const fn range(self) -> DayRange {
        self.range
    }

    /// The canonical credential-free request understood by an opted-in host.
    #[must_use]
    #[expect(clippy::expect_used, reason = "report_path always has a path for Scope::ApiKey")]
    pub fn http(self) -> HttpRequest {
        let path = report_path(Scope::ApiKey, self.range.first, self.range.last).expect("an API key has reports");
        HttpRequest::get(format!("{ORIGIN}{path}"))
            .unredirected()
            .header("accept", "application/json")
            .header("accept-encoding", "identity")
    }

    /// Recognizes only the exact endpoint and canonical bounded query.
    #[must_use]
    pub fn from_url(url: &str) -> Option<Self> {
        let tail = url.strip_prefix(ORIGIN)?;
        let tail = tail.strip_prefix(":443").unwrap_or(tail);
        let query = tail.strip_prefix("/v1/report?start_date=")?;
        let (first, query) = query.split_once("&end_date=")?;
        let (last, rest) = query.split_once('&')?;
        if rest != "group_by=model&api_key_id=self" {
            return None;
        }
        let parse = |raw: &str| {
            let day = crate::day::parse_date(raw)?;
            (day.to_string() == raw).then_some(day)
        };
        Self::new(DayRange {
            first: parse(first)?,
            last: parse(last)?,
        })
    }
}

#[cfg(test)]
mod tests;
