//! End-to-end flashing into regular files standing in for block devices.

mod common;

use std::fs;
use std::sync::atomic::AtomicBool;

use common::*;
use burin_core::source::{self, Compression, Origin};
use burin_core::writer::{self, Event, FlashOptions, Stage};

#[test]
fn flashes_every_format() {
    let data = image_bytes();
    for compression in ALL_FORMATS {
        let dir = scratch();
        let image = write_image(dir.path(), compression, &data);
        let info = source::inspect(Origin::File(&image)).unwrap();
        assert_eq!(info.compression, compression);
        if matches!(compression, Compression::None | Compression::Xz | Compression::Zip | Compression::Gzip) {
            assert_eq!(info.size, Some(IMAGE_LEN as u64), "{compression:?}");
        }
        if compression == Compression::Zip {
            assert_eq!(info.entry_name.as_deref(), Some("images/os.img"));
        }

        let target = make_target(dir.path(), "disk");
        let mut stages = Vec::new();
        let mut on_event = |e: Event| {
            if let Event::Progress(p) = e {
                stages.push(p.stage);
            }
        };
        let result = writer::flash(
            source::open(Origin::File(&image)).unwrap(),
            &[file_drive(&target)],
            &FlashOptions { unmount: false, chunk_size: 1 << 20, ..Default::default() },
            &AtomicBool::new(false),
            &mut on_event,
        )
        .unwrap();

        assert!(result.failed.is_empty(), "{compression:?}: {:?}", result.failed);
        assert_eq!(result.successful.len(), 1);
        assert_eq!(result.bytes_written, IMAGE_LEN as u64);
        assert!(stages.contains(&Stage::Flashing) && stages.contains(&Stage::Verifying));
        assert_flashed(&target, &data);
    }
}

#[test]
fn one_bad_target_does_not_stop_the_others() {
    let data = image_bytes();
    let dir = scratch();
    let image = write_image(dir.path(), Compression::Gzip, &data);
    let good_a = make_target(dir.path(), "a");
    let good_b = make_target(dir.path(), "b");
    let missing = dir.path().join("no-such-dir/disk");
    let mut fails = Vec::new();

    let result = writer::flash(
        source::open(Origin::File(&image)).unwrap(),
        &[file_drive(&good_a), file_drive(&missing), file_drive(&good_b)],
        &FlashOptions { unmount: false, ..Default::default() },
        &AtomicBool::new(false),
        &mut |e| {
            if let Event::Fail(f) = e {
                fails.push(f.device);
            }
        },
    )
    .unwrap();

    assert_eq!(result.successful.len(), 2);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(fails, vec![missing.display().to_string()]);
    assert_flashed(&good_a, &data);
    assert_flashed(&good_b, &data);
}

#[test]
fn works_without_direct_io_on_tmpfs() {
    let data = image_bytes();
    let dir = tempfile::tempdir().unwrap();
    let image = write_image(dir.path(), Compression::None, &data);
    let target = make_target(dir.path(), "disk");
    let result = writer::flash(
        source::open(Origin::File(&image)).unwrap(),
        &[file_drive(&target)],
        &FlashOptions { unmount: false, ..Default::default() },
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .unwrap();
    assert!(result.failed.is_empty(), "{:?}", result.failed);
    assert_flashed(&target, &data);
}

#[test]
fn cancellation_stops_before_writing() {
    let data = image_bytes();
    let dir = scratch();
    let image = write_image(dir.path(), Compression::None, &data);
    let target = make_target(dir.path(), "disk");
    let result = writer::flash(
        source::open(Origin::File(&image)).unwrap(),
        &[file_drive(&target)],
        &FlashOptions { unmount: false, ..Default::default() },
        &AtomicBool::new(true),
        &mut |_| {},
    )
    .unwrap();
    assert!(result.cancelled);
    assert!(result.successful.is_empty());
    assert!(fs::read(&target).unwrap().iter().all(|&b| b == 0xAA));
}

#[test]
fn truncated_image_is_an_error() {
    let data = image_bytes();
    let dir = scratch();
    let image = write_image(dir.path(), Compression::Xz, &data);
    let bytes = fs::read(&image).unwrap();
    // Keep the index intact (so the size is "exact") but corrupt the middle.
    let mut corrupted = bytes.clone();
    let mid = corrupted.len() / 2;
    corrupted[mid..mid + 64].fill(0);
    fs::write(&image, corrupted).unwrap();
    let target = make_target(dir.path(), "disk");
    let outcome = writer::flash(
        source::open(Origin::File(&image)).unwrap(),
        &[file_drive(&target)],
        &FlashOptions { unmount: false, ..Default::default() },
        &AtomicBool::new(false),
        &mut |_| {},
    );
    assert!(outcome.is_err(), "corrupted image must not flash successfully");
}

#[test]
fn reports_open_errors_when_every_target_fails() {
    let data = image_bytes();
    let dir = scratch();
    let image = write_image(dir.path(), Compression::None, &data);
    let missing = dir.path().join("no-such-dir/disk");
    let result = writer::flash(
        source::open(Origin::File(&image)).unwrap(),
        &[file_drive(&missing)],
        &FlashOptions { unmount: false, ..Default::default() },
        &AtomicBool::new(false),
        &mut |_| {},
    )
    .expect("device failures are a result, not a fatal error");
    assert!(result.successful.is_empty());
    assert_eq!(result.failed.len(), 1);
    assert!(result.failed[0].error.contains("cannot open"), "{}", result.failed[0].error);
}
