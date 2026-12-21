//! Loading custom themes from the profile themes directory.
//!
//! The composition root supplies a [`FileSystem`] handle and profile themes path.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::FileSystem;
use trogonai_harness_host::fs::FsError;
use trogonai_harness_text::theme::{
    LoadError, MAX_THEME_BYTES, NamedThemeReader, ParseOptions, ThemeChoice, classify_value, resolve_named, set_source,
    validate_theme_name,
};

use crate::facade::{RenderTheme, ThemeProbe};
/// Reads theme files from one directory through a host filesystem seam.
pub struct ProfileThemeReader {
    files: Arc<dyn FileSystem>,
    themes_dir: PathBuf,
}

impl ProfileThemeReader {
    /// Opens the reader at `themes_dir`.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>, themes_dir: PathBuf) -> Self {
        Self { files, themes_dir }
    }
}

impl NamedThemeReader for ProfileThemeReader {
    fn read_theme_file(&self, name: &str) -> Result<String, LoadError> {
        validate_theme_name(name)?;
        let path = self.themes_dir.join(format!("{name}.json"));
        let bytes = futures_executor::block_on(self.files.read_prefix(&path, MAX_THEME_BYTES)).map_err(map_fs_error)?;
        String::from_utf8(bytes).map_err(|_| LoadError::InvalidTheme)
    }
}

fn map_fs_error(error: FsError) -> LoadError {
    match error {
        FsError::NotFound(_) => LoadError::ThemeNotFound,
        FsError::NotUtf8(_) => LoadError::InvalidTheme,
        FsError::Unsupported
        | FsError::PermissionDenied(_)
        | FsError::WrongKind(_)
        | FsError::AlreadyExists(_)
        | FsError::NotEmpty(_)
        | FsError::OutOfDescriptors(_)
        | FsError::Other { .. } => LoadError::ThemeNotFound,
    }
}

/// Whether live terminal theme updates stay enabled after startup selection.
#[must_use]
pub fn theme_monitor_enabled_for_probe(probe: &ThemeProbe<'_>, settings_theme: Option<&str>) -> bool {
    !theme_input_locked_for_probe(probe, settings_theme)
}

fn theme_input_locked_for_probe(probe: &ThemeProbe<'_>, settings_theme: Option<&str>) -> bool {
    configured_theme_choice(probe, settings_theme)
        .is_some_and(|choice| matches!(choice, ThemeChoice::PinLight | ThemeChoice::PinDark))
}

fn configured_theme_choice(probe: &ThemeProbe<'_>, settings_theme: Option<&str>) -> Option<ThemeChoice> {
    let env_override = probe
        .environment
        .var("TROGONAI_AGENT_THEME")
        .filter(|value| !value.is_empty());
    let configured = env_override
        .as_deref()
        .or(settings_theme.filter(|value| !value.is_empty()));
    configured.and_then(classify_value)
}

/// Initializes a render theme from terminal detection and optional custom files.
#[must_use]
pub fn render_theme_from_probe(
    probe: &ThemeProbe<'_>,
    reader: Option<&ProfileThemeReader>,
    options: ParseOptions,
    settings_theme: Option<&str>,
) -> RenderTheme {
    let Some(choice) = configured_theme_choice(probe, settings_theme) else {
        set_source(None, false);
        let detection = probe.detect_theme();
        let terminal_background = detection.rgb();
        return RenderTheme::new(detection.is_light(), terminal_background);
    };

    match choice {
        ThemeChoice::PinLight => {
            set_source(None, true);
            RenderTheme::new(true, None)
        }
        ThemeChoice::PinDark => {
            set_source(None, true);
            RenderTheme::new(false, None)
        }
        ThemeChoice::Custom(name) => {
            set_source(Some(&name), false);
            let detection = probe.detect_theme();
            let terminal_background = detection.rgb();
            if let Some(reader) = reader
                && let Some(theme) = resolve_named(reader, &name, detection.is_light(), options)
            {
                let mut render_theme = RenderTheme::new(detection.is_light(), terminal_background);
                render_theme.apply_theme(theme, terminal_background);
                return render_theme;
            }
            RenderTheme::new(detection.is_light(), terminal_background)
        }
    }
}

/// Convenience wrapper when the themes directory is already known.
#[must_use]
pub fn render_theme_from_environment(
    files: Arc<dyn FileSystem>,
    themes_dir: &Path,
    probe: &ThemeProbe<'_>,
    settings_theme: Option<&str>,
) -> RenderTheme {
    let reader = ProfileThemeReader::new(files, themes_dir.to_path_buf());
    render_theme_from_probe(probe, Some(&reader), ParseOptions::default(), settings_theme)
}
