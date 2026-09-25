//! Helpers shared by the integration tests.
#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use burin_core::drive::Drive;
use burin_core::source::Compression;

pub const ALL_FORMATS: [Compression; 6] = [
    Compression::None,
    Compression::Gzip,
    Compression::Bzip2,
    Compression::Xz,
    Compression::Zstd,
    Compression::Zip,
];

/// Deliberately not a multiple of the sector size or the chunk size.
pub const IMAGE_LEN: usize = 5 * 1024 * 1024 + 1234;
pub const TARGET_LEN: usize = 8 * 1024 * 1024;

pub fn image_bytes() -> Vec<u8> {
    // Compressible but not trivially so.
    let mut state = 0x1234_5678u32;
    (0..IMAGE_LEN)
        .map(|i| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            if i % 4096 < 2048 { 0 } else { state as u8 }
        })
        .collect()
}

pub fn file_drive(path: &Path) -> Drive {
    Drive {
        device: path.display().to_string(),
        raw: path.display().to_string(),
        description: "file".into(),
        size: Some(TARGET_LEN as u64),
        logical_block_size: 4096,
        physical_block_size: 4096,
        bus_type: None,
        partition_table_type: None,
        is_read_only: false,
        is_system: false,
        is_removable: true,
        is_usb: false,
        is_card: false,
        is_virtual: true,
        mountpoints: vec![],
    }
}

pub fn make_target(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, vec![0xAAu8; TARGET_LEN]).unwrap();
    path
}

pub fn write_image(dir: &Path, compression: Compression, data: &[u8]) -> PathBuf {
    let (name, bytes) = match compression {
        Compression::None => ("os.img", data.to_vec()),
        Compression::Gzip => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(data).unwrap();
            ("os.img.gz", e.finish().unwrap())
        }
        Compression::Bzip2 => {
            let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            e.write_all(data).unwrap();
            ("os.img.bz2", e.finish().unwrap())
        }
        Compression::Xz => {
            let mut opts = lzma_rust2::XzOptions::with_preset(1);
            opts.set_block_size(std::num::NonZeroU64::new(1 << 20));
            let mut e = lzma_rust2::XzWriter::new(Vec::new(), opts).unwrap();
            e.write_all(data).unwrap();
            ("os.img.xz", e.finish().unwrap())
        }
        Compression::Zstd => (
            "os.img.zst",
            ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest),
        ),
        Compression::Zip => {
            let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            z.start_file("README.txt", opts).unwrap();
            z.write_all(b"hello").unwrap();
            z.start_file("images/os.img", opts).unwrap();
            z.write_all(data).unwrap();
            ("os.zip", z.finish().unwrap().into_inner())
        }
    };
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

pub fn scratch() -> tempfile::TempDir {
    // CARGO_TARGET_TMPDIR is on a real filesystem, so O_DIRECT gets exercised.
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

pub fn assert_flashed(target: &Path, data: &[u8]) {
    let written = fs::read(target).unwrap();
    assert_eq!(written.len(), TARGET_LEN);
    assert!(written[..data.len()] == *data, "image content differs");
    // Linux writes the unaligned tail through the page cache; macOS and
    // Windows pad the last sector with zeros instead.
    let untouched = if cfg!(target_os = "linux") { data.len() } else { data.len().div_ceil(4096) * 4096 };
    assert!(written[data.len()..untouched].iter().all(|&b| b == 0), "padding must be zeros");
    assert!(written[untouched..].iter().all(|&b| b == 0xAA), "bytes past the image were modified");
}

