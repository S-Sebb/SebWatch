//! PCI GPU model name lookup from `/usr/share/hwdata/pci.ids` or `/usr/share/misc/pci.ids`.
//!
//! Used on Linux for Intel/AMD GPUs (at discovery) and for sleeping NVIDIA GPUs (without waking
//! them via NVML).

use std::fs;
use std::path::Path;

use crate::model::clean_gpu_name;

const PCI_IDS_PATHS: [&str; 2] = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"];

/// Looks up the display-friendly GPU model name for a PCI device sysfs directory (e.g.
/// `/sys/bus/pci/devices/0000:01:00.0` or `/sys/class/drm/card0/device`).
pub fn lookup_sysfs(dev: &Path) -> Option<String> {
    let vendor = read_hex(dev, "vendor")?;
    let device = read_hex(dev, "device")?;
    let subsystem = match (
        read_hex(dev, "subsystem_vendor"),
        read_hex(dev, "subsystem_device"),
    ) {
        (Some(sv), Some(sd)) => Some((sv, sd)),
        _ => None,
    };
    let text = PCI_IDS_PATHS
        .iter()
        .find_map(|p| fs::read_to_string(p).ok())?;
    lookup(&text, vendor, device, subsystem)
}

fn read_hex(dir: &Path, file: &str) -> Option<u16> {
    let text = fs::read_to_string(dir.join(file)).ok()?;
    let hex = text.trim().strip_prefix("0x").unwrap_or(text.trim());
    u16::from_str_radix(hex, 16).ok()
}

/// Looks up `(vendor, device, optional (sub_vendor, sub_device))` in `pci.ids` text and formats a
/// clean display name such as `"Intel Iris Xe Graphics"`, `"AMD Radeon RX 7800 XT"`, or
/// `"NVIDIA GeForce RTX 4060 Max-Q / Mobile"`.
pub fn lookup(
    pci_ids: &str,
    vendor: u16,
    device: u16,
    subsystem: Option<(u16, u16)>,
) -> Option<String> {
    let (device_name, sub_name) = find_raw(pci_ids, vendor, device, subsystem)?;
    let chosen = sub_name
        .as_deref()
        .filter(|s| looks_like_gpu_model(s))
        .map(clean_subsystem_name)
        .unwrap_or_else(|| clean_device_name(&device_name));
    let cleaned = clean_gpu_name(&chosen)?;
    Some(prefix_vendor(vendor, &cleaned))
}

/// Scans `pci.ids` for `(device_name, optional subsystem_name)` under `vendor` / `device`.
fn find_raw(
    pci_ids: &str,
    vendor: u16,
    device: u16,
    subsystem: Option<(u16, u16)>,
) -> Option<(String, Option<String>)> {
    let vendor_hex = format!("{vendor:04x}");
    let device_hex = format!("{device:04x}");
    let sub_hex = subsystem.map(|(sv, sd)| (format!("{sv:04x}"), format!("{sd:04x}")));

    let mut in_vendor = false;
    let mut in_device = false;
    let mut device_name: Option<String> = None;
    let mut sub_name: Option<String> = None;

    for line in pci_ids.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Device classes section starts with "C " at the bottom of pci.ids.
        if line.starts_with("C ") {
            break;
        }
        if let Some(rest) = line.strip_prefix("\t\t") {
            if in_device
                && let Some((ref sv, ref sd)) = sub_hex
                && let Some((ids, name)) = split_sub_entry(rest)
                && ids.0.eq_ignore_ascii_case(sv)
                && ids.1.eq_ignore_ascii_case(sd)
            {
                sub_name = Some(name.to_string());
                break;
            }
        } else if let Some(rest) = line.strip_prefix('\t') {
            if !in_vendor {
                continue;
            }
            if in_device {
                // Moved past our device's subsystem lines.
                break;
            }
            if let Some((id, name)) = split_id_entry(rest)
                && id.eq_ignore_ascii_case(&device_hex)
            {
                device_name = Some(name.to_string());
                if sub_hex.is_none() {
                    break;
                }
                in_device = true;
            }
        } else {
            if in_vendor {
                // Moved past our vendor section.
                break;
            }
            if let Some((id, _)) = split_id_entry(line)
                && id.eq_ignore_ascii_case(&vendor_hex)
            {
                in_vendor = true;
            }
        }
    }

    Some((device_name?, sub_name))
}

fn split_id_entry(line: &str) -> Option<(&str, &str)> {
    let idx = line.find(|c: char| c.is_ascii_whitespace())?;
    let id = &line[..idx];
    let name = line[idx..].trim();
    (!id.is_empty() && !name.is_empty()).then_some((id, name))
}

fn split_sub_entry(line: &str) -> Option<((&str, &str), &str)> {
    let (sv, rest) = split_id_entry(line)?;
    let (sd, name) = split_id_entry(rest)?;
    Some(((sv, sd), name))
}

