#[derive(serde::Serialize)]
pub(super) struct RunningOutput {
    pub(super) state: &'static str,
    pub(super) control_port: u16,
}
