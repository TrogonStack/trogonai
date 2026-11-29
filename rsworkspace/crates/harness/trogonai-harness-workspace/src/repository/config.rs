//! Git config read as text, never through git.

use std::path::{Path, PathBuf};

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::env::{Environment, HomeDirectory};

use crate::discovery_budget::RepositoryBudget;
use crate::discovery_budget::RepositoryLimitError;
use crate::discovery_error::DiscoveryError;
use trogonai_harness_types::path;

use super::ignore::CaseFolding;
use super::index::HashFormat;
use super::layout::Layout;
use super::read::{Bounded, FinalLink, ReadContext};
use super::wildmatch::{MatchFlags, wildmatch};

mod constants;
use constants::{DEFAULT_SYSTEM_CONFIG, MAX_CONFIG_FILE_BYTES, MAX_INCLUDE_DEPTH, MAX_METADATA_BYTES};

/// Where the configuration outside a repository lives.
///
/// The repository's own config is found from the repository itself; this is
/// the rest of what git would read, which a host knows and a workspace does
/// not. Every file it names is read as data through the host's file system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitUserConfig {
    home: Option<HomeDirectory>,
    xdg_config_home: Option<PathBuf>,
    global: GlobalConfig,
    system: Option<PathBuf>,
}

/// Which user config files git reads, `GIT_CONFIG_GLOBAL` included.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GlobalConfig {
    Standard,
    Override(PathBuf),
    Disabled,
}

impl Default for GitUserConfig {
    fn default() -> Self {
        Self::none()
    }
}

impl GitUserConfig {
    /// Nothing outside the repository: its own config, `info/exclude` and
    /// `.gitignore` files still apply.
    #[must_use]
    pub fn none() -> Self {
        Self {
            home: None,
            xdg_config_home: None,
            global: GlobalConfig::Disabled,
            system: None,
        }
    }

    /// The system config and the user config under `home`, for a host that
    /// knows the home directory and not the rest of the environment.
    #[must_use]
    pub fn at_home(home: HomeDirectory) -> Self {
        Self {
            home: Some(home),
            xdg_config_home: None,
            global: GlobalConfig::Standard,
            system: Some(PathBuf::from(DEFAULT_SYSTEM_CONFIG)),
        }
    }

    /// The files git itself would read under `environment`: `HOME`,
    /// `XDG_CONFIG_HOME`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM` and
    /// `GIT_CONFIG_NOSYSTEM`.
    #[must_use]
    pub fn from_environment(environment: &dyn Environment) -> Self {
        let no_system = environment
            .var("GIT_CONFIG_NOSYSTEM")
            .is_some_and(|value| parse_bool(Some(&value)).unwrap_or(false));
        let system = (!no_system).then(|| {
            environment
                .var("GIT_CONFIG_SYSTEM")
                .map_or_else(|| PathBuf::from(DEFAULT_SYSTEM_CONFIG), PathBuf::from)
        });
        let global = match environment.var("GIT_CONFIG_GLOBAL") {
            None => GlobalConfig::Standard,
            Some(path) if path.is_empty() => GlobalConfig::Disabled,
            Some(path) => GlobalConfig::Override(PathBuf::from(path)),
        };
        Self {
            home: trogonai_harness_host::env::profile_home(environment),
            xdg_config_home: environment
                .var("XDG_CONFIG_HOME")
                .filter(|xdg| !xdg.is_empty())
                .map(PathBuf::from),
            global,
            system,
        }
    }

    fn user_files(&self) -> Vec<PathBuf> {
        match &self.global {
            GlobalConfig::Disabled => Vec::new(),
            GlobalConfig::Override(path) => vec![path.clone()],
            GlobalConfig::Standard => {
                let mut files = Vec::new();
                if let Some(xdg) = &self.xdg_config_home {
                    files.push(xdg.join("git").join("config"));
                } else if let Some(home) = &self.home {
                    files.push(home.as_path().join(".config").join("git").join("config"));
                }
                if let Some(home) = &self.home {
                    files.push(home.as_path().join(".gitconfig"));
                }
                files
            }
        }
    }

    fn default_excludes_file(&self) -> Option<PathBuf> {
        if let Some(xdg) = &self.xdg_config_home {
            return Some(xdg.join("git").join("ignore"));
        }
        self.home
            .as_ref()
            .map(|home| home.as_path().join(".config").join("git").join("ignore"))
    }
}

