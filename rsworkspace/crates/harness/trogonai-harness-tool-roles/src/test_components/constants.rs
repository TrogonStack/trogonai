//! The built file-tool artifacts the test components load.

/// Each file tool and the component that serves it. `tests` fails when the
/// components named here differ from the shared list.
pub(crate) const ARTIFACTS: [(&str, &str); 10] = [
    ("read_file", "trogonai-workspace-read-tool.wasm"),
    ("list_files", "trogonai-list-files-tool.wasm"),
    ("grep_files", "trogonai-grep-tool.wasm"),
    ("glob_files", "trogonai-glob-tool.wasm"),
    ("write_file", "trogonai-write-tool.wasm"),
    ("edit_file", "trogonai-edit-tool.wasm"),
    ("create_folder", "trogonai-create-folder-tool.wasm"),
    ("delete_file", "trogonai-delete-tool.wasm"),
    ("rename_file", "trogonai-rename-tool.wasm"),
    ("copy_file", "trogonai-copy-tool.wasm"),
];

/// Every file tool, by name, in the order the components are listed: one
/// list, so a test that wants all of them cannot silently miss a new one.
pub const FILE_TOOLS: [&str; ARTIFACTS.len()] = {
    let mut names = [""; ARTIFACTS.len()];
    let mut index = 0;
    while index < ARTIFACTS.len() {
        names[index] = ARTIFACTS[index].0;
        index += 1;
    }
    names
};

/// The one list of the file-tool components, which the build scripts read too.
#[cfg(test)]
pub(super) mod shared;
