//! Renders the main screens off-screen (GPUI headless context + wgpu) and
//! writes them as PNGs. Doubles as a smoke test that every state lays out.
//!
//!     cargo test -p burin-gpui screenshots -- --ignored
//!
//! Output: `target/screenshots/*.png` (override with `BURIN_SCREENSHOTS`).

use std::path::PathBuf;
use std::sync::Arc;

use burin_core::drive::{Drive, Mountpoint};
use burin_core::source::{Compression, SourceInfo, SourceKind};
use burin_core::writer::{FlashResult, Progress, Stage};
use gpui::{AppContext, HeadlessAppContext, size};

use super::*;
use crate::flash::{FinishStatus, FlashFinished};

fn drive(device: &str, description: &str, gb: u64, system: bool, mount: Option<&str>) -> Drive {
    Drive {
        device: device.into(),
        raw: device.into(),
        description: description.into(),
        size: Some(gb * 1_000_000_000),
        logical_block_size: 512,
        physical_block_size: 512,
        bus_type: Some("USB".into()),
        partition_table_type: Some("mbr".into()),
        is_read_only: false,
        is_system: system,
        is_removable: !system,
        is_usb: !system,
        is_card: false,
        is_virtual: false,
        mountpoints: mount.map(|m| vec![Mountpoint { path: m.into(), label: None }]).unwrap_or_default(),
    }
}

fn drives() -> Vec<Drive> {
    vec![
        drive("/dev/sdb", "SanDisk Ultra USB 3.0", 32, false, Some("/run/media/user/BOOT")),
        drive("/dev/sdc", "Generic MassStorageClass", 2, false, None),
        drive("/dev/mmcblk0", "SD Card SC64G", 64, false, None),
        drive("/dev/nvme0n1", "Samsung SSD 990 PRO 1TB", 1000, true, Some("/")),
    ]
}

fn image() -> SourceInfo {
    SourceInfo {
        kind: SourceKind::File,
        path: "/home/user/Downloads/2026-11-19-raspios-trixie-arm64-lite.img.xz".into(),
        name: "2026-11-19-raspios-trixie-arm64-lite.img.xz".into(),
        compressed_size: Some(512_000_000),
        size: Some(2_906_652_672),
        is_size_estimated: false,
        compression: Compression::Xz,
        entry_name: None,
    }
}

type Setup = fn(&mut Burin);

fn scenarios() -> Vec<(&'static str, Setup)> {
    vec![
        ("1-start", |_| {}),
        ("2-ready", |app| {
            app.image = Some(image());
            app.selected = vec!["/dev/sdb".into()];
        }),
        ("3-select-target", |app| {
            app.image = Some(image());
            app.modal = Some(Modal::Selector { picked: vec!["/dev/sdb".into(), "/dev/mmcblk0".into()], show_hidden: true });
        }),
        ("4-flashing", |app| {
            app.image = Some(image());
            app.selected = vec!["/dev/sdb".into(), "/dev/mmcblk0".into()];
            app.phase = Phase::Flashing;
            app.progress = Some(Progress {
                stage: Stage::Flashing,
                position: 1_220_000_000,
                total: Some(2_906_652_672),
                percentage: Some(42.0),
                speed: 38_400_000.0,
                eta: Some(44.0),
                active: 2,
                failed: 0,
            });
        }),
        ("5-done", |app| {
            app.image = Some(image());
            app.phase = Phase::Done;
            app.finished = Some(FlashFinished {
                status: FinishStatus::Success,
                result: Some(FlashResult {
                    bytes_written: 2_906_652_672,
                    successful: vec!["/dev/sdb".into(), "/dev/mmcblk0".into()],
                    failed: vec![],
                    cancelled: false,
                    checksum: Some("9f2c4e1a7b3d8065c1e4f7a2b9d06e3c".into()),
                    duration_secs: 96.0,
                }),
                error: None,
            });
        }),
        ("6-system-drive-warning", |app| {
            app.image = Some(image());
            app.selected = vec!["/dev/nvme0n1".into()];
            app.modal = Some(Modal::Warning(vec![drives().pop().unwrap()]));
        }),
    ]
}

fn out_dir() -> PathBuf {
    std::env::var_os("BURIN_SCREENSHOTS").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots")
    })
}

#[test]
#[ignore = "needs a GPU (wgpu); run with --ignored"]
fn screenshots() {
    let dir = out_dir();
    std::fs::create_dir_all(&dir).unwrap();

    for (name, setup) in scenarios() {
        let text_system = Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("Noto Sans"));
        let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(crate::Assets), || {
            gpui_platform::current_headless_renderer()
        });
        cx.update(|cx| crate::load_fonts(cx));
        // Icons load asynchronously from the asset source.
        cx.allow_parking();
        let window = cx
            .open_window(size(px(800.), px(480.)), |window, cx| {
                cx.new(|cx| {
                    let mut app = Burin::build(window, cx);
                    app.settings = Settings::default();
                    app.drives = drives();
                    setup(&mut app);
                    app
                })
            })
            .unwrap();
        cx.run_until_parked();
        // First frame requests the SVGs, second one draws them.
        for _ in 0..2 {
            cx.update_window(window.into(), |_, window, _| window.refresh()).unwrap();
            cx.run_until_parked();
        }
        let image = cx.capture_screenshot(window.into()).unwrap();
        let path = dir.join(format!("{name}.png"));
        image.save(&path).unwrap();
        eprintln!("wrote {}", path.display());
    }
}
