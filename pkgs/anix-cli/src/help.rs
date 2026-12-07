use std::fmt::Write as _;

use clap::{Arg, Command, CommandFactory};

use crate::cli::Cli;

/// Render every command, argument, and default as Markdown.
pub fn markdown() -> String {
    let mut out = String::new();
    // `build` propagates the global flags into every subcommand, the way clap
    // does before it prints `--help`; without it the subcommand tables would
    // omit `--yes` and `--dry-run`.
    let mut root = Cli::command();
    root.build();
    let mut path = vec!["anix".to_string()];
    render(&root, &mut path, &mut out, true);
    out
}

fn render(cmd: &Command, path: &mut Vec<String>, out: &mut String, top: bool) {
    let name = path.join(" ");
    if top {
        writeln!(out, "## Command reference\n").ok();
        if let Some(about) = text(cmd.get_about()) {
            writeln!(out, "{about}\n").ok();
        }
        writeln!(out, "### Usage\n").ok();
        writeln!(out, "```\n{name} [OPTIONS] <COMMAND>\n```\n").ok();
    } else {
        writeln!(out, "### `{name}`\n").ok();
        if let Some(about) = text(cmd.get_about()) {
            writeln!(out, "{about}\n").ok();
        }
    }

    let options: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|arg| arg.get_long().is_some() || arg.get_short().is_some())
        .filter(|arg| !is_builtin(arg))
        // The global flags reach every subcommand through `build`. Repeating
        // all seven under each one buries the options that belong to that
        // command, so the top-level section documents them once.
        .filter(|arg| top || !arg.is_global_set())
        .collect();
    let positionals: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|arg| arg.is_positional())
        .collect();
    if !options.is_empty() || !positionals.is_empty() {
        if top {
            writeln!(out, "### Global options\n").ok();
        }
        writeln!(out, "| Argument | Default | What it does |").ok();
        writeln!(out, "| --- | --- | --- |").ok();
        for arg in positionals.iter().chain(options.iter()) {
            writeln!(
                out,
                "| `{}` | {} | {} |",
                signature(arg),
                default(arg),
                describe(arg)
            )
            .ok();
        }
        writeln!(out).ok();
        if top {
            writeln!(out, "Every subcommand accepts these options.\n").ok();
        }
    }

    let subs: Vec<&Command> = cmd
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .collect();
    if !subs.is_empty() {
        writeln!(out, "| Command | What it does |").ok();
        writeln!(out, "| --- | --- |").ok();
        for sub in &subs {
            writeln!(
                out,
                "| `{name} {}` | {} |",
                sub.get_name(),
                text(sub.get_about()).unwrap_or_default()
            )
            .ok();
        }
        writeln!(out).ok();
    }

    for sub in subs {
        path.push(sub.get_name().to_string());
        render(sub, path, out, false);
        path.pop();
    }
}

fn signature(arg: &Arg) -> String {
    let mut value = String::new();
    if let Some(short) = arg.get_short() {
        value.push('-');
        value.push(short);
        value.push_str(", ");
    }
    if let Some(long) = arg.get_long() {
        value.push_str("--");
        value.push_str(long);
    } else if arg.get_index().is_some() {
        value.push_str(&format!("<{}>", arg.get_id()));
    }
    if !arg.get_action().takes_values() {
        return value;
    }
    if let Some(names) = arg.get_value_names() {
        let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        if !names.is_empty() {
            value.push(' ');
            value.push_str(&format!("<{}>", names.join("> <")));
        }
    }
    if arg.get_long().is_none() && arg.get_short().is_none() && arg.is_positional() {
        let name = arg.get_id().to_string();
        value = if arg.is_required_set() {
            format!("<{name}>")
        } else {
            format!("[{name}]")
        };
    }
    value
}

/// The long help when clap has it, so the notes in a `long_help` string
/// (`ANIX_QUIET`, the honest `-v` text) reach the reference. A Markdown table
/// holds one line per row, so paragraphs are collapsed to spaces.
fn describe(arg: &Arg) -> String {
    let long = arg.get_long_help().or_else(|| arg.get_help());
    let mut text = text(long).map(|value| one_line(&value)).unwrap_or_default();
    let values: Vec<String> = arg
        .get_possible_values()
        .into_iter()
        .filter(|value| !value.is_hide_set())
        .map(|value| value.get_name().to_string())
        .collect();
    if !values.is_empty() {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!("[possible values: {}]", values.join(", ")));
    }
    text
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `-h`/`--help` and `-V`/`--version` are clap's own; the tables leave them out.
fn is_builtin(arg: &Arg) -> bool {
    matches!(arg.get_id().as_str(), "help" | "version")
}

fn default(arg: &Arg) -> String {
    // `build` gives every boolean flag a `false` default; `--help` does not
    // print one, and neither should the table.
    if matches!(
        arg.get_action(),
        clap::ArgAction::SetTrue | clap::ArgAction::SetFalse
    ) {
        return String::new();
    }
    let values: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|value| value.to_string_lossy().to_string())
        .collect();
    if values.is_empty() {
        return String::new();
    }
    format!("`{}`", values.join(", "))
}

fn text(value: Option<&clap::builder::StyledStr>) -> Option<String> {
    value
        .map(|value| value.to_string().trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_command_and_the_global_flags() {
        let text = markdown();
        for needle in [
            "## Command reference",
            "### `anix install`",
            "### `anix mac`",
            "### `anix apw`",
            "### `anix herdr`",
            "### `anix ttt`",
            "### `anix doctor`",
            "--yes",
            "--dry-run",
            "--quiet",
            "--verbose",
            "--no-progress",
            "--json",
            "--color",
        ] {
            assert!(text.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn subcommands_list_their_own_flags_and_the_globals_once() {
        let text = markdown();
        let install = text
            .split("### `anix install`")
            .nth(1)
            .and_then(|rest| rest.split("\n### ").next())
            .expect("no anix install section");
        assert!(install.contains("`--migrate`"), "{install}");
        assert!(
            !install.contains("`--yes`") && !install.contains("`--dry-run`"),
            "anix install repeats the global flags:\n{install}"
        );

        let globals = text
            .split("### Global options")
            .nth(1)
            .and_then(|rest| rest.split("\n### ").next())
            .expect("no global options section");
        assert!(
            globals.contains("`--yes`") && globals.contains("`--dry-run`"),
            "the global section lost the flags:\n{globals}"
        );
        // The long help carries the environment notes that the short `-h`
        // text drops; `anix help --markdown` must show them.
        assert!(
            globals.contains("ANIX_QUIET sets the same count"),
            "ANIX_QUIET note missing:\n{globals}"
        );
        assert!(
            globals.contains("ANIX_VERBOSE sets the count"),
            "ANIX_VERBOSE note missing:\n{globals}"
        );
        assert!(
            globals.contains("levels above one currently add nothing"),
            "the honest -v text is missing:\n{globals}"
        );

        assert!(
            text.contains("[possible values: anix, amac]"),
            "doctor lost the host values"
        );
        assert!(
            text.contains("[possible values: ide, bar, sidebar, ttt]"),
            "herdr action lost the action values"
        );
        assert!(
            !text.contains("| `-h, --help` |"),
            "clap's own help flag should not be a row"
        );
    }

    #[test]
    fn is_stable() {
        assert_eq!(markdown(), markdown());
    }
}
