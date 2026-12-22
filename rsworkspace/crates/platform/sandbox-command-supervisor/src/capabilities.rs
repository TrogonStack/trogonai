//! The process's own capability masks, read from procfs.
//!
//! A worker that mounts this executable asks for them with `--capabilities`
//! so it can judge a container's isolation from what its processes can
//! actually hold, not from the engine's description of the container: engines
//! disagree on how a drop of every capability is reported, but the masks of a
//! process inside the container are the same whatever created it.

use serde::{Deserialize, Serialize};

/// The effective, permitted, inheritable, bounding and ambient capability
/// masks of the reporting process, as bit sets over the Linux capability ABI.
///
/// The permitted and effective masks say what the reporting process itself
/// holds. The bounding and inheritable masks are the separate forward-looking
/// ceilings: the bounding set limits what any exec or file capability can
/// grant the process or anything it creates, while the inheritable set is not
/// bounded by it and can add capabilities again on an exec whose file
/// inheritable mask names them. A caller that judges a container by both
/// ceilings therefore covers every process the engine starts in it with the
/// same configuration, whatever user it runs them as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessCapabilities {
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
    pub bounding: u64,
    pub ambient: u64,
}

/// Parses the `Cap*` masks out of a `/proc/<pid>/status` body.
///
/// `None` when any mask is missing, appears more than once, or is not a plain
/// hexadecimal value, which can be wider than 64 bits on a kernel the caller
/// does not know: the caller must then treat the container's isolation as
/// unproven.
pub fn parse_status(status: &str) -> Option<ProcessCapabilities> {
    let mut effective = None;
    let mut permitted = None;
    let mut inheritable = None;
    let mut bounding = None;
    let mut ambient = None;
    for line in status.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let slot = match name.trim() {
            "CapEff" => &mut effective,
            "CapPrm" => &mut permitted,
            "CapInh" => &mut inheritable,
            "CapBnd" => &mut bounding,
            "CapAmb" => &mut ambient,
            _ => continue,
        };
        // A mask that appears twice is not evidence: the second value must not
        // silently replace the first.
        if slot.is_some() {
            return None;
        }
        *slot = Some(u64::from_str_radix(value.trim(), 16).ok()?);
    }
    Some(ProcessCapabilities {
        effective: effective?,
        permitted: permitted?,
        inheritable: inheritable?,
        bounding: bounding?,
        ambient: ambient?,
    })
}

/// Reads the reporting process's own capability masks from procfs.
#[cfg(target_os = "linux")]
pub fn current() -> Option<ProcessCapabilities> {
    parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)
}

#[cfg(test)]
mod tests;