/// Device lines in `pci.ids` commonly put the codename outside brackets and the marketing name
/// inside (`AD107M [GeForce RTX 4060 Max-Q / Mobile]`, `Raptor Lake-P [Iris Xe Graphics]`,
/// `Navi 32 [Radeon RX 7700 XT / 7800 XT]`). Extract the bracketed marketing name when present.
fn clean_device_name(raw: &str) -> String {
    if let (Some(start), Some(end)) = (raw.find('['), raw.rfind(']'))
        && start < end
    {
        let inner = raw[start + 1..end].trim();
        if !inner.is_empty() {
            return inner.to_string();
        }
    }
    raw.trim().to_string()
}

/// Subsystem lines often put the GPU model before an AIB partner tag in brackets (e.g.
/// `Radeon RX 7800 XT [Nitro+]`). Keep the model name rather than reducing to the partner tag.
fn clean_subsystem_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']'))
        && start > 0
        && end == trimmed.len() - 1
    {
        let before = trimmed[..start].trim();
        if looks_like_gpu_model(before) {
            return before.to_string();
        }
    }
    trimmed.to_string()
}

/// Subsystem entries in `pci.ids` frequently name the laptop/motherboard (e.g. `Precision 3580`)
/// rather than the GPU. Only prefer a subsystem entry when it names a GPU model.
fn looks_like_gpu_model(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "radeon", "geforce", "rtx", "gtx", "quadro", "tesla", "firepro", "rx ", "arc ", "iris",
        "uhd", "graphics",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn vendor_prefix(vendor: u16) -> Option<&'static str> {
    match vendor {
        0x10de => Some("NVIDIA"),
        0x8086 => Some("Intel"),
        0x1002 | 0x1022 => Some("AMD"),
        _ => None,
    }
}

fn prefix_vendor(vendor: u16, name: &str) -> String {
    let Some(prefix) = vendor_prefix(vendor) else {
        return name.to_string();
    };
    let lower = name.to_ascii_lowercase();
    let p_lower = prefix.to_ascii_lowercase();
    if lower == p_lower || lower.starts_with(&format!("{p_lower} ")) {
        name.to_string()
    } else {
        format!("{prefix} {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PCI_IDS: &str = "\
# Vendors, devices and subsystems
1002  Advanced Micro Devices, Inc. [AMD/ATI]
\t744c  Navi 31 [Radeon RX 7900 XT/7900 XTX/7900 GRE/7900M]
\t\t1849 5304  Radeon RX 7900 XTX
\t747e  Navi 32 [Radeon RX 7700 XT / 7800 XT]
\t\t1462 7e26  Radeon RX 7800 XT [Nitro+]
10de  NVIDIA Corporation
\t2684  AD102 [GeForce RTX 4090]
\t28a0  AD107M [GeForce RTX 4060 Max-Q / Mobile]
8086  Intel Corporation
\t6420  Lunar Lake [Intel Graphics]
\t64a0  Lunar Lake [Intel Arc Graphics 130V / 140V]
\ta781  Raptor Lake-S UHD Graphics
\ta7a0  Raptor Lake-P [Iris Xe Graphics]
\t\t1028 0c06  Precision 3580
C 03  Display controller
";

    #[test]
    fn extracts_bracketed_marketing_names_and_prefixes_vendor() {
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x10de, 0x2684, None).as_deref(),
            Some("NVIDIA GeForce RTX 4090")
        );
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x10de, 0x28a0, None).as_deref(),
            Some("NVIDIA GeForce RTX 4060 Max-Q / Mobile")
        );
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x8086, 0xa7a0, None).as_deref(),
            Some("Intel Iris Xe Graphics")
        );
        // No double vendor prefix when bracketed name already starts with "Intel ".
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x8086, 0x64a0, None).as_deref(),
            Some("Intel Arc Graphics 130V / 140V")
        );
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x8086, 0x6420, None).as_deref(),
            Some("Intel Graphics")
        );
        // Device without brackets keeps its full name with vendor prefix.
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x8086, 0xa781, None).as_deref(),
            Some("Intel Raptor Lake-S UHD Graphics")
        );
    }

    #[test]
    fn uses_gpu_subsystem_names_and_ignores_laptop_model_subsystems() {
        // AMD shared device ID refined by subsystem GPU name.
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x1002, 0x744c, Some((0x1849, 0x5304))).as_deref(),
            Some("AMD Radeon RX 7900 XTX")
        );
        // Strips AIB partner bracket tag on subsystem line.
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x1002, 0x747e, Some((0x1462, 0x7e26))).as_deref(),
            Some("AMD Radeon RX 7800 XT")
        );
        // Dell Precision 3580 is a laptop model, not a GPU name -> keep Intel Iris Xe Graphics.
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x8086, 0xa7a0, Some((0x1028, 0x0c06))).as_deref(),
            Some("Intel Iris Xe Graphics")
        );
        // Unknown subsystem falls back to device line.
        assert_eq!(
            lookup(SAMPLE_PCI_IDS, 0x1002, 0x747e, Some((0x9999, 0x1111))).as_deref(),
            Some("AMD Radeon RX 7700 XT / 7800 XT")
        );
    }

    #[test]
    fn returns_none_for_unknown_vendor_or_device() {
        assert_eq!(lookup(SAMPLE_PCI_IDS, 0x10de, 0xffff, None), None);
        assert_eq!(lookup(SAMPLE_PCI_IDS, 0xdead, 0xbeef, None), None);
    }
}
