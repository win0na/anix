//! Small logger honoring REX_BLOCK_LOG, falling back to stderr. Rex discards a
//! plugin's stderr, so the file is the useful place when debugging.

use std::env;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn line(message: &str) {
    let message = message.replace(['\r', '\n'], " ");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let text = format!("{now:.3} {} {message}\n", std::process::id());
    if let Some(path) = env::var_os("REX_BLOCK_LOG").filter(|v| !v.is_empty()) {
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut file) => {
                let _ = file.write_all(text.as_bytes());
                return;
            }
            Err(_) => {}
        }
    }
    eprint!("{text}");
}
