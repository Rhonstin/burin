//! Burin on GPUI: the Tauri app's front end rewritten as native Rust UI.
//! `burin-core` and `burin-writer` are shared unchanged with the Tauri build.

// Prevents an additional console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod flash;
mod format;
mod settings;
mod text_input;

/// Elevation code is UI-agnostic, so it is shared verbatim with the Tauri app.
#[path = "../../../src-tauri/src/elevate.rs"]
mod elevate;

use std::borrow::Cow;

use anyhow::Result;
use burin_core::drive::ListOptions;
use gpui::{
    App, AppContext, AssetSource, Bounds, KeyBinding, SharedString, TitlebarOptions, WindowBounds, WindowOptions,
    px, size,
};
use gpui_platform::application;

use app::{Burin, CloseModal, SubmitUrl};

/// `BURIN_SHOW_VIRTUAL=1` lists loop devices, handy for testing.
pub fn show_virtual_drives() -> bool {
    std::env::var_os("BURIN_SHOW_VIRTUAL").is_some_and(|v| v == "1")
}

pub fn list_options() -> ListOptions {
    ListOptions { include_virtual: show_virtual_drives() }
}

/// Icons compiled into the binary.
pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let data: &'static [u8] = match path {
            "icons/image.svg" => include_bytes!("../assets/icons/image.svg"),
            "icons/drive.svg" => include_bytes!("../assets/icons/drive.svg"),
            "icons/flash.svg" => include_bytes!("../assets/icons/flash.svg"),
            "icons/gear.svg" => include_bytes!("../assets/icons/gear.svg"),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(data)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// UI font, bundled so the look does not depend on the system's fontconfig
/// (on Fedora, GPUI's cosmic-text picks "Noto Sans Condensed" for semibold).
pub const UI_FONT: &str = "Open Sans";

pub fn load_fonts(cx: &App) {
    let fonts = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/OpenSans-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/OpenSans-Semibold.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/OpenSans-Bold.ttf").as_slice()),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        eprintln!("cannot load the bundled fonts: {e:#}");
    }
}

fn main() {
    application().with_assets(Assets).run(|cx: &mut App| {
        load_fonts(cx);
        text_input::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("escape", CloseModal, Some("Burin")),
            KeyBinding::new("enter", SubmitUrl, Some("Burin")),
        ]);

        let bounds = Bounds::centered(None, size(px(800.), px(480.)), cx);
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some("Burin".into()), ..Default::default() }),
                app_id: Some("io.github.rhonstin.burin".into()),
                window_min_size: Some(size(px(640.), px(420.))),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| Burin::new(window, cx));
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    weak.update(cx, |app, cx| app.should_close(window, cx)).unwrap_or(true)
                });
                view
            },
        );
        cx.spawn(async move |_| {
            if let Err(e) = opening.await {
                eprintln!("cannot open the main window: {e:#}");
                std::process::exit(1);
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
