//! Command-line front end for the standalone guest runner.

use std::io::{self, Write};
use std::path::PathBuf;

use anix_emu::runner::{run_file, DEFAULT_HEAP_SIZE, RunnerOptions, DEFAULT_LOAD_BIAS};

const EXIT_RUNTIME_ERROR: i32 = 1;
const EXIT_USAGE: i32 = 2;

const USAGE: &str = "\
Usage: anix-emu-run --root <guest-root> [--bias <hex>] [--max-instructions <n>] [--env KEY=VALUE]... [--] <guest-program> [guest-args...]

Run a static aarch64 Linux ELF on the clean-room runtime.

Options:
  --root <dir>              Guest filesystem root (required)
  --bias <hex>              Load bias for ET_DYN images (default 0x400000)
  --max-instructions <n>    Stop after n guest instructions
  --env KEY=VALUE           Add a guest environment variable (repeatable)
  -h, --help                Show this help

The guest program is resolved under the guest root; an absolute host path is
also accepted as the program image.
";

#[derive(Clone, Debug, PartialEq, Eq)]
struct CliOptions {
    root: PathBuf,
    bias: u64,
    max_instructions: Option<u64>,
    env: Vec<String>,
    program: PathBuf,
    argv: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    Run(CliOptions),
    Help,
}

fn main() {
    let code = run_main();
    std::process::exit(code);
}

fn run_main() -> i32 {
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(text) => args.push(text),
            Err(arg) => {
                eprintln!(
                    "anix-emu-run: argument is not valid UTF-8: {}",
                    arg.to_string_lossy()
                );
                eprint!("{USAGE}");
                return EXIT_USAGE;
            }
        }
    }

    let parsed = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("anix-emu-run: {message}");
            eprint!("{USAGE}");
            return EXIT_USAGE;
        }
    };
    let CliOptions {
        root,
        bias,
        max_instructions,
        env,
        program,
        argv,
    } = match parsed {
        Parsed::Help => {
            print!("{USAGE}");
            return 0;
        }
        Parsed::Run(options) => options,
    };

    let options = RunnerOptions {
        root,
        argv,
        env,
        max_instructions,
        load_bias: bias,
        heap_size: DEFAULT_HEAP_SIZE,
    };
    let result = match run_file(&program, &options) {
        Ok(result) => result,
        Err(err) => {
            eprintln!("anix-emu-run: {err}");
            return EXIT_RUNTIME_ERROR;
        }
    };

    {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        let _ = out.write_all(&result.stdout);
        let _ = out.flush();
    }
    {
        let stderr = io::stderr();
        let mut err_out = stderr.lock();
        let _ = err_out.write_all(&result.stderr);
        let _ = err_out.flush();
    }

    if result.budget_exhausted {
        eprintln!(
            "anix-emu-run: instruction budget exhausted after {} instructions",
            result.instructions
        );
        return EXIT_RUNTIME_ERROR;
    }
    if result.faulted {
        eprintln!(
            "anix-emu-run: guest fault after {} instructions: {}",
            result.instructions,
            result.fault.as_deref().unwrap_or("unknown fault")
        );
        return EXIT_RUNTIME_ERROR;
    }
    result.exit_status
}

fn parse_args(args: &[String]) -> Result<Parsed, String> {
    let mut root: Option<PathBuf> = None;
    let mut bias = DEFAULT_LOAD_BIAS;
    let mut max_instructions = None;
    let mut env = Vec::new();
    let mut positional: Vec<String> = Vec::new();
    let mut options_done = false;
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        if options_done {
            positional.push(arg.clone());
            index += 1;
            continue;
        }
        if arg == "--" {
            options_done = true;
            index += 1;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            return Ok(Parsed::Help);
        }

        if let Some((flag, value)) = arg.split_once('=') {
            if flag.starts_with("--") {
                match flag {
                    "--root" => {
                        root = Some(PathBuf::from(non_empty(flag, value)?));
                    }
                    "--bias" => {
                        bias = parse_bias(non_empty(flag, value)?)?;
                    }
                    "--max-instructions" => {
                        max_instructions = Some(parse_count(flag, non_empty(flag, value)?)?);
                    }
                    "--env" => {
                        let value = non_empty(flag, value)?;
                        validate_env(value)?;
                        env.push(value.to_owned());
                    }
                    _ => return Err(format!("unknown option: {flag}")),
                }
                index += 1;
                continue;
            }
        }

        match arg.as_str() {
            "--root" => {
                let value = option_value(args, index, "--root")?;
                root = Some(PathBuf::from(value));
                index += 2;
                continue;
            }
            "--bias" => {
                let value = option_value(args, index, "--bias")?;
                bias = parse_bias(value)?;
                index += 2;
                continue;
            }
            "--max-instructions" => {
                let value = option_value(args, index, "--max-instructions")?;
                max_instructions = Some(parse_count("--max-instructions", value)?);
                index += 2;
                continue;
            }
            "--env" => {
                let value = option_value(args, index, "--env")?;
                validate_env(value)?;
                env.push(value.to_owned());
                index += 2;
                continue;
            }
            _ if arg.starts_with('-') && arg != "-" => {
                return Err(format!("unknown option: {arg}"));
            }
            _ => {
                positional.extend_from_slice(&args[index..]);
                break;
            }
        }
    }

    let root = root.ok_or_else(|| "missing required --root <guest-root>".to_owned())?;
    if positional.is_empty() {
        return Err("missing guest program".to_owned());
    }
    let program = PathBuf::from(&positional[0]);
    Ok(Parsed::Run(CliOptions {
        root,
        bias,
        max_instructions,
        env,
        program,
        argv: positional,
    }))
}

