pub(crate) fn validate(cwd: &str) -> bool {
    !cwd.is_empty() && cwd.len() <= 4096 && !cwd.contains('\0')
}
