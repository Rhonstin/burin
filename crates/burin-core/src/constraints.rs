//! Drive/image compatibility checks, ported from Etcher's `drive-constraints.ts`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::drive::Drive;
use crate::source::{SourceInfo, SourceKind};

/// Drives above this size get a "large drive" warning (128 GB).
pub const LARGE_DRIVE_SIZE: u64 = 128_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    /// Read-only (write-protected) drive. Error.
    Locked,
    /// Drive smaller than the image. Error.
    TooSmall,
    /// The image file lives on this drive. Error.
    ContainsImage,
    /// Drive runs the OS or is internal. Warning.
    System,
    /// Unusually big drive, likely not a flash card. Warning.
    Large,
}

impl Status {
    pub fn is_error(self) -> bool {
        matches!(self, Status::Locked | Status::TooSmall | Status::ContainsImage)
    }
}

pub fn is_drive_large_enough(drive: &Drive, image: &SourceInfo) -> bool {
    let size = drive.size.unwrap_or(0);
    if image.is_size_estimated {
        // The final size is only a guess: reject only drives smaller than the
        // compressed file, which the image can never be smaller than.
        return size >= image.compressed_size.unwrap_or(0);
    }
    size >= image.size.unwrap_or(0)
}

/// Whether the image file is stored on one of the drive's volumes.
pub fn is_source_drive(drive: &Drive, image_path: &Path) -> bool {
    let image = image_path.canonicalize().unwrap_or_else(|_| image_path.to_path_buf());
    if image.to_str().is_some_and(|p| p == drive.device || p == drive.raw) {
        return true;
    }
    drive.mountpoints.iter().any(|m| image.starts_with(&m.path))
}

/// Mirrors `getDriveImageCompatibilityStatuses`: mind the order.
pub fn statuses(drive: &Drive, image: Option<&SourceInfo>) -> Vec<Status> {
    let mut list = Vec::new();
    if drive.is_read_only {
        list.push(Status::Locked);
    }
    if image.is_some_and(|i| drive.size.is_some() && !is_drive_large_enough(drive, i)) {
        list.push(Status::TooSmall);
        return list;
    }
    if drive.is_system {
        list.push(Status::System);
    } else if drive.size.unwrap_or(0) > LARGE_DRIVE_SIZE {
        list.push(Status::Large);
    }
    if image.is_some_and(|i| i.kind == SourceKind::File && is_source_drive(drive, Path::new(&i.path))) {
        list.push(Status::ContainsImage);
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive::Mountpoint;
    use crate::source::Compression;

    fn drive(size: u64) -> Drive {
        Drive {
            device: "/dev/sdz".into(),
            raw: "/dev/sdz".into(),
            description: "Test".into(),
            size: Some(size),
            logical_block_size: 512,
            physical_block_size: 512,
            bus_type: None,
            partition_table_type: None,
            is_read_only: false,
            is_system: false,
            is_removable: true,
            is_usb: true,
            is_card: false,
            is_virtual: false,
            mountpoints: vec![Mountpoint { path: "/media/stick".into(), label: None }],
        }
    }

    fn image(size: u64, compressed: u64, estimated: bool) -> SourceInfo {
        SourceInfo {
            kind: SourceKind::File,
            path: "/media/stick/os.img".into(),
            name: "os.img".into(),
            compressed_size: Some(compressed),
            size: Some(size),
            is_size_estimated: estimated,
            compression: Compression::None,
            entry_name: None,
        }
    }

    #[test]
    fn size_checks() {
        assert!(is_drive_large_enough(&drive(100), &image(100, 100, false)));
        assert!(!is_drive_large_enough(&drive(99), &image(100, 100, false)));
        // Estimated: only the compressed size matters.
        assert!(is_drive_large_enough(&drive(60), &image(100, 50, true)));
        assert!(!is_drive_large_enough(&drive(40), &image(100, 50, true)));
    }

    #[test]
    fn status_order() {
        assert_eq!(statuses(&drive(10), Some(&image(100, 100, false))), vec![Status::TooSmall]);
        assert_eq!(statuses(&drive(200), Some(&image(100, 100, false))), vec![Status::ContainsImage]);
        let mut big = drive(LARGE_DRIVE_SIZE + 1);
        big.mountpoints.clear();
        assert_eq!(statuses(&big, None), vec![Status::Large]);
        big.is_system = true;
        big.is_read_only = true;
        assert_eq!(statuses(&big, None), vec![Status::Locked, Status::System]);
    }
}
