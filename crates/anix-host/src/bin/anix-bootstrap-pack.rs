//! Pack a bootstrap root into the sealed archive and manifest.
//!
//! This is a build-time helper for the `anix-bootstrap` Nix derivation, not a
//! user command: it turns an assembled root directory into the archive the
//! iOS app verifies and installs.

use std::path::PathBuf;
use std::process::ExitCode;

use anix_host::bootstrap::pack::pack_to;

const USAGE: &str = "\
usage: anix-bootstrap-pack --source DIR --version VERSION --schema N \
--archive FILE --manifest FILE

  --source DIR       bootstrap root to pack
  --version VERSION  manifest version, also the version directory name
  --schema N         manifest schema version
  --archive FILE     sealed archive to write
  --manifest FILE    manifest JSON to write
";

struct Args {
    source: PathBuf,
    version: String,
    schema: u32,
    archive: PathBuf,
    manifest: PathBuf,
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("anix-bootstrap-pack: {message}");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("anix-bootstrap-pack: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let packed = pack_to(
        &args.source,
        &args.version,
        args.schema,
        &args.archive,
        &args.manifest,
    )
    .map_err(|error| error.to_string())?;
    eprintln!(
        "anix-bootstrap-pack: {} files, {} bytes, archive {}",
        packed.manifest.files.len(),
        packed.manifest.total_size(),
        packed.manifest.archive_sha256
    );
    Ok(())
}

/// Parse the arguments. `Ok(None)` means help was requested.
fn parse(args: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let mut source = None;
    let mut version = None;
    let mut schema = None;
    let mut archive = None;
    let mut manifest = None;
    let mut args = args;
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(None);
        }
        let value = args
            .next()
            .ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--source" => source = Some(PathBuf::from(value)),
            "--version" => version = Some(value),
            "--schema" => {
                schema = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| format!("invalid schema version: {value}"))?,
                )
            }
            "--archive" => archive = Some(PathBuf::from(value)),
            "--manifest" => manifest = Some(PathBuf::from(value)),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Some(Args {
        source: source.ok_or("--source is required")?,
        version: version.ok_or("--version is required")?,
        schema: schema.ok_or("--schema is required")?,
        archive: archive.ok_or("--archive is required")?,
        manifest: manifest.ok_or("--manifest is required")?,
    }))
}