fn option_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str, String> {
    let value = args
        .get(index + 1)
        .ok_or_else(|| format!("{flag} requires a value"))?;
    non_empty(flag, value)
}

fn non_empty<'a>(flag: &str, value: &'a str) -> Result<&'a str, String> {
    if value.is_empty() {
        Err(format!("{flag} requires a value"))
    } else {
        Ok(value)
    }
}

fn parse_bias(value: &str) -> Result<u64, String> {
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    if digits.is_empty() {
        return Err(format!("invalid --bias value: {value}"));
    }
    u64::from_str_radix(digits, 16).map_err(|_| format!("invalid --bias value: {value}"))
}

fn parse_count(flag: &str, value: &str) -> Result<u64, String> {
    let parsed = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
    } else {
        value.parse::<u64>()
    };
    parsed.map_err(|_| format!("invalid {flag} value: {value}"))
}

fn validate_env(value: &str) -> Result<(), String> {
    match value.split_once('=') {
        Some((key, _)) if !key.is_empty() => Ok(()),
        _ => Err(format!(
            "invalid --env value {value:?}, expected KEY=VALUE"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_full_command_line() {
        let parsed = parse_args(&args(&[
            "--root",
            "/tmp/root",
            "--bias",
            "0x200000",
            "--max-instructions",
            "42",
            "--env",
            "A=B",
            "--env=C=D",
            "--",
            "bin/tiny",
            "-x",
            "--help",
        ]))
        .unwrap();
        let Parsed::Run(options) = parsed else {
            panic!("expected run");
        };
        assert_eq!(options.root, PathBuf::from("/tmp/root"));
        assert_eq!(options.bias, 0x20_0000);
        assert_eq!(options.max_instructions, Some(42));
        assert_eq!(options.env, vec!["A=B".to_owned(), "C=D".to_owned()]);
        assert_eq!(options.program, PathBuf::from("bin/tiny"));
        assert_eq!(
            options.argv,
            vec!["bin/tiny".to_owned(), "-x".to_owned(), "--help".to_owned()]
        );
    }

    #[test]
    fn defaults_bias_and_parses_without_double_dash() {
        let parsed = parse_args(&args(&["--root", "/r", "prog", "arg"])).unwrap();
        let Parsed::Run(options) = parsed else {
            panic!("expected run");
        };
        assert_eq!(options.bias, DEFAULT_LOAD_BIAS);
        assert_eq!(options.max_instructions, None);
        assert!(options.env.is_empty());
        assert_eq!(options.argv, vec!["prog".to_owned(), "arg".to_owned()]);
    }

    #[test]
    fn accepts_attached_option_values() {
        let parsed = parse_args(&args(&[
            "--root=/r",
            "--bias=0x200000",
            "--max-instructions=7",
            "--env=K=V",
            "prog",
        ]))
        .unwrap();
        let Parsed::Run(options) = parsed else {
            panic!("expected run");
        };
        assert_eq!(options.root, PathBuf::from("/r"));
        assert_eq!(options.bias, 0x20_0000);
        assert_eq!(options.max_instructions, Some(7));
        assert_eq!(options.env, vec!["K=V".to_owned()]);
    }

    #[test]
    fn help_is_recognized_only_before_the_program() {
        assert_eq!(parse_args(&args(&["--help"])).unwrap(), Parsed::Help);
        assert_eq!(parse_args(&args(&["-h"])).unwrap(), Parsed::Help);
        let parsed = parse_args(&args(&["--root", "/r", "prog", "--help"])).unwrap();
        let Parsed::Run(options) = parsed else {
            panic!("expected run");
        };
        assert_eq!(options.argv, vec!["prog".to_owned(), "--help".to_owned()]);
    }

    #[test]
    fn rejects_bad_arguments() {
        let err = parse_args(&args(&[])).unwrap_err();
        assert!(err.contains("--root"), "unexpected error: {err}");

        let err = parse_args(&args(&["--root", "/r"])).unwrap_err();
        assert!(err.contains("guest program"), "unexpected error: {err}");

        let err = parse_args(&args(&["--root", "/r", "--unknown", "prog"])).unwrap_err();
        assert!(err.contains("unknown option"), "unexpected error: {err}");

        let err = parse_args(&args(&["--root", "/r", "--bias", "xyz", "prog"])).unwrap_err();
        assert!(err.contains("--bias"), "unexpected error: {err}");

        let err =
            parse_args(&args(&["--root", "/r", "--max-instructions", "-1", "prog"])).unwrap_err();
        assert!(err.contains("--max-instructions"), "unexpected error: {err}");

        let err =
            parse_args(&args(&["--root", "/r", "--env", "NO_EQUALS", "prog"])).unwrap_err();
        assert!(err.contains("--env"), "unexpected error: {err}");

        let err = parse_args(&args(&["--root"])).unwrap_err();
        assert!(err.contains("--root"), "unexpected error: {err}");

        let err = parse_args(&args(&["--root", "/r", "--env"])).unwrap_err();
        assert!(err.contains("--env"), "unexpected error: {err}");

        let err = parse_args(&args(&["--root", "/r", "--root=", "prog"])).unwrap_err();
        assert!(err.contains("--root"), "unexpected error: {err}");
    }
}
