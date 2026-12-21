use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use trogon_sandbox_contract::{FileOp, FileOpErrorKind as Kind, FileOpResponse as Reply};

use super::{Guest, failed, io};

impl Guest<'_> {
    /// Only the machine and guest paths occur after "--". In particular, no guest input
    /// can select a host file through vx's --input or --output flags.
    pub(super) async fn request(
        &self,
        action: &str,
        flags: &[&str],
        path: &str,
        destination: Option<&str>,
        data: Option<&[u8]>,
    ) -> Result<Vec<u8>, Reply> {
        if [Some(path), destination]
            .into_iter()
            .flatten()
            .any(|p| p.is_empty() || p.contains('\0'))
        {
            return Err(failed(Kind::InvalidPath, "empty or invalid guest path"));
        }
        let mut command = self.api.command();
        command
            .args(["machine", "fs", action, "--json"])
            .args(flags)
            .args(["--", self.machine, path])
            .args(destination);
        if data.is_some() {
            command.stdin(Stdio::piped());
        }
        let mut child = command.spawn().map_err(|_| io())?;
        let input = child.stdin.take();
        let send = async move {
            if let (Some(mut stdin), Some(bytes)) = (input, data) {
                stdin.write_all(bytes).await?;
            }
            Ok::<(), std::io::Error>(())
        };
        let limit = match action {
            "read" => 2 * FileOp::MAX_READ_BYTES,
            "list" => FileOp::MAX_READ_BYTES,
            _ => 64 * 1024,
        };
        let mut output = Vec::new();
        let mut reader = child.stdout.take().ok_or_else(io)?.take(limit + 1);
        let receive = async {
            reader.read_to_end(&mut output).await.map_err(|_| io())?;
            if output.len() as u64 > limit {
                return Err(failed(Kind::TooLarge, "Virtax file response exceeds the worker limit"));
            }
            Ok(())
        };
        let wait = async {
            match child.wait().await.map_err(|_| io())?.code() {
                Some(0) => Ok(()),
                Some(3) => Err(Reply::NotFound { path: path.to_owned() }),
                Some(4) if action == "rename" && flags.contains(&"--keep") => {
                    Err(failed(Kind::AlreadyExists, "Virtax refused to replace the destination"))
                }
                Some(6) => Err(failed(Kind::PermissionDenied, "Virtax refused file access")),
                _ => Err(io()),
            }
        };
        tokio::try_join!(async { send.await.map_err(|_| io()) }, receive, wait)?;
        Ok(output)
    }
}
