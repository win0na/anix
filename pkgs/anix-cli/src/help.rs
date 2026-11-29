use std::fmt::Write as _;

use clap::{Arg, Command, CommandFactory};

use crate::cli::Cli;

/// Render every command, argument, and default as Markdown.
pub fn markdown() -> String {
    let mut out = String::new();
    let root = Cli::command();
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
        .collect();
    let positionals: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|arg| arg.is_positional())
        .collect();
    if !options.is_empty() || !positionals.is_empty() {
        writeln!(out, "| Argument | Default | What it does |").ok();
        writeln!(out, "| --- | --- | --- |").ok();
        for arg in positionals.iter().chain(options.iter()) {
            writeln!(
                out,
                "| `{}` | {} | {} |",
                signature(arg),
                default(arg),
                text(arg.get_help()).unwrap_or_default()
            )
            .ok();
        }
        writeln!(out).ok();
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

fn default(arg: &Arg) -> String {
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
            "### `anix migrate`",
            "### `anix apw`",
            "### `anix herdr`",
            "### `anix ttt`",
            "### `anix doctor`",
            "--yes",
            "--dry-run",
            "--json",
        ] {
            assert!(text.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn is_stable() {
        assert_eq!(markdown(), markdown());
    }
}
