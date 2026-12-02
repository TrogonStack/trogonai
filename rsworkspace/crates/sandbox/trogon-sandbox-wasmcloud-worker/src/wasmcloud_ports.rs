use std::sync::Arc;

use crate::{GuestComposer, GuestSource, HostControl, ImagePublisher, ImageRetirer, RunInvoker};

/// The outside world the provider acts through: one port per operation.
#[derive(Clone)]
pub struct WasmcloudPorts {
    pub guests: Arc<dyn GuestSource>,
    pub composer: Arc<dyn GuestComposer>,
    pub publisher: Arc<dyn ImagePublisher>,
    pub images: Arc<dyn ImageRetirer>,
    pub host: Arc<dyn HostControl>,
    pub invoker: Arc<dyn RunInvoker>,
}
