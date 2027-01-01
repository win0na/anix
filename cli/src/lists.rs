use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{config_root, resolve_host_name};
use crate::host::{enabled_features, read_host_options};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListReport {
    pub kind: String,
    pub configured: bool,
    pub items: Vec<String>,
    pub message: String,
}

pub fn list_report(kind: &str, configured: bool) -> ListReport {
    let message = if configured {
        format!("{kind} listing is available from the host configuration")
    } else {
        format!("not configured: config root not found")
    };
    ListReport {
        kind: kind.to_string(),
        configured,
        items: Vec::new(),
        message,
    }
}

pub fn run(kind: &str, json: bool) -> Result<()> {
    let root = config_root();
    let configured = root.is_dir();
    let report = if !configured {
        let mut report = list_report(kind, false);
        report.message = format!("not configured: {} not found", root.display());
        report
    } else {
        let host = resolve_host_name()?;
        let options = read_host_options(&root, &host)?;
        let items = match kind {
            "profiles" => options.profiles.clone(),
            "features" => enabled_features(&options),
            _ => Vec::new(),
        };
        ListReport {
            kind: kind.to_string(),
            configured: true,
            items,
            message: format!("{kind} for host {host}"),
        }
    };
    if json {
        let rendered =
            serde_json::to_string_pretty(&report).context("serializing list report as JSON")?;
        println!("{rendered}");
    } else if report.items.is_empty() {
        println!("{}", report.message);
    } else {
        for item in &report.items {
            println!("{item}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_configured_report_serializes() {
        let report = list_report("profiles", false);
        let value = serde_json::to_value(&report).expect("serialize list report");
        assert_eq!(value["kind"], "profiles");
        assert_eq!(value["configured"], false);
        assert_eq!(value["items"], serde_json::json!([]));
        assert!(value["message"]
            .as_str()
            .unwrap()
            .contains("not configured"));
    }
}
