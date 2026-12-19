// A syntactically valid model can still contain an account or deployment name.
// Unknown names keep working, but are omitted from telemetry.
pub(super) fn safe_model(name: &str) -> Option<&'static str> {
    const PUBLIC_MODELS: &[&str] = &[
        "gpt-6",
        "gpt-6.3-astra",
        "gpt-6.2-astra",
        "gpt-5.5",
        "gpt-5.4",
        "gpt-5.3-codex",
        "gpt-5.2-codex",
        "gpt-4.1",
        "gpt-4.1-2025-04-14",
    ];
    PUBLIC_MODELS.iter().copied().find(|&model| model == name)
}
