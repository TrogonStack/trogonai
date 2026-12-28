//! Files of a lease. Each operation is one script in the guest, run as the account the request names, so the guest's
//! own permission checks decide and a path is only ever an argument.

mod checksum;
mod constants;
mod edit;
mod file_error;
mod file_op;
mod file_path;
mod list;
mod mode_bits;
mod read;
mod read_file;
mod script_check;
mod write;
mod write_files;

pub(crate) use file_error::FileError;
pub(crate) use file_op::file_op;
pub(crate) use file_path::FilePath;
pub(crate) use read_file::read_file;
pub(crate) use write_files::write_files;
