/// How many random bytes a nonce is made of.
pub const NONCE_BYTES: usize = 16;

pub(super) const MARKER_PREFIX: &str = "TROGONAISNAP:";

pub(super) const START_MARKER_PREFIX: &str = "\u{1e}trogonai-command-start:";

pub(super) const START_MARKER_SUFFIX: &str = "\u{1e}";

/// Variables a shell sets for itself, which a replayed shell has to set for
/// itself again rather than inherit from the one that was captured.
pub(super) const SHELL_OWNED_VARIABLES: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

/// Characters that separate words when a command is checked for names the startup files
/// defined.
pub(super) const WORD_DELIMITERS: &[char] = &[
    ' ', '\t', '\r', '\n', ';', '|', '&', '(', ')', '<', '>', '\'', '"', '`', '$', '\\', '{', '}', '!',
];

// The replay starts by removing every alias. zsh starts with default aliases
// such as `run-help`, and a startup file that replaces one with a function
// would otherwise make the replayed definition a parse error that stops the
// whole replay. The captured `alias -L` lines restore exactly the user's
// aliases.
pub(super) const ZSH_CAPTURE_SCRIPT: &str = r#"{
\builtin zmodload zsh/parameter 2>/dev/null
\builtin printf 'TROGONAISNAP:@NONCE@:ENV\0'
/usr/bin/env -0
\builtin printf 'TROGONAISNAP:@NONCE@:NAMES\0'
\builtin printf '%s\0' ${(k)aliases} ${(k)galiases} ${(k)saliases} ${(k)functions}
\builtin printf 'TROGONAISNAP:@NONCE@:REPLAY\0'
\builtin print -r -- '\builtin unalias -a; \builtin unalias -as'
\builtin typeset -p fpath
for __trogonai_snapshot_name in ${(ko)functions}; do
  case $__trogonai_snapshot_name in (_*|prompt_*|__trogonai_snapshot_*) continue;; esac
  \builtin functions -- $__trogonai_snapshot_name
done
\builtin alias -L
\builtin alias -sL
for __trogonai_snapshot_name in extendedglob globdots nullglob nomatch kshglob shglob globstarshort bareglobqual caseglob numericglobsort rcexpandparam shwordsplit ksharrays magicequalsubst braceccl rcquotes shortloops cshnullglob globsubst; do
  if [[ -o $__trogonai_snapshot_name ]]; then
    \builtin print -r -- "\\builtin setopt $__trogonai_snapshot_name"
  else
    \builtin print -r -- "\\builtin unsetopt $__trogonai_snapshot_name"
  fi
done
\builtin printf '\0TROGONAISNAP:@NONCE@:END\0'
} 2>/dev/null"#;

pub(super) const BASH_CAPTURE_SCRIPT: &str = r#"{
\builtin printf 'TROGONAISNAP:@NONCE@:ENV\0'
/usr/bin/env -0
\builtin printf 'TROGONAISNAP:@NONCE@:NAMES\0'
\builtin printf '%s\0' $(\builtin compgen -a) $(\builtin compgen -A function)
\builtin printf 'TROGONAISNAP:@NONCE@:REPLAY\0'
for __trogonai_snapshot_name in $(\builtin compgen -A function); do
  case $__trogonai_snapshot_name in _*|__trogonai_snapshot_*) continue;; esac
  \builtin declare -f -- "$__trogonai_snapshot_name"
done
\builtin alias -p
for __trogonai_snapshot_name in extglob nullglob dotglob globstar nocaseglob failglob nocasematch globasciiranges; do
  \builtin shopt -p "$__trogonai_snapshot_name" 2>/dev/null
done
\builtin printf '\0TROGONAISNAP:@NONCE@:END\0'
} 2>/dev/null"#;
