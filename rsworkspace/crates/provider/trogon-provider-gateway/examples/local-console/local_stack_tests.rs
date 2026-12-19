pub(super) fn rotated_access() -> &'static str {
    #[cfg(test)]
    if super::compose() {
        return "simulated-rotated-response";
    }
    static VALUE: std::sync::LazyLock<String> = std::sync::LazyLock::new(super::random);
    &VALUE
}
