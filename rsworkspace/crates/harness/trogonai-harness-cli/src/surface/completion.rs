//! Offline shell completion built from the command and settings registries.

use super::parse::RunResult;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use trogonai_harness_commands::TopLevelRegistry;
use trogonai_harness_config::settings_registry::{SETTINGS, SettingValueKind};

#[derive(Debug, Clone, Copy)]
pub(crate) enum Shell {
    Bash,
    Zsh,
    Fish,
}
impl Shell {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            "fish" => Some(Self::Fish),
            _ => None,
        }
    }
}
/// The command a completion script completes, and the names its shell
/// functions use.
///
/// `trogonai-agent` and `trogonai-tui` each print a script; a person may source
/// both. Each script registers only its own command and defines only
/// functions under its own prefix, so neither replaces the other's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Program {
    /// The command the script registers.
    command: &'static str,
    /// Further names registered to complete the same way.
    aliases: &'static [&'static str],
    /// The stem of every shell function the script defines.
    prefix: &'static str,
    /// Whether the command offers the interactive `tui` mode.
    interactive: bool,
}

impl Program {
    /// `trogonai-agent`, with its compatibility name `trogonai`.
    pub(crate) const AGENT: Self = Self {
        command: "trogonai-agent",
        aliases: &["trogonai"],
        prefix: "trogonai",
        interactive: false,
    };
    /// `trogonai-tui`, which also offers the interactive mode.
    pub(crate) const TUI: Self = Self {
        command: "trogonai-tui",
        aliases: &[],
        prefix: "trogonai_tui",
        interactive: true,
    };

