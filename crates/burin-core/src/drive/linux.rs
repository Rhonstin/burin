use std::process::Command;

use serde_json::Value;

use super::{CRITICAL_MOUNTPOINTS, Drive, ListOptions, Mountpoint};
use crate::{Error, Result};

const COLUMNS: &str =
    "NAME,TYPE,SIZE,RO,RM,HOTPLUG,TRAN,VENDOR,MODEL,LABEL,LOG-SEC,PHY-SEC,PTTYPE,SUBSYSTEMS";

pub(super) fn list(options: ListOptions) -> Result<Vec<Drive>> {
    // util-linux < 2.37 has no MOUNTPOINTS column; fall back to MOUNTPOINT.
    let output = run_lsblk("MOUNTPOINTS").or_else(|_| run_lsblk("MOUNTPOINT"))?;
    parse(&output, options)
}

fn run_lsblk(mount_column: &str) -> Result<Vec<u8>> {
    let columns = format!("{COLUMNS},{mount_column}");
    let output = Command::new("lsblk")
        .args(["--json", "--bytes", "--paths", "--output", &columns])
        .output()
        .map_err(|e| Error::Command { command: "lsblk".into(), message: e.to_string() })?;
    if !output.status.success() {
        return Err(Error::Command {
            command: "lsblk".into(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(output.stdout)
}

pub(crate) fn parse(json: &[u8], options: ListOptions) -> Result<Vec<Drive>> {
    let root: Value = serde_json::from_slice(json)
        .map_err(|e| Error::Parse { what: "lsblk output", message: e.to_string() })?;
    let devices = root
        .get("blockdevices")
        .and_then(Value::as_array)
        .ok_or(Error::Parse { what: "lsblk output", message: "missing `blockdevices`".into() })?;

    let mut drives = Vec::new();
    for dev in devices {
        let Some(name) = str_field(dev, "name") else { continue };
        let kind = str_field(dev, "type").unwrap_or_default();
        let is_loop = kind == "loop";
        if !(kind == "disk" || (is_loop && options.include_virtual)) {
            continue;
        }
        if name.starts_with("/dev/zram") || name.starts_with("/dev/ram") {
            continue;
        }
        // Card readers without media report a size of zero.
        let Some(size) = u64_field(dev, "size").filter(|&s| s > 0) else { continue };

        let tran = str_field(dev, "tran");
        let subsystems = str_field(dev, "subsystems").unwrap_or_default();
        let is_usb = tran.as_deref() == Some("usb") || subsystems.split(':').any(|s| s == "usb");
        let is_card = tran.as_deref() == Some("mmc")
            || name.starts_with("/dev/mmcblk")
            || subsystems.split(':').any(|s| s == "mmc");
        let is_removable = bool_field(dev, "rm") || bool_field(dev, "hotplug") || is_usb || is_card;

        let mut all_mounts = Vec::new();
        collect_mountpoints(dev, &mut all_mounts);
        let holds_os = all_mounts.iter().any(|m| CRITICAL_MOUNTPOINTS.contains(&m.path.as_str()));
        let is_system = holds_os || (!is_removable && !is_loop);
        let mountpoints = all_mounts.into_iter().filter(|m| m.path.starts_with('/')).collect();

        let description = describe(dev, &name, is_loop);
        drives.push(Drive {
            device: name.clone(),
            raw: name,
            description,
            size: Some(size),
            logical_block_size: u64_field(dev, "log-sec").unwrap_or(512) as u32,
            physical_block_size: u64_field(dev, "phy-sec").unwrap_or(512) as u32,
            bus_type: tran.map(|t| t.to_uppercase()),
            partition_table_type: str_field(dev, "pttype"),
            is_read_only: bool_field(dev, "ro"),
            is_system,
            is_removable,
            is_usb,
            is_card,
            is_virtual: is_loop,
            mountpoints,
        });
    }
    Ok(drives)
}

fn describe(dev: &Value, name: &str, is_loop: bool) -> String {
    let parts: Vec<String> = ["vendor", "model"]
        .iter()
        .filter_map(|k| str_field(dev, k))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if !parts.is_empty() {
        parts.join(" ")
    } else if is_loop {
        "Loop device".to_owned()
    } else {
        name.trim_start_matches("/dev/").to_owned()
    }
}

fn collect_mountpoints(dev: &Value, out: &mut Vec<Mountpoint>) {
    let label = str_field(dev, "label");
    let mut push = |path: &str| {
        if !out.iter().any(|m| m.path == path) {
            out.push(Mountpoint { path: path.to_owned(), label: label.clone() });
        }
    };
    match dev.get("mountpoints") {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).for_each(&mut push),
        _ => {
            if let Some(path) = dev.get("mountpoint").and_then(Value::as_str) {
                push(path);
            }
        }
    }
    if let Some(children) = dev.get("children").and_then(Value::as_array) {
        for child in children {
            collect_mountpoints(child, out);
        }
    }
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// lsblk emits booleans as `true`/`false` in new versions and `"0"`/`"1"` in old ones.
fn bool_field(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "1",
        Some(Value::Number(n)) => n.as_u64() == Some(1),
        _ => false,
    }
}

fn u64_field(v: &Value, key: &str) -> Option<u64> {
    match v.get(key)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"blockdevices":[
      {"name":"/dev/zram0","type":"disk","size":8589934592,"ro":false,"rm":false,"hotplug":false,"tran":null,"mountpoints":["[SWAP]"]},
      {"name":"/dev/nvme0n1","type":"disk","size":512110190592,"ro":false,"rm":false,"hotplug":false,"tran":"nvme",
       "model":"SAMSUNG MZVL8512HELU","log-sec":512,"phy-sec":512,"subsystems":"block:nvme:pci","mountpoints":[null],
       "children":[{"name":"/dev/nvme0n1p1","type":"part","mountpoints":["/boot/efi"]},
                   {"name":"/dev/nvme0n1p3","type":"part","mountpoints":["/home","/"]}]},
      {"name":"/dev/sdb","type":"disk","size":"31004295168","ro":"0","rm":"1","hotplug":"1","tran":"usb",
       "vendor":"SanDisk ","model":"Ultra","log-sec":512,"phy-sec":512,"pttype":"dos","subsystems":"block:scsi:usb:pci",
       "children":[{"name":"/dev/sdb1","type":"part","label":"BOOT","mountpoint":"/run/media/u/BOOT"}]},
      {"name":"/dev/sdc","type":"disk","size":0,"rm":true,"tran":"usb"},
      {"name":"/dev/loop0","type":"loop","size":1048576,"ro":false,"rm":false}
    ]}"#;

    #[test]
    fn parses_lsblk() {
        let drives = parse(SAMPLE.as_bytes(), ListOptions::default()).unwrap();
        assert_eq!(drives.len(), 2);

        let nvme = &drives[0];
        assert!(nvme.is_system && !nvme.is_removable);
        assert_eq!(nvme.mountpoints.len(), 3);

        let usb = &drives[1];
        assert_eq!(usb.device, "/dev/sdb");
        assert_eq!(usb.description, "SanDisk Ultra");
        assert_eq!(usb.size, Some(31_004_295_168));
        assert!(usb.is_usb && usb.is_removable && !usb.is_system && !usb.is_read_only);
        assert_eq!(usb.mountpoints[0].label.as_deref(), Some("BOOT"));
    }

    #[test]
    fn includes_loop_when_asked() {
        let drives = parse(SAMPLE.as_bytes(), ListOptions { include_virtual: true }).unwrap();
        let lo = drives.iter().find(|d| d.device == "/dev/loop0").unwrap();
        assert!(lo.is_virtual && !lo.is_system);
    }
}
