use std::process::Command;

use plist::{Dictionary, Value};

use super::{Drive, ListOptions, Mountpoint};
use crate::{Error, Result};

pub(super) fn list(options: ListOptions) -> Result<Vec<Drive>> {
    let listing = diskutil(&["list", "-plist", "physical"])?;
    let system_disks = system_whole_disks();

    let mut drives = Vec::new();
    let disks = listing
        .get("AllDisksAndPartitions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for disk in disks.iter().filter_map(Value::as_dictionary) {
        let Some(id) = string(disk, "DeviceIdentifier") else { continue };
        let Ok(info) = diskutil(&["info", "-plist", &id]) else { continue };
        if let Some(drive) = to_drive(&id, disk, &info, &system_disks, options) {
            drives.push(drive);
        }
    }
    Ok(drives)
}

fn to_drive(
    id: &str,
    listing: &Dictionary,
    info: &Dictionary,
    system_disks: &[String],
    options: ListOptions,
) -> Option<Drive> {
    let is_virtual = string(info, "VirtualOrPhysical").as_deref() == Some("Virtual");
    if is_virtual && !options.include_virtual {
        return None;
    }
    let size = uint(info, "Size").or_else(|| uint(info, "TotalSize")).filter(|&s| s > 0)?;
    let bus = string(info, "BusProtocol");
    let is_usb = bus.as_deref() == Some("USB");
    let is_card = bus.as_deref() == Some("Secure Digital");
    let internal = boolean(info, "Internal");
    let is_removable = boolean(info, "RemovableMedia")
        || boolean(info, "Removable")
        || boolean(info, "Ejectable")
        || is_usb
        || is_card;
    let is_system = system_disks.iter().any(|d| d == id) || (internal && !is_removable && !is_virtual);

    let mut mountpoints = Vec::new();
    let mut push = |d: &Dictionary| {
        if let Some(path) = string(d, "MountPoint").filter(|p| !p.is_empty()) {
            mountpoints.push(Mountpoint { path, label: string(d, "VolumeName") });
        }
    };
    push(listing);
    for part in listing
        .get("Partitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_dictionary)
    {
        push(part);
    }

    let block = uint(info, "DeviceBlockSize").unwrap_or(512) as u32;
    Some(Drive {
        device: format!("/dev/{id}"),
        raw: format!("/dev/r{id}"),
        description: string(info, "MediaName")
            .or_else(|| string(info, "IORegistryEntryName"))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.to_owned()),
        size: Some(size),
        logical_block_size: block,
        physical_block_size: block,
        bus_type: bus,
        partition_table_type: string(info, "Content"),
        is_read_only: !boolean(info, "WritableMedia"),
        is_system,
        is_removable,
        is_usb,
        is_card,
        is_virtual,
        mountpoints,
    })
}

/// Whole disks backing the root volume (APFS physical stores included).
fn system_whole_disks() -> Vec<String> {
    let Ok(info) = diskutil(&["info", "-plist", "/"]) else { return Vec::new() };
    let mut disks = Vec::new();
    if let Some(parent) = string(&info, "ParentWholeDisk") {
        disks.push(parent);
    }
    for store in info
        .get("APFSPhysicalStores")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_dictionary)
    {
        if let Some(part) = string(store, "APFSPhysicalStore") {
            disks.push(whole_disk(&part));
        }
    }
    disks
}

/// `disk0s2` -> `disk0`.
fn whole_disk(id: &str) -> String {
    match id[4..].find('s') {
        Some(i) if id.starts_with("disk") => id[..4 + i].to_owned(),
        _ => id.to_owned(),
    }
}

fn diskutil(args: &[&str]) -> Result<Dictionary> {
    let output = Command::new("/usr/sbin/diskutil")
        .args(args)
        .output()
        .map_err(|e| Error::Command { command: "diskutil".into(), message: e.to_string() })?;
    if !output.status.success() {
        return Err(Error::Command {
            command: format!("diskutil {}", args.join(" ")),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    let value: Value = plist::from_bytes(&output.stdout)
        .map_err(|e| Error::Parse { what: "diskutil output", message: e.to_string() })?;
    value
        .into_dictionary()
        .ok_or(Error::Parse { what: "diskutil output", message: "not a dictionary".into() })
}

fn string(d: &Dictionary, key: &str) -> Option<String> {
    d.get(key).and_then(Value::as_string).map(str::to_owned)
}

fn uint(d: &Dictionary, key: &str) -> Option<u64> {
    d.get(key).and_then(Value::as_unsigned_integer)
}

fn boolean(d: &Dictionary, key: &str) -> bool {
    d.get(key).and_then(Value::as_boolean).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn whole_disk_strips_partition() {
        assert_eq!(super::whole_disk("disk0s2"), "disk0");
        assert_eq!(super::whole_disk("disk12"), "disk12");
    }
}
