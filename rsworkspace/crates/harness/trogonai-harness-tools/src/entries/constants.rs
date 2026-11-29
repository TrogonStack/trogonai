pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(super) const FILE_INFO_DESCRIPTION: &str = "Inspect file or directory metadata, including type, size, and modified time. Paths may be workspace-relative or external using an absolute path, ~/..., or a relative workspace escape such as ../...; external access is subject to permission policy. When to use: check existence or distinguish files from directories before acting. When NOT to use: read contents, list child entries, search code, or infer git status.";

pub(super) const FILE_PATH_DESCRIPTION: &str = "File path relative to the workspace root, or an external path using an absolute path, ~/..., or a relative workspace escape such as ../...; external access is subject to permission policy.";
