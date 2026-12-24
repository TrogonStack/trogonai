//! Decides whether the `0` branch of a `ctx.version` call can be removed, from the promises the server holds.

use std::collections::{HashMap, HashSet};
use std::fmt;

use base64::Engine;
use serde::Serialize;

use crate::protocol::Promise;

pub const TAG_VERSION: &str = "workflow:version";
pub const TAG_FN: &str = "workflow:fn";
pub const TAG_TARGET: &str = "workflow:target";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ChangeId(String);

impl ChangeId {
    pub fn parse(s: &str) -> Result<Self, String> {
        if s.is_empty() {
            return Err("change id cannot be empty".to_owned());
        }
        Ok(Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChangeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct EpochMillis(pub i64);

impl EpochMillis {
    pub fn parse(s: &str) -> Result<Self, String> {
        if let Ok(ms) = s.parse::<i64>() {
            return Ok(Self(ms));
        }
        chrono::DateTime::parse_from_rfc3339(s)
            .map(|dt| Self(dt.timestamp_millis()))
            .map_err(|e| format!("expected RFC 3339 or epoch milliseconds: {e}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Version(pub u64);

impl Version {
    pub const OLD_CODE: Version = Version(0);

    pub fn is_old_code(self) -> bool {
        self == Self::OLD_CODE
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Cutoff {
    Explicit { at: EpochMillis },
    FirstNewVersionMarker { at: EpochMillis },
    Unknown,
}

impl Cutoff {
    fn at(&self) -> Option<EpochMillis> {
        match self {
            Cutoff::Explicit { at } | Cutoff::FirstNewVersionMarker { at } => Some(*at),
            Cutoff::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlockReason {
    MarkerDecidedOldCode {
        marker_id: String,
        marker_state: String,
    },
    MarkerUnreadable {
        marker_id: String,
        marker_state: String,
    },
    UnmarkedCreatedBeforeCutoff {
        created_at: EpochMillis,
        cutoff: EpochMillis,
    },
    UnmarkedWithoutCutoff {
        created_at: EpochMillis,
    },
}

impl fmt::Display for BlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BlockReason::MarkerDecidedOldCode { marker_id, marker_state } => {
                write!(f, "marker {marker_id} ({marker_state}) decided version 0")
            }
            BlockReason::MarkerUnreadable { marker_id, marker_state } => {
                write!(f, "marker {marker_id} ({marker_state}) holds no readable version")
            }
            BlockReason::UnmarkedCreatedBeforeCutoff { created_at, cutoff } => write!(
                f,
                "no marker yet and created at {} before cutoff {}, may still be decided 0",
                created_at.0, cutoff.0
            ),
            BlockReason::UnmarkedWithoutCutoff { created_at } => write!(
                f,
                "no marker yet and created at {}, no run has seen the new code so it may be decided 0",
                created_at.0
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocker {
    pub run_id: String,
    pub function: Option<String>,
    pub reason: BlockReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub change_id: ChangeId,
    pub cutoff: Cutoff,
    pub zero_branch_removable: bool,
    pub call_removable: bool,
    pub blockers: Vec<Blocker>,
    pub pending_runs_with_marker: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerScope {
    AnyRun,
    ListedRunsOnly,
}

/// A root is a promise that a worker runs as a function: it carries a non-empty `workflow:target`.
pub fn is_run(p: &Promise) -> bool {
    p.tags.get(TAG_TARGET).is_some_and(|t| !t.is_empty())
}

fn marker_run_id<'a>(marker_id: &'a str, change_id: &ChangeId) -> Option<&'a str> {
    let slash = format!("/version/{change_id}");
    let dot = format!(".version.{change_id}");
    marker_id
        .strip_suffix(slash.as_str())
        .or_else(|| marker_id.strip_suffix(dot.as_str()))
        .filter(|id| !id.is_empty())
}

pub fn decode_version(data: &str) -> Option<Version> {
    let trimmed = data.trim_end_matches('=');
    let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .ok()
        .and_then(|b| String::from_utf8(b).ok());
    for raw_value in json.iter().map(String::as_str).chain(std::iter::once(data)) {
        if let Ok(n) = raw_value.trim().parse::<u64>() {
            return Some(Version(n));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkerValue {
    Decided(Version),
    Unreadable,
}

fn marker_value(marker: &Promise) -> MarkerValue {
    let data = match marker.state.as_str() {
        "resolved" => marker.value.data.as_deref(),
        "pending" => marker.param.data.as_deref(),
        _ => None,
    };
    data.and_then(decode_version)
        .map_or(MarkerValue::Unreadable, MarkerValue::Decided)
}

/// `runs` are the considered runs in any state, `markers` every promise tagged `workflow:version=<change_id>`.
pub fn evaluate(
    change_id: &ChangeId,
    runs: &[Promise],
    markers: &[Promise],
    since: Option<EpochMillis>,
    scope: MarkerScope,
) -> Report {
    let runs: Vec<&Promise> = runs.iter().filter(|p| is_run(p)).collect();
    let listed: HashSet<&str> = runs.iter().map(|p| p.id.as_str()).collect();

    let markers: Vec<(&str, &Promise)> = markers
        .iter()
        .filter(|m| m.tags.get(TAG_VERSION).map(String::as_str) == Some(change_id.as_str()))
        .filter_map(|m| marker_run_id(&m.id, change_id).map(|run| (run, m)))
        .filter(|(run, _)| scope == MarkerScope::AnyRun || listed.contains(run))
        .collect();

    let cutoff = match since {
        Some(at) => Cutoff::Explicit { at },
        None => markers
            .iter()
            .filter(|(_, m)| matches!(marker_value(m), MarkerValue::Decided(v) if !v.is_old_code()))
            .map(|(_, m)| EpochMillis(m.created_at))
            .min()
            .map_or(Cutoff::Unknown, |at| Cutoff::FirstNewVersionMarker { at }),
    };

    let by_run: HashMap<&str, &Promise> = markers.iter().map(|(run, m)| (*run, *m)).collect();

    let mut pending: Vec<&Promise> = runs.iter().copied().filter(|p| p.is_pending()).collect();
    pending.sort_by(|a, b| a.id.cmp(&b.id));

    let mut blockers = Vec::new();
    let mut pending_runs_with_marker = Vec::new();
    for run in pending {
        let function = run.tags.get(TAG_FN).cloned();
        let reason = match by_run.get(run.id.as_str()) {
            Some(marker) => {
                pending_runs_with_marker.push(run.id.clone());
                match marker_value(marker) {
                    MarkerValue::Decided(v) if v.is_old_code() => {
                        Some(BlockReason::MarkerDecidedOldCode {
                            marker_id: marker.id.clone(),
                            marker_state: marker.state.clone(),
                        })
                    }
                    MarkerValue::Decided(_) => None,
                    MarkerValue::Unreadable => Some(BlockReason::MarkerUnreadable {
                        marker_id: marker.id.clone(),
                        marker_state: marker.state.clone(),
                    }),
                }
            }
            None => match cutoff.at() {
                Some(c) if run.created_at < c.0 => Some(BlockReason::UnmarkedCreatedBeforeCutoff {
                    created_at: EpochMillis(run.created_at),
                    cutoff: c,
                }),
                Some(_) => None,
                None => Some(BlockReason::UnmarkedWithoutCutoff {
                    created_at: EpochMillis(run.created_at),
                }),
            },
        };
        if let Some(reason) = reason {
            blockers.push(Blocker {
                run_id: run.id.clone(),
                function,
                reason,
            });
        }
    }

    let zero_branch_removable = blockers.is_empty();
    let call_removable = zero_branch_removable && pending_runs_with_marker.is_empty();
    Report {
        change_id: change_id.clone(),
        cutoff,
        zero_branch_removable,
        call_removable,
        blockers,
        pending_runs_with_marker,
    }
}

impl Report {
    pub fn render(&self) -> String {
        let mut out = String::new();
        let verdict = if self.zero_branch_removable {
            "SAFE to remove the 0 branch"
        } else {
            "NOT SAFE to remove the 0 branch"
        };
        out.push_str(&format!("change {}: {verdict}\n", self.change_id));
        match &self.cutoff {
            Cutoff::Explicit { at } => out.push_str(&format!("cutoff: {} (--since)\n", at.0)),
            Cutoff::FirstNewVersionMarker { at } => out.push_str(&format!(
                "cutoff: {} (first marker with version >= 1)\n",
                at.0
            )),
            Cutoff::Unknown => out.push_str("cutoff: none (no marker with version >= 1 found)\n"),
        }
        for b in &self.blockers {
            let function = b.function.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "blocked by {} ({function}): {}\n",
                b.run_id, b.reason
            ));
        }
        let call = if self.call_removable {
            "the ctx.version call can be deleted"
        } else {
            "the ctx.version call must stay"
        };
        out.push_str(&format!("{call}\n"));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Value;

    fn value(data: Option<&str>) -> Value {
        Value {
            headers: None,
            data: data.map(str::to_owned),
        }
    }

    fn enc(v: u64) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
    }

    fn promise(id: &str, state: &str, created_at: i64, tags: &[(&str, &str)]) -> Promise {
        Promise {
            id: id.to_owned(),
            state: state.to_owned(),
            param: value(None),
            value: value(None),
            tags: tags
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            timeout_at: i64::MAX,
            created_at,
            settled_at: None,
            settlement_seq: None,
        }
    }

    fn run(id: &str, state: &str, created_at: i64) -> Promise {
        promise(
            id,
            state,
            created_at,
            &[(TAG_TARGET, "poll://any@w"), (TAG_FN, "order")],
        )
    }

    fn marker(id: &str, state: &str, created_at: i64, version: u64) -> Promise {
        let mut p = promise(id, state, created_at, &[(TAG_VERSION, "ship-v2")]);
        let data = value(Some(&enc(version)));
        if state == "pending" {
            p.param = data;
        } else {
            p.value = data;
        }
        p
    }

    fn cid() -> ChangeId {
        ChangeId::parse("ship-v2").unwrap()
    }

    fn eval(runs: &[Promise], markers: &[Promise], since: Option<i64>) -> Report {
        evaluate(
            &cid(),
            runs,
            markers,
            since.map(EpochMillis),
            MarkerScope::AnyRun,
        )
    }

    #[test]
    fn no_pending_runs_is_safe_and_call_removable() {
        let r = eval(
            &[run("a", "resolved", 1)],
            &[marker("a/version/ship-v2", "resolved", 2, 0)],
            None,
        );
        assert!(r.zero_branch_removable);
        assert!(r.call_removable);
        assert!(r.blockers.is_empty());
    }

    #[test]
    fn pending_run_with_zero_marker_blocks() {
        let r = eval(
            &[run("a", "pending", 1)],
            &[marker("a/version/ship-v2", "resolved", 2, 0)],
            None,
        );
        assert!(!r.zero_branch_removable);
        assert!(matches!(
            r.blockers[0].reason,
            BlockReason::MarkerDecidedOldCode { .. }
        ));
    }

    #[test]
    fn pending_zero_marker_blocks_using_param() {
        let r = eval(
            &[run("a", "pending", 1)],
            &[marker("a/version/ship-v2", "pending", 2, 0)],
            None,
        );
        assert!(!r.zero_branch_removable);
    }

    #[test]
    fn pending_run_with_new_marker_is_safe_but_call_stays() {
        let r = eval(
            &[run("a", "pending", 10)],
            &[marker("a/version/ship-v2", "resolved", 11, 1)],
            None,
        );
        assert!(r.zero_branch_removable);
        assert!(!r.call_removable);
        assert_eq!(r.pending_runs_with_marker, vec!["a".to_owned()]);
        assert_eq!(
            r.cutoff,
            Cutoff::FirstNewVersionMarker {
                at: EpochMillis(11)
            }
        );
    }

    #[test]
    fn unmarked_pending_run_before_cutoff_blocks() {
        let r = eval(
            &[run("old", "pending", 5), run("new", "pending", 20)],
            &[marker("new/version/ship-v2", "resolved", 21, 1)],
            None,
        );
        assert_eq!(r.blockers.len(), 1);
        assert_eq!(r.blockers[0].run_id, "old");
        assert!(matches!(
            r.blockers[0].reason,
            BlockReason::UnmarkedCreatedBeforeCutoff { .. }
        ));
    }

    #[test]
    fn unmarked_pending_run_after_cutoff_is_fine_and_call_removable() {
        let r = eval(
            &[run("older", "resolved", 1), run("late", "pending", 30)],
            &[marker("older/version/ship-v2", "resolved", 2, 1)],
            None,
        );
        assert!(r.zero_branch_removable);
        assert!(r.call_removable);
    }

    #[test]
    fn no_new_marker_means_every_unmarked_pending_run_blocks() {
        let r = eval(&[run("a", "pending", 1_000_000)], &[], None);
        assert_eq!(r.cutoff, Cutoff::Unknown);
        assert!(matches!(
            r.blockers[0].reason,
            BlockReason::UnmarkedWithoutCutoff { .. }
        ));
    }

    #[test]
    fn since_overrides_derived_cutoff() {
        let runs = [run("a", "pending", 50)];
        let markers = [marker("z/version/ship-v2", "resolved", 10, 1)];
        assert!(!eval(&runs, &markers, Some(100)).zero_branch_removable);
        assert!(eval(&runs, &markers, Some(50)).zero_branch_removable);
        assert_eq!(
            eval(&runs, &markers, Some(50)).cutoff,
            Cutoff::Explicit {
                at: EpochMillis(50)
            }
        );
    }

    #[test]
    fn dotted_marker_ids_are_matched() {
        let r = eval(
            &[run("a", "pending", 1)],
            &[marker("a.version.ship-v2", "resolved", 2, 0)],
            None,
        );
        assert!(!r.zero_branch_removable);
    }

    #[test]
    fn markers_for_other_changes_are_ignored() {
        let mut other = marker("a/version/other", "resolved", 2, 0);
        other.tags = HashMap::from([(TAG_VERSION.to_owned(), "other".to_owned())]);
        let r = eval(&[run("a", "pending", 1)], &[other], Some(0));
        assert!(r.zero_branch_removable);
        assert!(r.pending_runs_with_marker.is_empty());
    }

    #[test]
    fn rejected_marker_blocks_as_unreadable() {
        let mut m = marker("a/version/ship-v2", "rejected", 2, 1);
        m.value = value(None);
        let r = eval(&[run("a", "pending", 1)], &[m], None);
        assert!(matches!(
            r.blockers[0].reason,
            BlockReason::MarkerUnreadable { .. }
        ));
    }

    #[test]
    fn promises_without_target_are_not_runs() {
        let step = promise("a/0", "pending", 1, &[(TAG_FN, "step")]);
        let r = eval(&[step], &[], None);
        assert!(r.zero_branch_removable);
    }

    #[test]
    fn listed_runs_only_scope_ignores_foreign_new_markers() {
        let runs = [run("mine", "pending", 5)];
        let markers = [marker("other/version/ship-v2", "resolved", 1, 1)];
        let any = evaluate(&cid(), &runs, &markers, None, MarkerScope::AnyRun);
        let scoped = evaluate(&cid(), &runs, &markers, None, MarkerScope::ListedRunsOnly);
        assert!(any.zero_branch_removable);
        assert!(!scoped.zero_branch_removable);
        assert_eq!(scoped.cutoff, Cutoff::Unknown);
    }

    #[test]
    fn decode_accepts_base64_json_and_plain_decimal() {
        assert_eq!(decode_version(&enc(3)), Some(Version(3)));
        assert_eq!(decode_version("2"), Some(Version(2)));
        assert_eq!(decode_version("0"), Some(Version(0)));
        assert_eq!(decode_version("not a number!"), None);
    }

    #[test]
    fn since_parses_rfc3339_and_millis() {
        assert_eq!(EpochMillis::parse("1500").unwrap(), EpochMillis(1500));
        assert_eq!(
            EpochMillis::parse("1970-01-01T00:00:01Z").unwrap(),
            EpochMillis(1000)
        );
        assert!(EpochMillis::parse("yesterday").is_err());
    }

    #[test]
    fn render_names_blockers_and_verdict() {
        let r = eval(&[run("a", "pending", 1)], &[], None);
        let text = r.render();
        assert!(text.contains("NOT SAFE"));
        assert!(text.contains("blocked by a (order)"));
        assert!(text.contains("must stay"));
    }
}
