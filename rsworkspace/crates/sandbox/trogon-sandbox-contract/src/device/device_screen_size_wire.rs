use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct DeviceScreenSizeWire {
    pub(crate) width: u32,
    pub(crate) height: u32,
}
