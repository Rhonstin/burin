//! Drive enumeration, the Rust counterpart of the `drivelist` native module.

use serde::{Deserialize, Serialize};

use crate::Result;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mountpoint {
    pub path: String,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Drive {
    /// Identifier shown to the user and passed to the writer, e.g. `/dev/sdb`,
    /// `/dev/disk4` or `\\.\PhysicalDrive2`.
    pub device: String,
    /// Path actually opened for I/O (`/dev/rdisk4` on macOS, same as `device` elsewhere).
    pub raw: String,
    pub description: String,
    pub size: Option<u64>,
    pub logical_block_size: u32,
    pub physical_block_size: u32,
    pub bus_type: Option<String>,
    pub partition_table_type: Option<String>,
    pub is_read_only: bool,
    pub is_system: bool,
    pub is_removable: bool,
    pub is_usb: bool,
    pub is_card: bool,
    pub is_virtual: bool,
    pub mountpoints: Vec<Mountpoint>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ListOptions {
    /// Include loop devices and similar virtual disks. Useful for testing.
    pub include_virtual: bool,
}

/// Lists whole disks that could be flashed. System drives are included
/// (flagged with `is_system`); the UI hides or warns about them.
pub fn list(options: ListOptions) -> Result<Vec<Drive>> {
    #[cfg(target_os = "linux")]
    return linux::list(options);
    #[cfg(target_os = "macos")]
    return macos::list(options);
    #[cfg(windows)]
    return windows::list(options);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = options;
        Err(crate::Error::Validation("drive listing is not supported on this platform".into()))
    }
}

/// Finds a drive by its `device` (or `raw`) path.
pub fn find(device: &str, options: ListOptions) -> Result<Option<Drive>> {
    Ok(list(options)?
        .into_iter()
        .find(|d| d.device == device || d.raw == device))
}

/// Mountpoints that mark a drive as the one running the OS.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const CRITICAL_MOUNTPOINTS: &[&str] = &[
    "/", "/boot", "/boot/efi", "/efi", "/usr", "/var", "/home", "[SWAP]",
];