    /// The program this process completes.
    fn current() -> Self {
        if crate::entry::interactive_available() {
            Self::TUI
        } else {
            Self::AGENT
        }
    }
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
fn flags(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(|c: char| c.is_whitespace() || c == ',' || c == '|')
        .filter(|word| word.starts_with('-'))
        .map(|word| word.trim_end_matches([',', '|']))
}

pub(crate) fn render(shell: Shell, registry: TopLevelRegistry, program: Program) -> String {
    let script = render_agent_names(shell, registry, program.interactive);
    rename_for(script, shell, program)
}

/// The script under `trogonai-agent`'s names, which [`rename_for`] then gives
/// the program's own command and function names.
fn render_agent_names(shell: Shell, registry: TopLevelRegistry, interactive: bool) -> String {
    let mut output = String::new();
    let commands = registry
        .specs
        .iter()
        .filter(|spec| !spec.hidden_from_top_level_help)
        .flat_map(|spec| {
            std::iter::once(spec.token).chain(spec.aliases.iter().copied().filter(|alias| !alias.starts_with('-')))
        })
        // `tui` names the interactive mode, which only `trogonai-tui` has.
        .chain(interactive.then_some("tui"))
        .collect::<BTreeSet<_>>();
    let keys = SETTINGS.iter().map(|setting| setting.key).collect::<Vec<_>>();
    if matches!(shell, Shell::Fish) {
        return render_fish(registry, &commands);
    }
    output.push_str("__trogonai_config_values() {\n  case \"$1\" in\n");
    for setting in SETTINGS {
        let values = value_choices(setting.kind);
        if !values.is_empty() {
            writeln!(output, "    {}) printf '%s\\n' {} ;;", quote(setting.key), values).unwrap();
        }
    }
    output.push_str("  esac\n}\n__trogonai_assignment() {\n  local raw=$1 prefix=$2 key\n  case \"$raw\" in\n    *=*) key=${raw%%=*}; __trogonai_config_values \"$key\" | while IFS= read -r value; do printf '%s%s=%s\\n' \"$prefix\" \"$key\" \"$value\"; done ;;\n    *) printf '%s\\n'");
    for key in &keys {
        write!(output, " {}", quote(key)).unwrap();
    }
    output.push_str(" | while IFS= read -r key; do printf '%s%s=\\n' \"$prefix\" \"$key\"; done ;;\n  esac\n}\n");
    output.push_str("__trogonai_candidates() {\n  local current=$1 command='' verb='' key='' previous='' skip='' scope='' word\n  shift\n  for word in \"$@\"; do\n    if [ -n \"$skip\" ]; then skip=''; previous=$word; continue; fi\n    case \"$word\" in\n      --) return ;;\n      --project|--workspace) scope=$word ;;\n");
    let value_flags = registry
        .specs
        .iter()
        .flat_map(|spec| spec.options)
        .filter(|option| option.flag.split_whitespace().count() > 1)
        .flat_map(|option| flags(option.flag))
        .chain(
            registry
                .flags
                .iter()
                .filter(|flag| flag.usage.split_whitespace().count() > 1)
                .flat_map(|flag| flags(flag.usage)),
        )
        .chain(["--config"])
        .collect::<BTreeSet<_>>();
    for flag in value_flags {
        writeln!(output, "      {}) skip=1 ;;", quote(flag)).unwrap();
    }
    output.push_str("      -*) ;;\n      *) if [ -z \"$command\" ]; then command=$word; elif [ -z \"$verb\" ]; then verb=$word; elif [ -z \"$key\" ]; then key=$word; fi ;;\n    esac\n    previous=$word\n  done\n  case \"$previous\" in\n    --config) __trogonai_assignment \"$current\" ''; return ;;\n    --permission-mode) printf '%s\\n' ask auto full-access; return ;;\n    --effort) printf '%s\\n' auto; return ;;\n  esac\n  case \"$current\" in --config=*) __trogonai_assignment \"${current#--config=}\" '--config='; return ;; esac\n  if [ \"$command\" = config ] && [ -n \"$scope\" ] && { [ \"$verb\" = set ] || [ \"$verb\" = unset ]; }; then return; fi\n  case \"$command\" in\n");
    writeln!(
        output,
        "    '') printf '%s\\n' {} ;;",
        commands.iter().map(|word| quote(word)).collect::<Vec<_>>().join(" ")
    )
    .unwrap();
    output.push_str("    config)\n      case \"$verb\" in\n        '') printf '%s\\n' list get set unset schema ;;\n        get|unset) printf '%s\\n'");
    for key in &keys {
        write!(output, " {}", quote(key)).unwrap();
    }
    output.push_str(" ;;\n        set)\n          case \"$key\" in\n            '') printf '%s\\n'");
    for key in &keys {
        write!(output, " {}", quote(key)).unwrap();
    }
    output.push_str(" ;;\n");
    for setting in SETTINGS {
        let values = match setting.kind {
            SettingValueKind::Boolean => "true false",
            SettingValueKind::Channel => "stable dev",
            SettingValueKind::Theme => "light dark",
            _ => continue,
        };
        writeln!(
            output,
            "            {}) printf '%s\\n' {} ;;",
            quote(setting.key),
            values
        )
        .unwrap();
    }
    output.push_str("          esac ;;\n      esac ;;\n    completion) printf '%s\\n' bash zsh fish ;;\n");
    for spec in registry.specs {
        let flags = spec
            .options
            .iter()
            .flat_map(|option| flags(option.flag))
            .collect::<BTreeSet<_>>();
        if flags.is_empty() {
            continue;
        }
        writeln!(
            output,
            "    {}) printf '%s\\n' {} ;;",
            quote(spec.token),
            flags.iter().map(|flag| quote(flag)).collect::<Vec<_>>().join(" ")
        )
        .unwrap();
    }
    output.push_str("  esac\n  case \"$current\" in -*) printf '%s\\n'");
    for flag in registry.flags.iter().flat_map(|flag| flags(flag.usage)) {
        write!(output, " {}", quote(flag)).unwrap();
    }
    output.push_str(" ;; esac\n}\n");
    match shell {
        Shell::Bash=>output.push_str("_trogonai() {\n  local current=${COMP_WORDS[COMP_CWORD]} candidate\n  COMPREPLY=()\n  while IFS= read -r candidate; do\n    case \"$candidate\" in \"$current\"*) COMPREPLY+=(\"$candidate\");; esac\n  done < <(__trogonai_candidates \"$current\" \"${COMP_WORDS[@]:1:COMP_CWORD-1}\")\n}\ncomplete -F _trogonai trogonai-agent trogonai\n"),
        Shell::Zsh=>output.push_str("_trogonai() {\n  local -a candidates\n  candidates=(\"${(@f)$(__trogonai_candidates \"$words[CURRENT]\" \"${words[@]:1:$((CURRENT-2))}\")}\")\n  compadd -- \"${candidates[@]}\"\n}\ncompdef _trogonai trogonai-agent trogonai\n"),
        Shell::Fish=>unreachable!(),
    }
    output
}

/// Gives a script rendered under `trogonai-agent`'s names the command and
/// function names of `program`. Only registrations and function names change;
/// descriptions that mention a command are left as written.
fn rename_for(script: String, shell: Shell, program: Program) -> String {
    if program == Program::AGENT {
        return script;
    }
    let registered = std::iter::once(program.command)
        .chain(program.aliases.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    let mut script = script
        .replace("__trogonai_", &format!("__{}_", program.prefix))
        .replace("_trogonai()", &format!("_{}()", program.prefix));
    match shell {
        Shell::Bash => {
            script = script.replace(
                "complete -F _trogonai trogonai-agent trogonai\n",
                &format!("complete -F _{} {registered}\n", program.prefix),
            );
        }
        Shell::Zsh => {
            script = script.replace(
                "compdef _trogonai trogonai-agent trogonai\n",
                &format!("compdef _{} {registered}\n", program.prefix),
            );
        }
        Shell::Fish => {
            script = script
                .replace(
                    "complete -c trogonai -w trogonai-agent\n",
                    &program
                        .aliases
                        .iter()
                        .map(|alias| format!("complete -c {alias} -w {}\n", program.command))
                        .collect::<String>(),
                )
                .replace(
                    "complete -c trogonai-agent ",
                    &format!("complete -c {} ", program.command),
                );
        }
    }
    script
}

fn value_choices(kind: SettingValueKind) -> &'static str {
    match kind {
        SettingValueKind::Boolean => "true false",
        SettingValueKind::Channel => "stable dev",
        SettingValueKind::Theme => "light dark",
        SettingValueKind::Unsigned { .. } => "",
    }
}

fn render_fish(registry: TopLevelRegistry, commands: &BTreeSet<&str>) -> String {
    let mut output = String::from(
        "function __trogonai_positions\n  set -l skip 0\n  set -l tokens (commandline -opc)\n  for word in $tokens[2..-1]\n    if test $skip = 1\n      set skip 0\n      continue\n    end\n    switch $word\n      case --\n        echo __ended\n        return\n",
    );
    let value_flags = registry
        .specs
        .iter()
        .flat_map(|spec| spec.options)
        .filter(|option| option.flag.split_whitespace().count() > 1)
        .flat_map(|option| flags(option.flag))
        .chain(
            registry
                .flags
                .iter()
                .filter(|flag| flag.usage.split_whitespace().count() > 1)
                .flat_map(|flag| flags(flag.usage)),
        )
        .chain(["--config"])
        .collect::<BTreeSet<_>>();
    writeln!(
        output,
        "      case {}\n        set skip 1",
        value_flags.iter().map(|flag| quote(flag)).collect::<Vec<_>>().join(" ")
    )
    .unwrap();
    output.push_str("      case '-*'\n      case '*'\n        echo $word\n    end\n  end\nend\nfunction __trogonai_context\n  set -l words (__trogonai_positions)\n  if contains -- __ended $words\n    return 1\n  end\n  test (count $words) -eq $argv[1]; or return 1\n  if test (count $argv) -gt 1\n    test \"$words[1]\" = \"$argv[2]\"; or return 1\n  end\n  if test (count $argv) -gt 2\n    contains -- $words[2] $argv[3..-1]; or return 1\n  end\nend\ncomplete -c trogonai-agent -f\n");
    writeln!(
        output,
        "complete -c trogonai-agent -n '__trogonai_context 0' -a {}",
        quote(&commands.iter().copied().collect::<Vec<_>>().join(" "))
    )
    .unwrap();
    for spec in registry.specs {
        for option in spec.options {
            for flag in flags(option.flag) {
                let (switch, name) = if let Some(name) = flag.strip_prefix("--") {
                    if name.is_empty() {
                        continue;
                    }
                    ("-l", name)
                } else if flag.len() == 2 {
                    ("-s", &flag[1..])
                } else {
                    continue;
                };
                let required = if option.flag.split_whitespace().count() > 1 {
                    " -r"
                } else {
                    ""
                };
                writeln!(
                    output,
                    "complete -c trogonai-agent -n {} {switch} {}{required} -d {}",
                    quote(&format!("__fish_seen_subcommand_from {}", spec.token)),
                    quote(name),
                    quote(option.description)
                )
                .unwrap();
            }
        }
    }
    for flag in registry.flags {
        for name in flags(flag.usage)
            .filter_map(|flag| flag.strip_prefix("--"))
            .filter(|name| !name.is_empty())
        {
            let required = if flag.usage.split_whitespace().count() > 1 {
                " -r"
            } else {
                ""
            };
            writeln!(
                output,
                "complete -c trogonai-agent -l {}{required} -d {}",
                quote(name),
                quote(flag.description)
            )
            .unwrap();
        }
    }
    output.push_str("function __trogonai_assignments\n  set -l raw (string replace -r '^--config=' '' -- (commandline -ct))\n  set -l key (string split -m1 = -- $raw)[1]\n  if string match -q '*=*' -- $raw\n    switch $key\n");
    for setting in SETTINGS {
        let values = value_choices(setting.kind);
        if !values.is_empty() {
            writeln!(output, "      case {}", quote(setting.key)).unwrap();
            for value in values.split_whitespace() {
                writeln!(output, "        echo {}", quote(&format!("{}={value}", setting.key))).unwrap();
            }
        }
    }
    output.push_str("    end\n  else\n");
    for setting in SETTINGS {
        writeln!(output, "    echo {}", quote(&format!("{}=", setting.key))).unwrap();
    }
    output.push_str("  end\nend\ncomplete -c trogonai-agent -l config -r -a '(__trogonai_assignments)'\n");
    output.push_str("complete -c trogonai-agent -n '__trogonai_context 1 config' -a 'list get set unset schema'\ncomplete -c trogonai-agent -n '__trogonai_context 1 completion' -a 'bash zsh fish'\n");
    let keys = SETTINGS.iter().map(|setting| setting.key).collect::<Vec<_>>().join(" ");
    writeln!(
        output,
        "complete -c trogonai-agent -n '__trogonai_context 2 config get set unset' -a {}",
        quote(&keys)
    )
    .unwrap();
    for setting in SETTINGS {
        let values = value_choices(setting.kind);
        if !values.is_empty() {
            writeln!(
                output,
                "complete -c trogonai-agent -n {} -a {}",
                quote(&format!(
                    "__trogonai_context 3 config set; and test ( __trogonai_positions )[3] = {}",
                    quote(setting.key)
                )),
                quote(values)
            )
            .unwrap();
        }
    }
    output.push_str("complete -c trogonai -w trogonai-agent\n");
    output
}

pub(crate) fn dispatch(
    args: &[String],
    registry: TopLevelRegistry,
    stdout: &super::parse::WriteFn,
    stderr: &super::parse::WriteFn,
) -> super::parse::RunResult {
    let program = Program::current();
    if args.len() == 1 && matches!(args[0].as_str(), "--help" | "-h") {
        return if stdout(&format!("{} completion <bash|zsh|fish>\n", program.command)).is_ok() {
            RunResult::HandledSuccess
        } else {
            RunResult::HandledFailure
        };
    }
    let shell = (args.len() == 1).then(|| Shell::parse(&args[0])).flatten();
    let Some(shell) = shell else {
        let _ = stderr(&format!(
            "{} completion: expected bash, zsh, or fish\n",
            program.command
        ));
        return RunResult::HandledExit(2);
    };
    if stdout(&render(shell, registry, program)).is_ok() {
        RunResult::HandledSuccess
    } else {
        RunResult::HandledFailure
    }
}

#[cfg(test)]
mod tests;
