use super::{DataOperation, Permission};

pub(super) const EXEC: DataOperation = DataOperation {
    permission: Permission::Execute,
    capability: "exec",
    path: &["v1", "processes", "exec"],
};

pub(super) const READ: DataOperation = DataOperation {
    permission: Permission::ReadFiles,
    capability: "readFile",
    path: &["v1", "files", "content"],
};

pub(super) const WRITE: DataOperation = DataOperation {
    permission: Permission::WriteFiles,
    capability: "writeFile",
    path: &["v1", "files", "content"],
};
