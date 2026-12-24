//! The interactive terminal screen trogonai draws itself on.
//!
//! Every other crate in this workspace is written against a front end rather than being one: [`trogonai_harness_interaction`] holds what the person is in the middle of, [`trogonai_harness_output`] holds what there is to say, and neither knows a terminal exists. This crate is where those become rows and columns and escape sequences.
//!
//! Reading and writing the terminal itself is not here.
//!
//! [`trogonai_harness_interaction`]: https://docs.rs/trogonai-harness-interaction
//! [`trogonai_harness_output`]: https://docs.rs/trogonai-harness-output

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
#![forbid(unsafe_code)]

pub mod approval_screen;
pub mod ask_presentation;
pub mod assistant_pacer;
mod constants;
pub mod cursor_probe;
pub mod escape_parser;
pub mod event_loop;
mod file_approval_chrome_row;
pub mod full_transcript_page;
pub mod full_transcript_worker;
pub mod input_runtime;
pub mod mcp_menu_presentation;
pub mod native_clear_probe;
pub mod resize_runtime;
#[cfg(test)]
mod resize_test_support;
pub mod shell_runtime;
pub mod shortcuts;
pub mod terminal_action_decoder;
pub mod theme_monitor;

pub use trogonai_harness_render::{
    color, full_transcript_screen, terminal, theme_detection, theme_protocol, visual_layout,
};

#[cfg(test)]
mod escape_parser_tests;

#[cfg(test)]
mod terminal_action_decoder_tests;

pub use color::Rgb;
pub use escape_parser::EscapeParser;
pub use event_loop::{EventLoop, EventLoopCallbacks, ExitCause};
pub use input_runtime::{
    DeferredTerminalInputSource, InputRuntime, TerminalInputOwner, approval_action_from_byte, scan_input_cursor_rows,
    scan_input_cursor_vertical, terminal_input_owner,
};
pub use terminal::{LayoutError, move_cursor_sequence, query_layout};
pub use terminal_action_decoder::{TerminalActionDecoder, paste_byte_ingress};
pub use theme_detection::{Detection, ThemeProbe};
pub use theme_protocol::Background;
