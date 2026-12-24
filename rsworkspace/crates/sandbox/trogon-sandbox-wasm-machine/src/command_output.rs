mod doctor_output;
mod running_output;
mod unavailable_output;

use doctor_output::DoctorOutput;
use running_output::RunningOutput;
use serde::Serialize;
use std::fmt::Display;
use unavailable_output::UnavailableOutput;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This boundary writes the established machine-readable CLI JSON protocol."
    )
)]
fn json_line(payload: impl Serialize) -> Result<(), serde_json::Error> {
    println!("{}", serde_json::to_value(payload)?);
    Ok(())
}

pub(super) fn doctor(snapshots: bool) -> Result<(), serde_json::Error> {
    json_line(DoctorOutput {
        backend: "wasmtime",
        available: true,
        guest_arch: "arm64",
        cold_disk_snapshot: snapshots,
        live_mount: false,
        metal: false,
        memory_restore: false,
    })
}

pub(super) fn running(port: u16) -> Result<(), serde_json::Error> {
    json_line(RunningOutput {
        state: "running",
        control_port: port,
    })
}

pub(super) fn unavailable(error: &impl Display) -> Result<(), serde_json::Error> {
    json_line(UnavailableOutput {
        backend: "wasmtime",
        available: false,
        reason: error.to_string(),
    })
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This function writes user-facing CLI failure output before logging is initialized."
    )
)]
pub(super) fn failure(error: &impl Display) {
    eprintln!("{error}");
}
