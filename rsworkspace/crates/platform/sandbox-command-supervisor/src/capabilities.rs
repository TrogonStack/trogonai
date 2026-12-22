//! The process's own capability masks, read from procfs.
//!
//! A worker that mounts this executable asks for them with `--capabilities`
//! so it can judge a container's isolation from what its processes can
//! actually hold, not from the engine's description of the container: engines
//! disagree on how a drop of every capability is reported, but the masks of a
//! process inside the container are the same whatever created it.

use serde::{Deserialize, Serialize};

/// The effective, permitted, bounding and ambient capability masks of the
/// reporting process, as bit sets over the Linux capability ABI.
///
/// The bounding set is the ceiling for every process in the container: the set
/// can only narrow, and no exec, file capability or uid transition can add to
/// it. A caller that treats the bounding mask as the ceiling covers every
/// other process in the same container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessCapabilities {
    pub effective: u64,
    pub permitted: u64,
    pub bounding: u64,
    pub ambient: u64,
}

/// Parses the `Cap*` masks out of a `/proc/<pid>/status` body.
///
/// `None` when any mask is missing or is not a plain hexadecimal value, which
/// can be wider than 64 bits on a kernel the caller does not know: the caller
/// must then treat the container's isolation as unproven.
pub fn parse_status(status: &str) -> Option<ProcessCapabilities> {
    let mut effective = None;
    let mut permitted = None;
    let mut bounding = None;
    let mut ambient = None;
    for line in status.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let slot = match name.trim() {
            "CapEff" => &mut effective,
            "CapPrm" => &mut permitted,
            "CapBnd" => &mut bounding,
            "CapAmb" => &mut ambient,
            _ => continue,
        };
        *slot = Some(u64::from_str_radix(value.trim(), 16).ok()?);
    }
    Some(ProcessCapabilities {
        effective: effective?,
        permitted: permitted?,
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
