/// The most models one page asks for, which is also the API's own cap.
pub(super) const PAGE_LIMIT: usize = 1000;

/// The most pages one listing follows. A provider that keeps saying there is
/// more is not allowed to hold a command open forever.
pub(super) const MAX_PAGES: usize = 8;

/// The largest page body read.
pub(crate) const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;

/// How long one model's description may take to arrive.
pub(crate) const DESCRIBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// The effort levels the API names, weakest first.
pub(super) const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The digits in the `YYYYMMDD` date that ends a dated model id.
pub(super) const RELEASE_DATE_DIGITS: usize = 8;
