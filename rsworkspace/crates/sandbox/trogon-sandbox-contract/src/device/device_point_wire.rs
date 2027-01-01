use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct DevicePointWire {
    pub(crate) x: u32,
    pub(crate) y: u32,
}
