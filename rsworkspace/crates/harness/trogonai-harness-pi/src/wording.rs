// SPDX-License-Identifier: MIT

pub(super) fn read() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
        ),
        parameters: &[
            ("/properties/path", "Path to the file to read (relative or absolute)"),
            ("/properties/offset", "Line number to start reading from (1-indexed)"),
            ("/properties/limit", "Maximum number of lines to read"),
        ],
    }
}

pub(super) fn bash() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.",
        ),
        parameters: &[
            ("/properties/command", "Shell command to execute"),
            (
                "/properties/timeout",
                "Timeout in seconds (optional, no default timeout)",
            ),
        ],
    }
}

pub(super) fn edit() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.",
        ),
        parameters: &[
            ("/properties/path", "Path to the file to edit (relative or absolute)"),
            (
                "/properties/edits",
                "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
            ),
            (
                "/properties/edits/items/properties/oldText",
                "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call.",
            ),
            (
                "/properties/edits/items/properties/newText",
                "Replacement text for this targeted edit.",
            ),
        ],
    }
}

pub(super) fn write() -> crate::ToolWording<'static> {
    crate::ToolWording {
        description: Some(
            "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
        ),
        parameters: &[
            ("/properties/path", "Path to the file to write (relative or absolute)"),
            ("/properties/content", "Content to write to the file"),
        ],
    }
}
