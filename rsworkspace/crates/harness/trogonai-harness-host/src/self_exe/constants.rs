/// Procfs path that names this process's live executable inode.
pub const LINUX_SELF_EXE: &str = "/proc/self/exe";

/// Environment variable test builds use to point re-exec at a product binary.
pub const TEST_PRODUCT_EXE_VAR: &str = "TROGONAI_AGENT_TEST_PRODUCT_EXE";
