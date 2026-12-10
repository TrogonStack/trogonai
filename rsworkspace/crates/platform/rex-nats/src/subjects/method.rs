//! The closed RexAdapter method vocabulary and its subject target shapes.

use std::fmt;

use super::{SubjectError, TargetKind};

/// Every RPC in the `trogonai.rex.v1.RexAdapter` service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AdapterMethod {
    ListSessions,
    OpenSession,
    GetHostStatus,
    GetStateSnapshot,
    ListWindows,
    ListBlocks,
    OpenWindow,
    OpenPane,
    CloseSession,
    RenameSession,
    CloseWindow,
    RenameWindow,
    CloseBlock,
    ReadScreen,
    SendInput,
    SendKeys,
    RenameBlock,
    GetProgramStatus,
}

impl AdapterMethod {
    pub const ALL: [Self; 18] = [
        Self::ListSessions,
        Self::OpenSession,
        Self::GetHostStatus,
        Self::GetStateSnapshot,
        Self::ListWindows,
        Self::ListBlocks,
        Self::OpenWindow,
        Self::OpenPane,
        Self::CloseSession,
        Self::RenameSession,
        Self::CloseWindow,
        Self::RenameWindow,
        Self::CloseBlock,
        Self::ReadScreen,
        Self::SendInput,
        Self::SendKeys,
        Self::RenameBlock,
        Self::GetProgramStatus,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ListSessions => "ListSessions",
            Self::OpenSession => "OpenSession",
            Self::GetHostStatus => "GetHostStatus",
            Self::GetStateSnapshot => "GetStateSnapshot",
            Self::ListWindows => "ListWindows",
            Self::ListBlocks => "ListBlocks",
            Self::OpenWindow => "OpenWindow",
            Self::OpenPane => "OpenPane",
            Self::CloseSession => "CloseSession",
            Self::RenameSession => "RenameSession",
            Self::CloseWindow => "CloseWindow",
            Self::RenameWindow => "RenameWindow",
            Self::CloseBlock => "CloseBlock",
            Self::ReadScreen => "ReadScreen",
            Self::SendInput => "SendInput",
            Self::SendKeys => "SendKeys",
            Self::RenameBlock => "RenameBlock",
            Self::GetProgramStatus => "GetProgramStatus",
        }
    }

    pub fn parse(value: &str) -> Result<Self, SubjectError> {
        Self::ALL
            .into_iter()
            .find(|method| method.as_str() == value)
            .ok_or_else(|| SubjectError::UnknownMethod(value.to_owned()))
    }

    pub const fn target_kind(self) -> TargetKind {
        match self {
            Self::ListSessions | Self::OpenSession | Self::GetHostStatus => TargetKind::Host,
            Self::GetStateSnapshot => TargetKind::HostOrSession,
            Self::ListWindows
            | Self::ListBlocks
            | Self::OpenWindow
            | Self::OpenPane
            | Self::CloseSession
            | Self::RenameSession => TargetKind::Session,
            Self::CloseWindow | Self::RenameWindow => TargetKind::Window,
            Self::CloseBlock
            | Self::ReadScreen
            | Self::SendInput
            | Self::SendKeys
            | Self::RenameBlock
            | Self::GetProgramStatus => TargetKind::Block,
        }
    }

    /// Input and screen reads need an explicit grant. Other methods rely on
    /// the subject permission and their own target checks.
    pub const fn is_sensitive(self) -> bool {
        matches!(self, Self::SendInput | Self::SendKeys | Self::ReadScreen)
    }

    pub const fn is_input(self) -> bool {
        matches!(self, Self::SendInput | Self::SendKeys)
    }
}

impl fmt::Display for AdapterMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
