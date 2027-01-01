use anyhow::Result;
use clap::CommandFactory;

use crate::cli::{Cli, Shell};

struct CompletionData {
    top: Vec<(String, String)>,
    nested: Vec<(String, Vec<(String, String)>)>,
}

impl CompletionData {
    fn from_clap() -> Self {
        let command = Cli::command();
        let mut top = Vec::new();
        let mut nested = Vec::new();

        for subcommand in command.get_subcommands().filter(|c| c.get_name() != "help") {
            let name = subcommand.get_name().to_string();
            let about = about_of(subcommand);
            top.push((name.clone(), about));

            let children: Vec<(String, String)> = subcommand
                .get_subcommands()
                .filter(|c| c.get_name() != "help")
                .map(|c| (c.get_name().to_string(), about_of(c)))
                .collect();
            if !children.is_empty() {
                nested.push((name, children));
            }
        }

        Self { top, nested }
    }

    fn top_names(&self) -> String {
        self.top
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn nested_names(&self, name: &str) -> Option<String> {
        self.nested
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, children)| {
                children
                    .iter()
                    .map(|(child, _)| child.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
    }
}

fn about_of(command: &clap::Command) -> String {
    command
        .get_about()
        .map(|about| {
            about
                .to_string()
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

fn bash(data: &CompletionData) -> String {
    let mut out = String::new();
    out.push_str("_anix() {\n");
    out.push_str("    local cur sub global_flags top_commands sub_commands\n");
    out.push_str("    cur=\"${COMP_WORDS[COMP_CWORD]}\"\n");
    out.push_str("    global_flags=\"--json --yes --dry-run --help --version\"\n");
    out.push_str(&format!("    top_commands=\"{}\"\n", data.top_names()));
    out.push_str("    if [[ ${COMP_CWORD} -eq 1 ]]; then\n");
    out.push_str(
        "        COMPREPLY=( $(compgen -W \"${top_commands} ${global_flags}\" -- \"${cur}\") )\n",
    );
    out.push_str("        return 0\n");
    out.push_str("    fi\n");
    out.push_str("    sub=\"${COMP_WORDS[1]}\"\n");
    out.push_str("    case \"${sub}\" in\n");
    for (name, _) in &data.top {
        if let Some(names) = data.nested_names(name) {
            out.push_str(&format!("        {name}) sub_commands=\"{names}\" ;;\n"));
        }
    }
    out.push_str("        *) sub_commands=\"\" ;;\n");
    out.push_str("    esac\n");
    out.push_str("    if [[ -z \"${sub_commands}\" ]]; then\n");
    out.push_str("        COMPREPLY=( $(compgen -W \"${global_flags}\" -- \"${cur}\") )\n");
    out.push_str("    else\n");
    out.push_str(
        "        COMPREPLY=( $(compgen -W \"${sub_commands} ${global_flags}\" -- \"${cur}\") )\n",
    );
    out.push_str("    fi\n");
    out.push_str("}\n");
    out.push_str("complete -F _anix anix\n");
    out
}

fn zsh_quote(text: &str) -> String {
    text.replace('\'', "'\\''")
}

fn zsh(data: &CompletionData) -> String {
    let mut out = String::new();
    out.push_str("#compdef anix\n\n");
    out.push_str("_anix() {\n");
    out.push_str("  local -a commands\n");
    out.push_str("  commands=(\n");
    for (name, about) in &data.top {
        out.push_str(&format!(
            "    '{}:{}'\n",
            zsh_quote(name),
            zsh_quote(&zsh_quote_text(about))
        ));
    }
    out.push_str("  )\n");
    out.push_str("  if (( CURRENT == 2 )); then\n");
    out.push_str("    _describe 'command' commands\n");
    out.push_str("    return\n");
    out.push_str("  fi\n");
    out.push_str("  case \"${words[2]}\" in\n");
    for (name, children) in &data.nested {
        out.push_str(&format!("    '{}')\n", zsh_quote(name)));
        out.push_str("      local -a subcommands\n");
        out.push_str("      subcommands=(\n");
        for (child, about) in children {
            out.push_str(&format!(
                "        '{}:{}'\n",
                zsh_quote(child),
                zsh_quote(&zsh_quote_text(about))
            ));
        }
        out.push_str("      )\n");
        out.push_str("      _describe 'subcommand' subcommands\n");
        out.push_str("      ;;\n");
    }
    out.push_str("  esac\n");
    out.push_str("}\n\n");
    out.push_str("_anix \"$@\"\n");
    out
}

fn zsh_quote_text(text: &str) -> String {
    text.replace(':', "\\:")
}

fn fish(data: &CompletionData) -> String {
    let mut out = String::new();
    for (flag, help) in [
        ("--json", "Emit machine-readable JSON where supported."),
        ("--yes", "Assume yes for confirmation prompts."),
        ("--dry-run", "Preview changes without applying them."),
        ("--help", "Print help."),
        ("--version", "Print version."),
    ] {
        out.push_str(&format!(
            "complete -c anix -n '__fish_use_subcommand' -l {} -d '{}'\n",
            flag.trim_start_matches("--"),
            help
        ));
    }
    for (name, about) in &data.top {
        out.push_str(&format!(
            "complete -c anix -n '__fish_use_subcommand' -a '{}' -d '{}'\n",
            name,
            about.replace('\'', "\\'")
        ));
    }
    for (name, children) in &data.nested {
        for (child, about) in children {
            out.push_str(&format!(
                "complete -c anix -n '__fish_seen_subcommand_from {}' -a '{}' -d '{}'\n",
                name,
                child,
                about.replace('\'', "\\'")
            ));
        }
    }
    out
}

fn powershell(data: &CompletionData) -> String {
    let mut out = String::new();
    out.push_str("Register-ArgumentCompleter -Native -CommandName 'anix' -ScriptBlock {\n");
    out.push_str("    param($wordToComplete, $commandAst, $cursorPosition)\n");
    out.push_str(&format!(
        "    $commands = @({})\n",
        data.top
            .iter()
            .map(|(name, _)| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push_str("    $subcommands = @{\n");
    for (name, children) in &data.nested {
        out.push_str(&format!(
            "        '{name}' = @({})\n",
            children
                .iter()
                .map(|(child, _)| format!("'{child}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out.push_str("    }\n");
    out.push_str(
        "    $tokens = @($commandAst.CommandElements | ForEach-Object { $_.ToString() })\n",
    );
    out.push_str("    if ($tokens.Count -ge 2 -and $subcommands.ContainsKey($tokens[1])) {\n");
    out.push_str("        $candidates = $subcommands[$tokens[1]]\n");
    out.push_str("    } elseif ($tokens.Count -le 1) {\n");
    out.push_str("        $candidates = $commands\n");
    out.push_str("    } else {\n");
    out.push_str(
        "        $candidates = @('--json', '--yes', '--dry-run', '--help', '--version')\n",
    );
    out.push_str("    }\n");
    out.push_str(
        "    $candidates | Where-Object { $_ -like \"$wordToComplete*\" } | ForEach-Object {\n",
    );
    out.push_str("        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n");
    out.push_str("    }\n");
    out.push_str("}\n");
    out
}

fn elvish(data: &CompletionData) -> String {
    let mut out = String::new();
    out.push_str("set edit:completion:arg-completer[anix] = {|@words|\n");
    out.push_str(&format!("    var commands = [{}]\n", data.top_names()));
    out.push_str("    if (== (count $words) 2) {\n");
    out.push_str("        put $commands\n");
    out.push_str("    } else {\n");
    out.push_str("        put --json --yes --dry-run --help --version\n");
    out.push_str("    }\n");
    out.push_str("}\n");
    out
}

pub fn render(shell: Shell) -> String {
    let data = CompletionData::from_clap();
    match shell {
        Shell::Bash => bash(&data),
        Shell::Zsh => zsh(&data),
        Shell::Fish => fish(&data),
        Shell::Powershell => powershell(&data),
        Shell::Elvish => elvish(&data),
    }
}

pub fn run(shell: Shell) -> Result<()> {
    print!("{}", render(shell));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completions_include_top_level_commands_for_every_shell() {
        for shell in [
            Shell::Bash,
            Shell::Zsh,
            Shell::Fish,
            Shell::Powershell,
            Shell::Elvish,
        ] {
            let script = render(shell);
            assert!(!script.is_empty(), "empty completions for {shell:?}");
            assert!(
                script.contains("anix"),
                "missing program name for {shell:?}"
            );
            assert!(script.contains("install"), "missing install for {shell:?}");
            assert!(script.contains("secrets"), "missing secrets for {shell:?}");
        }
    }
}
