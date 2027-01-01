/// The create-time options of `native.daytona`, already validated.
#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub(crate) struct NativeParams {
    pub(crate) auto_stop_interval: Option<u32>,
}
