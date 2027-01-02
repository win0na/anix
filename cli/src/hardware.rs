use std::fs;
use std::path::Path;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub firmware_mode: String,
    pub secure_boot: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CpuInfo {
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub logical_cpus: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct MemoryInfo {
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DmiInfo {
    pub sys_vendor: Option<String>,
    pub product_name: Option<String>,
    pub product_version: Option<String>,
    pub board_vendor: Option<String>,
    pub board_name: Option<String>,
    pub bios_vendor: Option<String>,
    pub bios_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct T2Detection {
    pub detected: bool,
    pub indicators: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PciDevice {
    pub slot: String,
    pub vendor_id: Option<String>,
    pub vendor_name: Option<String>,
    pub device_id: Option<String>,
    pub class: Option<String>,
    pub class_name: Option<String>,
    pub driver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiskInfo {
    pub name: String,
    pub path: String,
    pub size_bytes: Option<u64>,
    pub model: Option<String>,
    pub rotational: Option<bool>,
    pub removable: Option<bool>,
    pub by_id: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HardwareReport {
    pub platform: PlatformInfo,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub dmi: DmiInfo,
    pub t2: T2Detection,
    pub pci_devices: Vec<PciDevice>,
    pub gpus: Vec<PciDevice>,
    pub multimedia: Vec<PciDevice>,
    pub render_nodes: Vec<String>,
    pub disks: Vec<DiskInfo>,
}

pub fn ensure_supported(os: &str, arch: &str) -> Result<()> {
    if os != "linux" || arch != "x86_64" {
        bail!("hardware detect supports x86_64 Linux only (detected {arch}/{os})");
    }
    Ok(())
}

pub fn detect(json: bool) -> Result<()> {
    ensure_supported(std::env::consts::OS, std::env::consts::ARCH)?;
    let report = collect_from(Path::new("/"));
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", format_human(&report));
    }
    Ok(())
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn read_bool_file(path: &Path) -> Option<bool> {
    match read_trimmed(path)?.as_str() {
        "0" | "false" | "no" => Some(false),
        "1" | "true" | "yes" => Some(true),
        _ => None,
    }
}

fn cpu_info(root: &Path) -> CpuInfo {
    let mut info = CpuInfo::default();
    if let Ok(text) = fs::read_to_string(root.join("proc/cpuinfo")) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key == "processor" && !value.is_empty() {
                info.logical_cpus += 1;
            } else if key == "vendor_id" && info.vendor.is_none() && !value.is_empty() {
                info.vendor = Some(value.to_string());
            } else if key == "model name" && info.model.is_none() && !value.is_empty() {
                info.model = Some(value.to_string());
            }
        }
    }
    info
}

fn memory_info(root: &Path) -> MemoryInfo {
    let mut info = MemoryInfo::default();
    if let Ok(text) = fs::read_to_string(root.join("proc/meminfo")) {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let mut parts = rest.split_whitespace();
                if let Some(number) = parts.next().and_then(|value| value.parse::<u64>().ok()) {
                    let unit = parts.next().unwrap_or("kB");
                    let factor = match unit {
                        "kB" => 1024,
                        "mB" | "MB" => 1024 * 1024,
                        "gB" | "GB" => 1024 * 1024 * 1024,
                        _ => 1024,
                    };
                    info.total_bytes = Some(number.saturating_mul(factor));
                }
                break;
            }
        }
    }
    info
}

fn dmi_info(root: &Path) -> DmiInfo {
    let dir = root.join("sys/class/dmi/id");
    DmiInfo {
        sys_vendor: read_trimmed(&dir.join("sys_vendor")),
        product_name: read_trimmed(&dir.join("product_name")),
        product_version: read_trimmed(&dir.join("product_version")),
        board_vendor: read_trimmed(&dir.join("board_vendor")),
        board_name: read_trimmed(&dir.join("board_name")),
        bios_vendor: read_trimmed(&dir.join("bios_vendor")),
        bios_version: read_trimmed(&dir.join("bios_version")),
    }
}

fn pci_vendor_name(vendor_id: Option<&str>) -> Option<String> {
    let id = vendor_id?;
    let name = match id {
        "0x8086" => "Intel",
        "0x10de" => "NVIDIA",
        "0x1002" => "AMD/ATI",
        "0x106b" => "Apple",
        "0x14e4" => "Broadcom",
        "0x1b21" => "ASMedia",
        "0x1c5c" => "SK hynix",
        "0x144d" => "Samsung",
        "0x1179" => "Toshiba",
        "0x1d97" => "Shenzhen Longsys",
        "0x1e0f" => "KIOXIA",
        "0x1f40" => "Netac",
        "0x1987" => "Phison",
        "0x1022" => "AMD",
        _ => return None,
    };
    Some(name.to_string())
}

fn pci_class_name(class: Option<&str>) -> Option<String> {
    let class = class?;
    if class.starts_with("0x03") {
        if class.starts_with("0x0300") {
            Some("VGA compatible controller".to_string())
        } else {
            Some("Display controller".to_string())
        }
    } else if class.starts_with("0x04") {
        if class.starts_with("0x0403") {
            Some("Audio device".to_string())
        } else {
            Some("Multimedia controller".to_string())
        }
    } else {
        None
    }
}

fn pci_devices(root: &Path) -> Vec<PciDevice> {
    let mut devices = Vec::new();
    let dir = root.join("sys/bus/pci/devices");
    let Ok(entries) = fs::read_dir(&dir) else {
        return devices;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let slot = entry.file_name().to_string_lossy().into_owned();
        let vendor_id = read_trimmed(&path.join("vendor")).map(|value| value.to_ascii_lowercase());
        let device_id = read_trimmed(&path.join("device")).map(|value| value.to_ascii_lowercase());
        let class = read_trimmed(&path.join("class")).map(|value| value.to_ascii_lowercase());
        let driver = fs::read_link(path.join("driver")).ok().and_then(|target| {
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        devices.push(PciDevice {
            slot,
            vendor_name: pci_vendor_name(vendor_id.as_deref()),
            vendor_id,
            device_id,
            class_name: pci_class_name(class.as_deref()),
            class,
            driver,
        });
    }
    devices.sort_by(|left, right| left.slot.cmp(&right.slot));
    devices
}

fn is_t2_mac_model(product_name: &str) -> bool {
    let name = product_name.trim();
    const KNOWN: [&str; 16] = [
        "MacBookAir8,1",
        "MacBookAir9,1",
        "MacBookPro15,1",
        "MacBookPro15,2",
        "MacBookPro15,3",
        "MacBookPro15,4",
        "MacBookPro16,1",
        "MacBookPro16,2",
        "MacBookPro16,3",
        "MacBookPro16,4",
        "Macmini8,1",
        "iMac19,1",
        "iMac19,2",
        "iMac20,1",
        "iMac20,2",
        "iMacPro1,1",
    ];
    KNOWN.iter().any(|model| name == *model) || name == "MacPro7,1"
}

fn t2_detection(root: &Path, dmi: &DmiInfo, pci: &[PciDevice]) -> T2Detection {
    let mut indicators = Vec::new();
    let vendor = dmi
        .sys_vendor
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let apple_vendor = vendor.contains("apple");
    if apple_vendor {
        indicators.push("DMI sys_vendor reports Apple".to_string());
    }
    let product = dmi.product_name.as_deref().unwrap_or_default();
    if !product.is_empty()
        && (product.contains("MacBook")
            || product.contains("Macmini")
            || product.contains("iMac")
            || product.contains("MacPro"))
    {
        indicators.push(format!("DMI product_name looks like a Mac ({product})"));
    }
    let known_t2_model = is_t2_mac_model(product);
    if known_t2_model {
        indicators.push(format!(
            "DMI product_name is a known T2 Mac model ({product})"
        ));
    }
    let apple_pci = pci
        .iter()
        .any(|device| device.vendor_id.as_deref() == Some("0x106b"));
    if apple_pci {
        indicators.push("PCI device with Apple vendor 0x106b".to_string());
    }
    let mut driver_indicator = false;
    for relative in [
        "sys/bus/platform/drivers/apple-bce",
        "sys/bus/pci/drivers/apple-bce",
        "sys/module/apple_bce",
        "sys/module/apple_t2",
        "sys/bus/platform/drivers/apple-smc",
    ] {
        if root.join(relative).exists() {
            driver_indicator = true;
            indicators.push(format!("apple-t2 indicator present: /{relative}"));
        }
    }
    let detected = driver_indicator || known_t2_model;
    T2Detection {
        detected,
        indicators,
    }
}

fn render_nodes(root: &Path) -> Vec<String> {
    let mut nodes = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("sys/class/drm")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("renderD") {
                nodes.push(format!("/dev/dri/{name}"));
            }
        }
    }
    nodes.sort();
    nodes
}

fn firmware_secure_boot(root: &Path) -> Option<bool> {
    let dir = root.join("sys/firmware/efi/efivars");
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("SecureBoot-") {
            let bytes = fs::read(entry.path()).ok()?;
            return bytes.get(4).map(|value| *value == 1);
        }
    }
    None
}

fn collect_disks(root: &Path) -> Vec<DiskInfo> {
    let mut by_id_map: Vec<(String, String)> = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("dev/disk/by-id")) {
        for entry in entries.flatten() {
            let link_name = entry.file_name().to_string_lossy().into_owned();
            if let Ok(target) = fs::read_link(entry.path()) {
                if let Some(target_name) = target.file_name() {
                    by_id_map.push((target_name.to_string_lossy().into_owned(), link_name));
                }
            }
        }
    }
    let mut disks = Vec::new();
    if let Ok(entries) = fs::read_dir(root.join("sys/block")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if ["loop", "ram", "zram", "dm-", "md"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                continue;
            }
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if !path.join("device").exists()
                && !["sd", "vd", "nvme", "mmcblk", "xvd"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            {
                continue;
            }
            let size_bytes = read_trimmed(&path.join("size"))
                .and_then(|value| value.parse::<u64>().ok())
                .map(|sectors| sectors.saturating_mul(512));
            let model = read_trimmed(&path.join("device/model"))
                .or_else(|| read_trimmed(&path.join("device/name")));
            let rotational = read_bool_file(&path.join("queue/rotational"));
            let removable = read_bool_file(&path.join("removable"));
            let mut by_id: Vec<String> = by_id_map
                .iter()
                .filter(|(target, _)| target == &name)
                .map(|(_, link)| link.clone())
                .collect();
            by_id.sort();
            disks.push(DiskInfo {
                path: format!("/dev/{name}"),
                name,
                size_bytes,
                model,
                rotational,
                removable,
                by_id,
            });
        }
    }
    disks.sort_by(|left, right| left.name.cmp(&right.name));
    disks
}

