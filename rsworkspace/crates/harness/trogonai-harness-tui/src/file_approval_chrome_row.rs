//! The rows of the chrome around a file approval screen.

use trogonai_harness_render::footer_approval_ui::FileApprovalScreenRowKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileApprovalChromeRow {
    Spacer,
    DottedDivider,
    Row(FileApprovalScreenRowKind),
}
