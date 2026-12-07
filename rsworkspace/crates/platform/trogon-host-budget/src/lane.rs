//! A lane: one share of the host's CPU, with its own queue (ADR#0102).
//!
//! A request goes to the lane with the highest `min_cpu` at or below what it asks for.
//! A `slots` lane reserves the CPUs a lease asks for and tells the command its share
//! (`CARGO_BUILD_JOBS`); a `pool` lane runs a GNU make jobserver of `size` tokens and
//! charges each lease one token, so its leases share the pool between them.

use std::fmt;
use std::str::FromStr;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum LaneKind {
    Slots,
    Pool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lane {
    pub name: String,
    pub kind: LaneKind,
    /// CPU slots, or jobserver tokens.
    pub size: u32,
    /// Requests asking for at least this many CPUs come here, unless a lane with a higher
    /// threshold also takes them.
    pub min_cpu: u32,
    /// At most this many leases run in the lane at once.
    pub max_running: Option<u32>,
}

impl Lane {
    /// What a lease asking for `cpu` costs this lane.
    pub fn cost(&self, cpu: u32) -> u32 {
        match self.kind {
            LaneKind::Slots => cpu,
            LaneKind::Pool => 1,
        }
    }
}

/// The ADR's split: builds asking for 4 or more CPUs reserve the host's slots, and
/// smaller work shares a 4-token jobserver on top.
pub const DEFAULT_LANES: [&str; 2] = ["big=slots,min-cpu=4", "small=pool:4"];

/// A lane as written on the command line:
/// `NAME=KIND[:SIZE]`, then optional `,min-cpu=N` (default 1) and `,max=N`.
/// A lane with no size gets the host's CPU count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneSpec {
    lane: Lane,
    sized: bool,
}

impl LaneSpec {
    pub fn resolve(self, cpu: u32) -> Lane {
        Lane {
            size: if self.sized { self.lane.size } else { cpu },
            ..self.lane
        }
    }
}

impl FromStr for LaneSpec {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (name, rest) = s
            .split_once('=')
            .ok_or_else(|| format!("{s}: expected NAME=KIND[:SIZE]"))?;
        if name.is_empty() {
            return Err(format!("{s}: empty lane name"));
        }
        let mut parts = rest.split(',');
        let spec = parts.next().unwrap_or_default();
        let (kind, size) = spec.split_once(':').map_or((spec, None), |(k, n)| (k, Some(n)));
        let kind = LaneKind::from_str(kind, false).map_err(|e| format!("{s}: {e}"))?;
        let number = |v: &str| v.parse::<u32>().map_err(|e| format!("{s}: {v}: {e}"));
        let mut lane = Lane {
            name: name.into(),
            kind,
            size: size.map(number).transpose()?.unwrap_or(0),
            min_cpu: 1,
            max_running: None,
        };
        for opt in parts {
            match opt.split_once('=') {
                Some(("min-cpu", v)) => lane.min_cpu = number(v)?,
                Some(("max", v)) => lane.max_running = Some(number(v)?),
                _ => return Err(format!("{s}: unknown option {opt} (min-cpu=N or max=N)")),
            }
        }
        Ok(Self {
            lane,
            sized: size.is_some(),
        })
    }
}

/// Checks a lane set and orders it for lookup: highest threshold first.
pub fn validate(mut lanes: Vec<Lane>) -> Result<Vec<Lane>, String> {
    lanes.sort_by_key(|l| std::cmp::Reverse(l.min_cpu));
    for (i, lane) in lanes.iter().enumerate() {
        if lane.size == 0 {
            return Err(format!("lane {} has size 0", lane.name));
        }
        if lanes[..i].iter().any(|l| l.name == lane.name) {
            return Err(format!("two lanes are named {}", lane.name));
        }
        if lanes[..i].iter().any(|l| l.min_cpu == lane.min_cpu) {
            return Err(format!("two lanes take requests from {} cpu", lane.min_cpu));
        }
    }
    match lanes.last() {
        Some(last) if last.min_cpu <= 1 => Ok(lanes),
        Some(_) => Err("no lane takes 1-cpu requests: give one lane min-cpu=1".into()),
        None => Err("no lanes".into()),
    }
}

impl fmt::Display for Lane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = self
            .kind
            .to_possible_value()
            .map(|v| v.get_name().to_owned())
            .unwrap_or_default();
        write!(f, "{}={kind}:{},min-cpu={}", self.name, self.size, self.min_cpu)?;
        if let Some(max) = self.max_running {
            write!(f, ",max={max}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub fn lane(spec: &str) -> Lane {
    spec.parse::<LaneSpec>().unwrap().resolve(16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints_the_same_lane() {
        let big = lane("big=slots:8,min-cpu=4,max=2");
        assert_eq!(big.kind, LaneKind::Slots);
        assert_eq!((big.size, big.min_cpu, big.max_running), (8, 4, Some(2)));
        assert_eq!(big.to_string(), "big=slots:8,min-cpu=4,max=2");
        assert_eq!(lane("small=pool:4").to_string(), "small=pool:4,min-cpu=1");
    }

    #[test]
    fn a_lane_without_a_size_gets_the_host_cpu() {
        assert_eq!(lane("all=slots").size, 16);
        assert_eq!(lane("all=pool,min-cpu=1").size, 16);
    }

    #[test]
    fn rejects_malformed_lanes() {
        for bad in ["big", "big=heap:4", "big=slots:x", "big=slots:4,depth=2", "=pool:4"] {
            assert!(bad.parse::<LaneSpec>().is_err(), "{bad} parsed");
        }
    }

    #[test]
    fn a_lane_set_must_route_every_request_once() {
        assert!(
            validate(vec![lane("big=slots,min-cpu=4")]).is_err(),
            "nothing takes 1 cpu"
        );
        assert!(validate(vec![lane("a=slots"), lane("b=pool:4")]).is_err());
        assert!(validate(vec![lane("a=slots,min-cpu=4"), lane("a=pool:4")]).is_err());
        assert!(validate(vec![lane("p=pool:0")]).is_err());
        assert!(validate(vec![]).is_err());
        let defaults = DEFAULT_LANES.iter().map(|s| lane(s)).collect();
        assert_eq!(validate(defaults).unwrap()[0].name, "big", "highest threshold first");
    }
}
