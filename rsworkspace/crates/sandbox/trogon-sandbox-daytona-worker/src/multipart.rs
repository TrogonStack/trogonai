use uuid::Uuid;

/// A `multipart/form-data` body that uploads one file: the boundary to name in the content type, and the body.
pub(crate) fn file_part(path: &str, content: &[u8]) -> (String, Vec<u8>) {
    let boundary = format!("trogon-{}", Uuid::new_v4().simple());
    let quoted = path
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\r', '\n'], "");
    let mut body = Vec::with_capacity(content.len() + 256);
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"files[0].path\"\r\n\r\n{path}\r\n").as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files[0].file\"; filename=\"{quoted}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

#[derive(serde::Deserialize)]
struct UploadReceipt {
    files: Vec<UploadedFile>,
    errors: Vec<String>,
}

#[derive(serde::Deserialize)]
struct UploadedFile {
    path: String,
    bytes: usize,
}

/// A 200 bulk response can contain per-file failures.
pub(crate) fn confirm_upload(response: &[u8], path: &str, bytes: usize) -> Result<(), crate::DaytonaApiError> {
    let receipt: UploadReceipt = crate::DaytonaApi::parse(response)?;
    if receipt.errors.is_empty()
        && matches!(receipt.files.as_slice(), [file] if file.path == path && file.bytes == bytes)
    {
        Ok(())
    } else {
        Err(crate::DaytonaApiError::Transport(
            "toolbox did not confirm the file upload".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests;