pub fn collect_from(root: &Path) -> HardwareReport {
    let cpu = cpu_info(root);
    let dmi = dmi_info(root);
    let pci = pci_devices(root);
    let gpus = pci
        .iter()
        .filter(|device| {
            device
                .class
                .as_deref()
                .map(|class| class.starts_with("0x03"))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let multimedia = pci
        .iter()
        .filter(|device| {
            device
                .class
                .as_deref()
                .map(|class| class.starts_with("0x04"))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let firmware_mode = if root.join("sys/firmware/efi").exists() {
        "uefi"
    } else {
        "bios"
    };
    HardwareReport {
        platform: PlatformInfo {
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            firmware_mode: firmware_mode.to_string(),
            secure_boot: if firmware_mode == "uefi" {
                firmware_secure_boot(root)
            } else {
                None
            },
        },
        memory: memory_info(root),
        t2: t2_detection(root, &dmi, &pci),
        dmi,
        cpu,
        pci_devices: pci,
        gpus,
        multimedia,
        render_nodes: render_nodes(root),
        disks: collect_disks(root),
    }
}

pub fn format_human(report: &HardwareReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "platform: {}/{}, firmware: {}",
        report.platform.arch, report.platform.os, report.platform.firmware_mode
    ));
    match report.platform.secure_boot {
        Some(true) => out.push_str(" (secure boot enabled)"),
        Some(false) => out.push_str(" (secure boot disabled)"),
        None => {}
    }
    out.push('\n');

    let cpu_vendor = report.cpu.vendor.as_deref().unwrap_or("unknown");
    let cpu_model = report.cpu.model.as_deref().unwrap_or("unknown");
    out.push_str(&format!(
        "cpu: {cpu_vendor} {cpu_model} ({} logical cpus)\n",
        report.cpu.logical_cpus
    ));

    if let Some(bytes) = report.memory.total_bytes {
        out.push_str(&format!(
            "memory: {:.1} GiB ({} bytes)\n",
            bytes as f64 / (1024.0 * 1024.0 * 1024.0),
            bytes
        ));
    } else {
        out.push_str("memory: unknown\n");
    }

    out.push_str(&format!(
        "dmi: vendor={} product={} version={} bios={} {} board={} {}\n",
        report.dmi.sys_vendor.as_deref().unwrap_or("unknown"),
        report.dmi.product_name.as_deref().unwrap_or("unknown"),
        report.dmi.product_version.as_deref().unwrap_or("unknown"),
        report.dmi.bios_vendor.as_deref().unwrap_or("unknown"),
        report.dmi.bios_version.as_deref().unwrap_or("unknown"),
        report.dmi.board_vendor.as_deref().unwrap_or("unknown"),
        report.dmi.board_name.as_deref().unwrap_or("unknown")
    ));

    out.push_str(&format!(
        "t2: {}",
        if report.t2.detected {
            "detected"
        } else {
            "not detected"
        }
    ));
    if !report.t2.indicators.is_empty() {
        out.push_str(&format!(" ({})", report.t2.indicators.join("; ")));
    }
    out.push('\n');

    if report.gpus.is_empty() {
        out.push_str("gpus: none discovered via /sys/bus/pci\n");
    } else {
        for gpu in &report.gpus {
            out.push_str(&format!(
                "gpu: {} vendor={} device={} driver={} class={}\n",
                gpu.slot,
                gpu.vendor_name
                    .as_deref()
                    .or(gpu.vendor_id.as_deref())
                    .unwrap_or("unknown"),
                gpu.device_id.as_deref().unwrap_or("unknown"),
                gpu.driver.as_deref().unwrap_or("unknown"),
                gpu.class_name
                    .as_deref()
                    .or(gpu.class.as_deref())
                    .unwrap_or("unknown")
            ));
        }
    }
    if !report.multimedia.is_empty() {
        for device in &report.multimedia {
            out.push_str(&format!(
                "multimedia: {} vendor={} device={} driver={} class={}\n",
                device.slot,
                device
                    .vendor_name
                    .as_deref()
                    .or(device.vendor_id.as_deref())
                    .unwrap_or("unknown"),
                device.device_id.as_deref().unwrap_or("unknown"),
                device.driver.as_deref().unwrap_or("unknown"),
                device
                    .class_name
                    .as_deref()
                    .or(device.class.as_deref())
                    .unwrap_or("unknown")
            ));
        }
    }
    out.push_str(&format!(
        "render nodes: {}\n",
        if report.render_nodes.is_empty() {
            "none".to_string()
        } else {
            report.render_nodes.join(", ")
        }
    ));
    if report.disks.is_empty() {
        out.push_str("disks: none discovered via /sys/block\n");
    } else {
        for disk in &report.disks {
            let size = disk
                .size_bytes
                .map(|bytes| format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)))
                .unwrap_or_else(|| "unknown size".to_string());
            out.push_str(&format!(
                "disk: {} ({}) model={} by-id={}\n",
                disk.path,
                size,
                disk.model.as_deref().unwrap_or("unknown"),
                if disk.by_id.is_empty() {
                    "none".to_string()
                } else {
                    disk.by_id.join(",")
                }
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;
    use std::fs;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn support_gate_rejects_non_linux_and_non_x86_64() {
        assert!(ensure_supported("linux", "x86_64").is_ok());
        for (os, arch) in [
            ("macos", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
        ] {
            let err = ensure_supported(os, arch).unwrap_err();
            assert!(format!("{err:#}").contains("supports x86_64 Linux only"));
        }
    }

    #[test]
    fn fixture_hardware_detection() {
        let root =
            std::env::temp_dir().join(format!("anix-hardware-test-{}", util::unique_suffix()));
        write(
            &root,
            "proc/cpuinfo",
            "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R) Core(TM) i7\n\nprocessor\t: 1\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R) Core(TM) i7\n",
        );
        write(
            &root,
            "proc/meminfo",
            "MemTotal:       16384000 kB\nMemFree: 100 kB\n",
        );
        write(&root, "sys/class/dmi/id/sys_vendor", "Apple Inc.\n");
        write(&root, "sys/class/dmi/id/product_name", "MacBookPro16,1\n");
        write(&root, "sys/class/dmi/id/product_version", "1.0\n");
        write(&root, "sys/class/dmi/id/board_vendor", "Apple Inc.\n");
        write(
            &root,
            "sys/class/dmi/id/board_name",
            "Mac-E1008331FDC96864\n",
        );
        write(&root, "sys/class/dmi/id/bios_vendor", "Apple Inc.\n");
        write(&root, "sys/class/dmi/id/bios_version", "1720.100.1.0.0\n");
        write(
            &root,
            "sys/firmware/efi/efivars/SecureBoot-1234",
            "\u{07}\u{00}\u{00}\u{00}\u{01}",
        );
        write(&root, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x106b\n");
        write(&root, "sys/bus/pci/devices/0000:01:00.0/device", "0x1801\n");
        write(
            &root,
            "sys/bus/pci/devices/0000:01:00.0/class",
            "0x038000\n",
        );
        write(&root, "sys/bus/pci/devices/0000:00:1f.3/vendor", "0x8086\n");
        write(&root, "sys/bus/pci/devices/0000:00:1f.3/device", "0x5678\n");
        write(
            &root,
            "sys/bus/pci/devices/0000:00:1f.3/class",
            "0x040380\n",
        );
        fs::create_dir_all(root.join("sys/bus/pci/devices/0000:01:00.0/driver")).unwrap();
        fs::create_dir_all(root.join("sys/class/drm/card0")).unwrap();
        fs::create_dir_all(root.join("sys/class/drm/renderD128")).unwrap();
        write(&root, "sys/block/nvme0n1/size", "1953525168\n");
        write(
            &root,
            "sys/block/nvme0n1/device/model",
            "APPLE SSD AP0512M\n",
        );
        write(&root, "sys/block/nvme0n1/queue/rotational", "0\n");
        write(&root, "sys/block/nvme0n1/removable", "0\n");
        fs::create_dir_all(root.join("sys/block/loop0")).unwrap();
        fs::create_dir_all(root.join("dev/disk/by-id")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../../nvme0n1", root.join("dev/disk/by-id/nvme-APPLE_SSD"))
            .unwrap();

        let report = collect_from(&root);
        assert_eq!(report.platform.firmware_mode, "uefi");
        assert_eq!(report.platform.secure_boot, Some(true));
        assert_eq!(report.cpu.vendor.as_deref(), Some("GenuineIntel"));
        assert_eq!(report.cpu.model.as_deref(), Some("Intel(R) Core(TM) i7"));
        assert_eq!(report.cpu.logical_cpus, 2);
        assert_eq!(report.memory.total_bytes, Some(16384000 * 1024));
        assert_eq!(report.dmi.sys_vendor.as_deref(), Some("Apple Inc."));
        assert!(report.t2.detected);
        assert!(report
            .t2
            .indicators
            .iter()
            .any(|indicator| indicator.contains("known T2 Mac model")));
        assert_eq!(report.gpus.len(), 1);
        assert_eq!(report.gpus[0].vendor_name.as_deref(), Some("Apple"));
        assert_eq!(report.multimedia.len(), 1);
        assert_eq!(report.multimedia[0].vendor_name.as_deref(), Some("Intel"));
        assert_eq!(report.render_nodes, vec!["/dev/dri/renderD128"]);
        assert_eq!(report.disks.len(), 1);
        let disk = &report.disks[0];
        assert_eq!(disk.name, "nvme0n1");
        assert_eq!(disk.path, "/dev/nvme0n1");
        assert_eq!(disk.size_bytes, Some(1953525168 * 512));
        assert_eq!(disk.model.as_deref(), Some("APPLE SSD AP0512M"));
        assert_eq!(disk.rotational, Some(false));
        assert_eq!(disk.removable, Some(false));
        assert_eq!(disk.by_id, vec!["nvme-APPLE_SSD".to_string()]);

        let human = format_human(&report);
        for needle in [
            "platform: x86_64/linux, firmware: uefi (secure boot enabled)",
            "cpu: GenuineIntel Intel(R) Core(TM) i7 (2 logical cpus)",
            "memory: 15.6 GiB",
            "t2: detected",
            "gpu: 0000:01:00.0",
            "multimedia: 0000:00:1f.3",
            "render nodes: /dev/dri/renderD128",
            "disk: /dev/nvme0n1",
        ] {
            assert!(human.contains(needle), "missing {needle:?} in:\n{human}");
        }
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("\"detected\":true"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_fixture_is_safe() {
        let root =
            std::env::temp_dir().join(format!("anix-hardware-empty-{}", util::unique_suffix()));
        fs::create_dir_all(&root).unwrap();
        let report = collect_from(&root);
        assert_eq!(report.platform.firmware_mode, "bios");
        assert_eq!(report.platform.secure_boot, None);
        assert_eq!(report.cpu.logical_cpus, 0);
        assert_eq!(report.memory.total_bytes, None);
        assert!(!report.t2.detected);
        assert!(report.gpus.is_empty());
        assert!(report.disks.is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
