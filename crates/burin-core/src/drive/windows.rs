use std::os::windows::process::CommandExt;
use std::process::Command;

use serde::Deserialize;

use super::{Drive, ListOptions, Mountpoint};
use crate::{Error, Result};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Storage-module cmdlets expose everything `drivelist` gets from SetupAPI,
/// including the OS's own notion of system/boot disks.
const SCRIPT: &str = r#"
$ErrorActionPreference = 'SilentlyContinue'
$disks = @(Get-Disk | ForEach-Object {
  $d = $_
  $letters = @(Get-Partition -DiskNumber $d.Number | Where-Object { $_.DriveLetter } |
    ForEach-Object { [pscustomobject]@{ Path = ([string]$_.DriveLetter + ':\'); Label = (Get-Volume -Partition $_).FileSystemLabel } })
  [pscustomobject]@{
    Number = $d.Number; FriendlyName = $d.FriendlyName; Size = [uint64]$d.Size
    LogicalSectorSize = $d.LogicalSectorSize; PhysicalSectorSize = $d.PhysicalSectorSize
    BusType = [string]$d.BusType; PartitionStyle = [string]$d.PartitionStyle
    IsReadOnly = [bool]$d.IsReadOnly; IsSystem = [bool]$d.IsSystem; IsBoot = [bool]$d.IsBoot
    Mountpoints = $letters
  }
})
ConvertTo-Json -InputObject $disks -Depth 4 -Compress
"#;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsDisk {
    number: u32,
    friendly_name: Option<String>,
    size: Option<u64>,
    logical_sector_size: Option<u32>,
    physical_sector_size: Option<u32>,
    bus_type: Option<String>,
    partition_style: Option<String>,
    is_read_only: bool,
    is_system: bool,
    is_boot: bool,
    #[serde(default)]
    mountpoints: Vec<PsMount>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsMount {
    path: String,
    label: Option<String>,
}

pub(super) fn list(options: ListOptions) -> Result<Vec<Drive>> {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| Error::Command { command: "powershell".into(), message: e.to_string() })?;
    if !output.status.success() {
        return Err(Error::Command {
            command: "powershell Get-Disk".into(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    parse(&output.stdout, options)
}

pub(crate) fn parse(json: &[u8], options: ListOptions) -> Result<Vec<Drive>> {
    let json = String::from_utf8_lossy(json);
    let json = json.trim_start_matches('\u{feff}').trim();
    if json.is_empty() {
        return Ok(Vec::new());
    }
    let disks: Vec<PsDisk> = serde_json::from_str(json)
        .map_err(|e| Error::Parse { what: "Get-Disk output", message: e.to_string() })?;

    Ok(disks
        .into_iter()
        .filter_map(|d| {
            let size = d.size.filter(|&s| s > 0)?;
            let bus = d.bus_type.unwrap_or_default();
            let is_virtual = matches!(bus.as_str(), "File Backed Virtual" | "Virtual");
            if is_virtual && !options.include_virtual {
                return None;
            }
            let is_usb = bus == "USB";
            let is_card = matches!(bus.as_str(), "SD" | "MMC");
            let is_removable = is_usb || is_card;
            let path = format!(r"\\.\PhysicalDrive{}", d.number);
            Some(Drive {
                device: path.clone(),
                raw: path,
                description: d
                    .friendly_name
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Disk {}", d.number)),
                size: Some(size),
                logical_block_size: d.logical_sector_size.unwrap_or(512),
                physical_block_size: d.physical_sector_size.unwrap_or(512),
                bus_type: Some(bus).filter(|b| !b.is_empty()),
                partition_table_type: d.partition_style,
                is_read_only: d.is_read_only,
                is_system: d.is_system || d.is_boot || (!is_removable && !is_virtual),
                is_removable,
                is_usb,
                is_card,
                is_virtual,
                mountpoints: d
                    .mountpoints
                    .into_iter()
                    .map(|m| Mountpoint { path: m.path, label: m.label.filter(|l| !l.is_empty()) })
                    .collect(),
            })
        })
        .collect())
}
