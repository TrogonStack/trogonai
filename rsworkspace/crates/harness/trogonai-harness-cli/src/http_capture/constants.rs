//! Constants for the `http_capture` module.

use std::sync::OnceLock;
use trogonai_harness_host_native::HttpRecorder;

pub(super) static CAPTURE: OnceLock<Option<HttpRecorder>> = OnceLock::new();
