// Prevents an additional console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod elevate;
mod flash;

use std::time::Duration;

use burin_core::drive::{self, Drive, ListOptions};
use burin_core::source::{self, Origin, SourceInfo};
use tauri::{AppHandle, Emitter, State};

use flash::{FlashManager, FlashRequest};

const DRIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// `BURIN_SHOW_VIRTUAL=1` lists loop devices, handy for testing.
pub fn show_virtual_drives() -> bool {
    std::env::var_os("BURIN_SHOW_VIRTUAL").is_some_and(|v| v == "1")
}

fn list_options() -> ListOptions {
    ListOptions { include_virtual: show_virtual_drives() }
}

#[tauri::command]
async fn list_drives() -> Result<Vec<Drive>, String> {
    tauri::async_runtime::spawn_blocking(|| drive::list(list_options()))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn inspect_image(path: String) -> Result<SourceInfo, String> {
    tauri::async_runtime::spawn_blocking(move || source::inspect(Origin::File(path.as_ref())))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn inspect_url(url: String) -> Result<SourceInfo, String> {
    tauri::async_runtime::spawn_blocking(move || source::inspect(Origin::Url(url.trim())))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn supported_extensions() -> Vec<&'static str> {
    source::SUPPORTED_EXTENSIONS.to_vec()
}

#[tauri::command]
fn start_flash(app: AppHandle, manager: State<FlashManager>, request: FlashRequest) -> Result<(), String> {
    manager.start(app, request)
}

#[tauri::command]
fn cancel_flash(manager: State<FlashManager>) {
    manager.cancel();
}

/// Pushes the drive list to the UI whenever it changes (hotplug).
fn watch_drives(app: AppHandle) {
    std::thread::spawn(move || {
        let mut last: Option<Vec<Drive>> = None;
        loop {
            match drive::list(list_options()) {
                Ok(drives) if last.as_ref() != Some(&drives) => {
                    let _ = app.emit("drives-changed", &drives);
                    last = Some(drives);
                }
                Ok(_) => {}
                Err(e) => eprintln!("drive scan failed: {e}"),
            }
            std::thread::sleep(DRIVE_POLL_INTERVAL);
        }
    });
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(FlashManager::default())
        .setup(|app| {
            watch_drives(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_drives,
            inspect_image,
            inspect_url,
            supported_extensions,
            start_flash,
            cancel_flash
        ])
        .run(tauri::generate_context!())
        .expect("error while running the application");
}