/// One `name = value` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Lowercase.
    section: String,
    /// Exact for `[section "sub"]`, lowercase for legacy `[section.sub]`.
    subsection: Option<String>,
    /// Lowercase.
    name: String,
    /// `None` when the line has no `=`, which git reads as boolean true.
    value: Option<String>,
}

impl Entry {
    fn is(&self, section: &str, name: &str) -> bool {
        self.subsection.is_none() && self.section == section && self.name == name
    }
}

/// Input git refuses as a whole file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InvalidConfig {
    Syntax,
    ResourceLimit(RepositoryLimitError),
    Cancelled,
}

struct Reader<'a> {
    text: &'a [u8],
    position: usize,
    eof: bool,
    cancel: &'a CancelToken,
    budget: &'a mut RepositoryBudget,
}

impl Reader<'_> {
    fn push(&mut self, bytes: &mut Vec<u8>, byte: u8) -> Result<(), InvalidConfig> {
        self.budget.names(1).map_err(InvalidConfig::ResourceLimit)?;
        bytes.push(byte);
        Ok(())
    }

    fn text(&mut self, bytes: Vec<u8>) -> Result<String, InvalidConfig> {
        match String::from_utf8(bytes) {
            Ok(text) => Ok(text),
            Err(error) => {
                self.budget
                    .names(
                        error
                            .as_bytes()
                            .len()
                            .checked_mul(3)
                            .ok_or(InvalidConfig::ResourceLimit(RepositoryLimitError::DecodedNameBytes))?,
                    )
                    .map_err(InvalidConfig::ResourceLimit)?;
                Ok(String::from_utf8_lossy(error.as_bytes()).into_owned())
            }
        }
    }

    /// Git's `get_next_char`: folds CRLF to LF and reports the end as LF.
    fn next(&mut self) -> u8 {
        if self.cancel.is_cancelled() {
            self.eof = true;
            return b'\n';
        }
        let Some(&byte) = self.text.get(self.position) else {
            self.eof = true;
            return b'\n';
        };
        self.position += 1;
        if byte == b'\r' && self.text.get(self.position) == Some(&b'\n') {
            self.position += 1;
            return b'\n';
        }
        byte
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

pub(crate) fn parse(
    text_bytes: &[u8],
    budget: &mut RepositoryBudget,
    cancel: &CancelToken,
) -> Result<Vec<Entry>, InvalidConfig> {
    if cancel.is_cancelled() {
        return Err(InvalidConfig::Cancelled);
    }
    let result = parse_entries(text_bytes, budget, cancel);
    if cancel.is_cancelled() {
        Err(InvalidConfig::Cancelled)
    } else {
        result
    }
}

fn parse_entries(
    text_bytes: &[u8],
    budget: &mut RepositoryBudget,
    cancel: &CancelToken,
) -> Result<Vec<Entry>, InvalidConfig> {
    let mut reader = Reader {
        text: text_bytes,
        position: if text_bytes.starts_with(b"\xef\xbb\xbf") { 3 } else { 0 },
        eof: false,
        cancel,
        budget,
    };
    let mut entries = Vec::new();
    let mut section: Option<(String, Option<String>)> = None;
    let mut comment = false;
    loop {
        let byte = reader.next();
        if byte == b'\n' {
            if reader.eof {
                break;
            }
            comment = false;
            continue;
        }
        if comment || is_space(byte) {
            continue;
        }
        if byte == b'#' || byte == b';' {
            comment = true;
            continue;
        }
        if byte == b'[' {
            section = Some(parse_header(&mut reader)?);
            continue;
        }
        if !byte.is_ascii_alphabetic() {
            return Err(InvalidConfig::Syntax);
        }
        let Some((current, subsection)) = &section else {
            return Err(InvalidConfig::Syntax);
        };
        reader.budget.records(1).map_err(InvalidConfig::ResourceLimit)?;
        reader
            .budget
            .names(
                current
                    .len()
                    .checked_add(subsection.as_ref().map_or(0, String::len))
                    .ok_or(InvalidConfig::ResourceLimit(RepositoryLimitError::DecodedNameBytes))?,
            )
            .map_err(InvalidConfig::ResourceLimit)?;
        let mut name = Vec::new();
        reader.push(&mut name, byte.to_ascii_lowercase())?;
        let mut next = reader.next();
        while !reader.eof && is_key_char(next) {
            reader.push(&mut name, next.to_ascii_lowercase())?;
            next = reader.next();
        }
        while next == b' ' || next == b'\t' {
            next = reader.next();
        }
        let value = if next == b'\n' {
            None
        } else if next == b'=' {
            let bytes = parse_value(&mut reader)?;
            Some(reader.text(bytes)?)
        } else {
            return Err(InvalidConfig::Syntax);
        };
        entries.push(Entry {
            section: current.clone(),
            subsection: subsection.clone(),
            name: reader.text(name)?,
            value,
        });
    }
    Ok(entries)
}

/// Git's `get_base_var` and `get_extended_base_var`.
fn parse_header(reader: &mut Reader<'_>) -> Result<(String, Option<String>), InvalidConfig> {
    let mut base = Vec::new();
    let mut quoted = None;
    loop {
        let byte = reader.next();
        if reader.eof {
            return Err(InvalidConfig::Syntax);
        }
        if byte == b']' {
            break;
        }
        if is_space(byte) {
            let mut next = byte;
            loop {
                if next == b'\n' {
                    return Err(InvalidConfig::Syntax);
                }
                next = reader.next();
                if !is_space(next) {
                    break;
                }
            }
            if next != b'"' {
                return Err(InvalidConfig::Syntax);
            }
            let mut subsection = Vec::new();
            loop {
                let mut quoted_byte = reader.next();
                if quoted_byte == b'\n' {
                    return Err(InvalidConfig::Syntax);
                }
                if quoted_byte == b'"' {
                    break;
                }
                if quoted_byte == b'\\' {
                    quoted_byte = reader.next();
                    if quoted_byte == b'\n' {
                        return Err(InvalidConfig::Syntax);
                    }
                }
                reader.push(&mut subsection, quoted_byte)?;
            }
            if reader.next() != b']' {
                return Err(InvalidConfig::Syntax);
            }
            quoted = Some(reader.text(subsection)?);
            break;
        }
        if !is_key_char(byte) && byte != b'.' {
            return Err(InvalidConfig::Syntax);
        }
        reader.push(&mut base, byte.to_ascii_lowercase())?;
    }
    let base = reader.text(base)?;
    let (section, dotted) = match base.split_once('.') {
        Some((section, rest)) => {
            reader
                .budget
                .names(section.len().saturating_add(rest.len()))
                .map_err(InvalidConfig::ResourceLimit)?;
            (section.to_owned(), Some(rest.to_owned()))
        }
        None => (base, None),
    };
    if section.is_empty() {
        return Err(InvalidConfig::Syntax);
    }
    let subsection = match (quoted, dotted) {
        (Some(quoted), Some(rest)) => {
            reader
                .budget
                .names(rest.len().saturating_add(1).saturating_add(quoted.len()))
                .map_err(InvalidConfig::ResourceLimit)?;
            Some(format!("{rest}.{quoted}"))
        }
        (Some(quoted), None) => Some(quoted),
        (None, dotted) => dotted,
    };
    Ok((section, subsection))
}

/// Git's `parse_value`.
fn parse_value(reader: &mut Reader<'_>) -> Result<Vec<u8>, InvalidConfig> {
    let mut value = Vec::new();
    let mut quote = false;
    let mut comment = false;
    let mut trim_len = 0;
    loop {
        let mut byte = reader.next();
        if byte == b'\n' {
            if quote {
                return Err(InvalidConfig::Syntax);
            }
            if trim_len != 0 {
                value.truncate(trim_len);
            }
            return Ok(value);
        }
        if comment {
            continue;
        }
        if is_space(byte) && !quote {
            if trim_len == 0 {
                trim_len = value.len();
            }
            if !value.is_empty() {
                reader.push(&mut value, byte)?;
            }
            continue;
        }
        if !quote && (byte == b';' || byte == b'#') {
            comment = true;
            continue;
        }
        trim_len = 0;
        if byte == b'\\' {
            byte = match reader.next() {
                b'\n' => continue,
                b't' => b'\t',
                b'b' => 0x08,
                b'n' => b'\n',
                escaped @ (b'\\' | b'"') => escaped,
                _ => return Err(InvalidConfig::Syntax),
            };
            reader.push(&mut value, byte)?;
            continue;
        }
        if byte == b'"' {
            quote = !quote;
            continue;
        }
        reader.push(&mut value, byte)?;
    }
}

/// Git's `git_config_bool`; `None` for a value git rejects.
pub(crate) fn parse_bool(value: Option<&str>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    if value.is_empty() {
        return Some(false);
    }
    if ["true", "yes", "on"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
    {
        return Some(true);
    }
    if ["false", "no", "off"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
    {
        return Some(false);
    }
    value.parse::<i64>().ok().map(|number| number != 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    System,
    Global,
    Local,
    Worktree,
}

impl Scope {
    /// System and user config, and what they include, are the user's own
    /// files, often links from a dotfile manager.
    fn final_link(self) -> FinalLink {
        match self {
            Self::System | Self::Global => FinalLink::Follow,
            Self::Local | Self::Worktree => FinalLink::Refuse,
        }
    }
}

/// The excludes file the config names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExcludesFile {
    pub(crate) path: PathBuf,
    /// Named by the user's own config or git's default location, so a final
    /// link is followed.
    pub(crate) link: FinalLink,
}

/// What config says about ignore decisions and index parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IgnoreSettings {
    pub(crate) excludes_file: Option<ExcludesFile>,
    pub(crate) case_folding: CaseFolding,
    pub(crate) hash: HashFormat,
}

/// Config as git would read it for `layout`, in precedence order.
pub(crate) struct Loaded {
    entries: Vec<(Entry, Scope)>,
    /// How many files were present and could not be used.
    pub(crate) unavailable: usize,
}

struct Pending {
    entries: std::vec::IntoIter<Entry>,
    path: PathBuf,
    depth: usize,
}

struct Loader<'a, 'host> {
    io: &'a mut ReadContext<'host>,
    user: &'a GitUserConfig,
    layout: Option<&'a Layout>,
    git_dir_real: Option<PathBuf>,
    branch: Option<String>,
    loaded: Loaded,
}

pub(crate) async fn load(
    io: &mut ReadContext<'_>,
    user: &GitUserConfig,
    layout: Option<&Layout>,
) -> Result<Loaded, DiscoveryError> {
    let (git_dir_real, branch) = match layout {
        Some(layout) => (
            io.canonicalize(&layout.git_dir).await?,
            current_branch(io, layout).await?,
        ),
        None => (None, None),
    };
    let mut loader = Loader {
        io,
        user,
        layout,
        git_dir_real,
        branch,
        loaded: Loaded {
            entries: Vec::new(),
            unavailable: 0,
        },
    };
    if let Some(system) = &user.system {
        loader.io.path(system.as_os_str().len())?;
        loader.read_file(system.clone(), Scope::System).await?;
    }
    for path in user.user_files() {
        loader.read_file(path, Scope::Global).await?;
    }
    if let Some(layout) = layout {
        let local_start = loader.loaded.entries.len();
        loader.read_file(layout.common_dir.join("config"), Scope::Local).await?;
        let worktree_config = loader.loaded.entries[local_start..]
            .iter()
            .filter(|(entry, _)| entry.is("extensions", "worktreeconfig"))
            .fold(false, |_, (entry, _)| {
                parse_bool(entry.value.as_deref()).unwrap_or(false)
            });
        if worktree_config {
            loader
                .read_file(layout.git_dir.join("config.worktree"), Scope::Worktree)
                .await?;
        }
    }
    Ok(loader.loaded)
}

impl Loader<'_, '_> {
    /// Reads one file and everything it includes, splicing included entries
    /// in at their directive.
    async fn read_file(&mut self, path: PathBuf, scope: Scope) -> Result<(), DiscoveryError> {
        let mut stack = Vec::new();
        if let Some(entries) = self.open(&path, scope, 0).await? {
            stack.push(Pending {
                entries: entries.into_iter(),
                path,
                depth: 0,
            });
        }
        while let Some(top) = stack.last_mut() {
            self.io.check()?;
            let Some(entry) = top.entries.next() else {
                stack.pop();
                continue;
            };
            let target = self.include_target(&entry, &top.path).await?;
            let depth = top.depth + 1;
            self.loaded.entries.push((entry, scope));
            let Some(target) = target else {
                continue;
            };
            if let Some(entries) = self.open(&target, scope, depth).await? {
                stack.push(Pending {
                    entries: entries.into_iter(),
                    path: target,
                    depth,
                });
            }
        }
        Ok(())
    }

    async fn open(&mut self, path: &Path, scope: Scope, depth: usize) -> Result<Option<Vec<Entry>>, DiscoveryError> {
        self.io.check()?;
        self.io.path(path.as_os_str().len())?;
        if depth > MAX_INCLUDE_DEPTH || !path::is_absolute(path) {
            self.loaded.unavailable += 1;
            self.io.unavailable();
            return Ok(None);
        }
        if path == Path::new("/dev/null") {
            return Ok(None);
        }
        match self.io.read(path, MAX_CONFIG_FILE_BYTES, scope.final_link()).await? {
            Bounded::Content(content) => match parse(&content, self.io.budget, self.io.cancel) {
                Ok(entries) => Ok(Some(entries)),
                Err(InvalidConfig::Syntax) => {
                    self.loaded.unavailable += 1;
                    self.io.unavailable();
                    Ok(None)
                }
                Err(InvalidConfig::ResourceLimit(limit)) => Err(limit.into()),
                Err(InvalidConfig::Cancelled) => Err(DiscoveryError::Cancelled),
            },
            Bounded::Missing => Ok(None),
            Bounded::Unavailable => {
                self.loaded.unavailable += 1;
                Ok(None)
            }
        }
    }

    async fn include_target(&mut self, entry: &Entry, config_path: &Path) -> Result<Option<PathBuf>, DiscoveryError> {
        if entry.is("core", "excludesfile")
            && let Some(value) = &entry.value
        {
            self.io.path(value.len())?;
        }
        if entry.name != "path" {
            return Ok(None);
        }
        let Some(value) = entry.value.as_deref() else {
            return Ok(None);
        };
        let included = match (entry.section.as_str(), entry.subsection.as_deref()) {
            ("include", None) => true,
            ("includeif", Some(condition)) => self.condition_matches(condition, config_path).await?,
            _ => false,
        };
        if !included {
            return Ok(None);
        }
        let Some(expanded) = self.expand_home(value)? else {
            return Ok(None);
        };
        if path::is_absolute(&expanded) {
            return Ok(Some(expanded));
        }
        let Some(parent) = config_path.parent() else {
            return Ok(None);
        };
        self.io.path(
            parent
                .as_os_str()
                .len()
                .saturating_add(1)
                .saturating_add(expanded.as_os_str().len()),
        )?;
        Ok(Some(parent.join(expanded)))
    }

    fn expand_home(&self, raw: &str) -> Result<Option<PathBuf>, DiscoveryError> {
        if raw.is_empty() {
            return Ok(None);
        }
        self.io.path(raw.len())?;
        if !raw.starts_with('~') {
            return Ok(Some(PathBuf::from(raw)));
        }
        let Some(rest) = raw.strip_prefix("~/") else {
            return Ok(None);
        };
        let Some(home) = self.user.home.as_ref() else {
            return Ok(None);
        };
        self.io.path(
            home.as_path()
                .as_os_str()
                .len()
                .saturating_add(1)
                .saturating_add(rest.len()),
        )?;
        Ok(Some(home.as_path().join(rest)))
    }

    async fn condition_matches(&mut self, condition: &str, config_path: &Path) -> Result<bool, DiscoveryError> {
        self.io.path(condition.len())?;
        if let Some(pattern) = condition.strip_prefix("gitdir:") {
            return self.gitdir_matches(pattern, false, config_path).await;
        }
        if let Some(pattern) = condition.strip_prefix("gitdir/i:") {
            return self.gitdir_matches(pattern, true, config_path).await;
        }
        if let Some(pattern) = condition.strip_prefix("onbranch:") {
            return Ok(self.branch_matches(pattern));
        }
        Ok(false)
    }

    /// Git's `include_by_gitdir` and `prepare_include_condition_pattern`.
    async fn gitdir_matches(&mut self, raw: &str, fold: bool, config_path: &Path) -> Result<bool, DiscoveryError> {
        let Some(layout) = self.layout else {
            return Ok(false);
        };
        let Some(expanded) = self.expand_home(raw)? else {
            return Ok(false);
        };
        let Some(mut pattern) = expanded.to_str().map(str::to_owned) else {
            return Ok(false);
        };
        let mut literal_len = 0;
        if let Some(rest) = pattern.strip_prefix("./") {
            let Some(real_config) = self.io.canonicalize(config_path).await? else {
                return Ok(false);
            };
            let Some(directory) = real_config.parent().and_then(Path::to_str) else {
                return Ok(false);
            };
            literal_len = directory.len() + 1;
            pattern = format!("{directory}/{rest}");
        } else if !path::is_absolute(Path::new(&pattern)) {
            pattern = format!("**/{pattern}");
        }
        if pattern.ends_with('/') {
            pattern.push_str("**");
        }
        let flags = MatchFlags::pathname(fold);
        Ok([self.git_dir_real.as_deref(), Some(layout.git_dir.as_path())]
            .into_iter()
            .flatten()
            .filter_map(Path::to_str)
            .any(|text| {
                if literal_len > 0 {
                    if text.len() < literal_len {
                        return false;
                    }
                    let (want, have) = (&pattern.as_bytes()[..literal_len], &text.as_bytes()[..literal_len]);
                    let same = if fold {
                        want.eq_ignore_ascii_case(have)
                    } else {
                        want == have
                    };
                    if !same {
                        return false;
                    }
                }
                wildmatch(
                    &pattern.as_bytes()[literal_len..],
                    &text.as_bytes()[literal_len..],
                    flags,
                )
            }))
    }

    /// Git's `include_by_branch`.
    fn branch_matches(&self, raw: &str) -> bool {
        let Some(branch) = &self.branch else {
            return false;
        };
        let pattern = if raw.ends_with('/') {
            format!("{raw}**")
        } else {
            raw.to_owned()
        };
        wildmatch(pattern.as_bytes(), branch.as_bytes(), MatchFlags::pathname(false))
    }
}

/// The branch `HEAD` names, `None` when detached or unreadable.
async fn current_branch(io: &mut ReadContext<'_>, layout: &Layout) -> Result<Option<String>, DiscoveryError> {
    let Bounded::Content(content) = io
        .read(&layout.git_dir.join("HEAD"), MAX_METADATA_BYTES, FinalLink::Refuse)
        .await?
    else {
        return Ok(None);
    };
    let Ok(content) = std::str::from_utf8(&content) else {
        io.unavailable();
        return Ok(None);
    };
    let Some(branch) = content
        .trim_matches([' ', '\t', '\r', '\n'])
        .strip_prefix("ref: refs/heads/")
    else {
        return Ok(None);
    };
    io.path(branch.len())?;
    io.budget.names(branch.len())?;
    Ok((!branch.is_empty()).then(|| branch.to_owned()))
}

impl Loaded {
    fn last(&self, section: &str, name: &str) -> Option<&(Entry, Scope)> {
        self.entries.iter().rev().find(|(entry, _)| entry.is(section, name))
    }

    /// The settings that shape ignore decisions and index parsing.
    pub(crate) fn ignore_settings(&self, user: &GitUserConfig, layout: Option<&Layout>) -> IgnoreSettings {
        let case_folding = CaseFolding(
            self.last("core", "ignorecase")
                .is_some_and(|(entry, _)| parse_bool(entry.value.as_deref()).unwrap_or(false)),
        );
        let hash = self
            .entries
            .iter()
            .rev()
            .find(|(entry, scope)| *scope == Scope::Local && entry.is("extensions", "objectformat"))
            .map_or(HashFormat::Sha1, |(entry, _)| {
                if entry
                    .value
                    .as_deref()
                    .is_some_and(|value| value.eq_ignore_ascii_case("sha256"))
                {
                    HashFormat::Sha256
                } else {
                    HashFormat::Sha1
                }
            });
        let excludes_file = match self.last("core", "excludesfile") {
            Some((entry, scope)) => {
                let link = match scope {
                    Scope::System | Scope::Global => FinalLink::Follow,
                    Scope::Local | Scope::Worktree => FinalLink::Refuse,
                };
                excludes_path(entry.value.as_deref(), user, layout).map(|path| ExcludesFile { path, link })
            }
            None => user.default_excludes_file().map(|path| ExcludesFile {
                path,
                link: FinalLink::Follow,
            }),
        };
        IgnoreSettings {
            excludes_file,
            case_folding,
            hash,
        }
    }
}

fn excludes_path(raw: Option<&str>, user: &GitUserConfig, layout: Option<&Layout>) -> Option<PathBuf> {
    let raw = raw.filter(|raw| !raw.is_empty())?;
    if let Some(rest) = raw.strip_prefix("~/") {
        return Some(user.home.as_ref()?.as_path().join(rest));
    }
    if path::is_absolute(Path::new(raw)) {
        return Some(PathBuf::from(raw));
    }
    // Git resolves a relative path from the worktree root, its working
    // directory.
    Some(layout?.worktree_root.join(raw))
}

#[cfg(test)]
mod tests;
