//! The Burin window: the same three-step flow as `src/App.tsx`, as one GPUI view.
//!
//! There is no IPC layer: the view owns `Vec<Drive>` and `SourceInfo` from
//! `burin-core` directly, and background work reports back through
//! `WeakEntity::update` instead of Tauri events.

use std::path::PathBuf;
use std::time::Duration;

use burin_core::constraints::{self, Status};
use burin_core::drive::{self, Drive};
use burin_core::source::{self, Compression, Origin, SourceInfo, SourceKind};
use burin_core::writer::{DeviceFailure, Progress, Stage};
use futures::StreamExt;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, ExternalPaths, FocusHandle, Focusable, FontWeight, Hsla,
    PathPromptOptions, PromptLevel, SharedString, Stateful, Window, actions, div, prelude::*, px, relative, rgb,
    rgba, svg,
};

use crate::flash::{self, FinishStatus, FlashEvent, FlashFinished, FlashHandle, FlashRequest};
use crate::format;
use crate::settings::Settings;
use crate::text_input::TextInput;

actions!(burin, [CloseModal, SubmitUrl]);

const DRIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);

// Palette from `src/styles.css`.
const BG: u32 = 0x2a2c31;
const SURFACE: u32 = 0x36383e;
const SURFACE_2: u32 = 0x43464d;
const BORDER: u32 = 0x4d5057;
const TEXT: u32 = 0xffffff;
const MUTED: u32 = 0xa5a8ae;
const PRIMARY: u32 = 0x00aeef;
const PRIMARY_HOVER: u32 = 0x0096cf;
const FLASHING: u32 = 0xda60ff;
const VERIFYING: u32 = 0x1ac135;
const OK: u32 = 0x5fb835;
const WARNING: u32 = 0xfca321;
const DANGER: u32 = 0xd9534f;
const ERROR_TEXT: u32 = 0xff8b87;

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Select,
    Flashing,
    Done,
}

enum Modal {
    Selector { picked: Vec<String>, show_hidden: bool },
    Settings,
    Url,
    /// Selected drives that are system or unusually large.
    Warning(Vec<Drive>),
    Error { title: SharedString, message: SharedString },
}

enum ImageRef {
    File(PathBuf),
    Url(String),
}

pub struct Burin {
    focus: FocusHandle,
    drives: Vec<Drive>,
    image: Option<SourceInfo>,
    loading_image: bool,
    selected: Vec<String>,
    phase: Phase,
    progress: Option<Progress>,
    cancelling: bool,
    finished: Option<FlashFinished>,
    failures: Vec<DeviceFailure>,
    settings: Settings,
    modal: Option<Modal>,
    url_input: Entity<TextInput>,
    flash: Option<FlashHandle>,
    /// A "quit while flashing?" dialog is open (GPUI allows one prompt at a time).
    quit_prompt_open: bool,
}

impl Focusable for Burin {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Burin {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::watch_drives(cx);
        Self::build(window, cx)
    }

    /// Hotplug: rescan off the UI thread, push only real changes.
    fn watch_drives(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut last: Option<Vec<Drive>> = None;
            loop {
                let scan = cx.background_executor().spawn(async { drive::list(crate::list_options()) }).await;
                match scan {
                    Ok(drives) if last.as_ref() != Some(&drives) => {
                        last = Some(drives.clone());
                        if this.update(cx, |app, cx| app.set_drives(drives, cx)).is_err() {
                            break; // window closed
                        }
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("drive scan failed: {e}"),
                }
                cx.background_executor().timer(DRIVE_POLL_INTERVAL).await;
            }
        })
        .detach();
    }

    fn build(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            focus,
            drives: Vec::new(),
            image: None,
            loading_image: false,
            selected: Vec::new(),
            phase: Phase::Select,
            progress: None,
            cancelling: false,
            finished: None,
            failures: Vec::new(),
            settings: Settings::load(),
            modal: None,
            url_input: cx.new(|cx| TextInput::new("https://example.com/os.img.xz", cx)),
            flash: None,
            quit_prompt_open: false,
        }
    }

    pub fn is_flashing(&self) -> bool {
        self.phase == Phase::Flashing
    }

    /// Asks before closing mid-flash, which would leave the drive half-written.
    /// Returns whether the window may close right away.
    pub fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_flashing() {
            return true;
        }
        if self.quit_prompt_open {
            return false;
        }
        self.quit_prompt_open = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            "Flash in progress",
            Some("You are currently flashing a drive. Closing may leave it in an unusable state."),
            &["Yes, quit", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let quit = answer.await == Ok(0);
            let _ = this.update(cx, |app, cx| {
                app.quit_prompt_open = false;
                if quit {
                    if let Some(flash) = &app.flash {
                        flash.cancel();
                    }
                    cx.quit();
                }
            });
        })
        .detach();
        false
    }

    fn set_drives(&mut self, drives: Vec<Drive>, cx: &mut Context<Self>) {
        self.drives = drives;
        // Forget unplugged drives (not mid-flash: the result screen names them).
        if self.phase == Phase::Select {
            let (drives, image) = (&self.drives, self.image.as_ref());
            self.selected.retain(|d| drives.iter().any(|x| &x.device == d && is_selectable(x, image)));
        }
        cx.notify();
    }

    fn pick_file(&mut self, cx: &mut Context<Self>) {
        // Note: GPUI's path prompt has no extension filter yet (Tauri's had one).
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select image".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = paths.await;
            let _ = this.update(cx, |app, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        app.select_image(ImageRef::File(path), cx);
                    }
                }
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(e)) => app.show_error("Cannot open the file picker", e.to_string(), cx),
            });
        })
        .detach();
    }

    fn select_image(&mut self, image: ImageRef, cx: &mut Context<Self>) {
        self.loading_image = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match &image {
                        ImageRef::File(path) => source::inspect(Origin::File(path)),
                        ImageRef::Url(url) => source::inspect(Origin::Url(url.trim())),
                    }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.loading_image = false;
                match result {
                    Ok(info) => app.image_loaded(info),
                    Err(e) => app.show_error("Error opening source", e.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn image_loaded(&mut self, info: SourceInfo) {
        if matches!(self.modal, Some(Modal::Url)) {
            self.modal = None;
        }
        // Like Etcher: auto-pick the only sensible target.
        if self.selected.is_empty() {
            let candidates: Vec<_> = self
                .drives
                .iter()
                .filter(|d| is_selectable(d, Some(&info)) && constraints::statuses(d, Some(&info)).is_empty())
                .collect();
            if let [only] = candidates.as_slice() {
                self.selected = vec![only.device.clone()];
            }
        }
        self.image = Some(info);
    }

    fn show_error(&mut self, title: &str, message: String, cx: &mut Context<Self>) {
        self.modal = Some(Modal::Error { title: title.to_owned().into(), message: message.into() });
        cx.notify();
    }

    fn selected_drives(&self) -> Vec<&Drive> {
        self.drives.iter().filter(|d| self.selected.contains(&d.device)).collect()
    }

    fn on_flash_click(&mut self, cx: &mut Context<Self>) {
        let image = self.image.as_ref();
        let risky: Vec<Drive> = self
            .selected_drives()
            .into_iter()
            .filter(|d| constraints::statuses(d, image).iter().any(|s| matches!(s, Status::System | Status::Large)))
            .cloned()
            .collect();
        if risky.is_empty() {
            self.start_flash(false, cx);
        } else {
            self.modal = Some(Modal::Warning(risky));
            cx.notify();
        }
    }

    fn start_flash(&mut self, allow_system: bool, cx: &mut Context<Self>) {
        let Some(image) = &self.image else { return };
        let request = FlashRequest {
            image: image.path.clone(),
            kind: image.kind,
            devices: self.selected.clone(),
            verify: self.settings.verify,
            eject: self.settings.eject,
            allow_system,
        };
        self.modal = None;
        self.progress = None;
        self.failures.clear();
        self.finished = None;

        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        match flash::start(request, tx) {
            Ok(handle) => {
                self.flash = Some(handle);
                self.phase = Phase::Flashing;
            }
            Err(e) => return self.show_error("Could not start flashing", e, cx),
        }
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.next().await {
                if this.update(cx, |app, cx| app.on_flash_event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn on_flash_event(&mut self, event: FlashEvent, cx: &mut Context<Self>) {
        match event {
            FlashEvent::Progress(p) => self.progress = Some(p),
            FlashEvent::Fail(f) => self.failures.push(f),
            FlashEvent::Log(message) => eprintln!("[writer] {message}"),
            FlashEvent::Finished(finished) => {
                self.flash = None;
                self.cancelling = false;
                match finished.status {
                    FinishStatus::Cancelled => self.phase = Phase::Select,
                    FinishStatus::Error => {
                        self.phase = Phase::Select;
                        let message = finished.error.unwrap_or_else(|| "Unknown error".into());
                        self.show_error("Flash failed", message, cx);
                    }
                    _ => {
                        self.finished = Some(finished);
                        self.phase = Phase::Done;
                    }
                }
            }
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.cancelling = true;
        if let Some(flash) = &self.flash {
            flash.cancel();
        }
        cx.notify();
    }

    fn flash_another(&mut self, cx: &mut Context<Self>) {
        self.finished = None;
        self.selected.clear();
        self.image = None;
        self.phase = Phase::Select;
        cx.notify();
    }

    fn open_modal(&mut self, modal: Modal, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(modal, Modal::Url) {
            self.url_input.update(cx, |input, cx| input.reset(window, cx));
            window.focus(&self.url_input.focus_handle(cx), cx);
        }
        self.modal = Some(modal);
        cx.notify();
    }

    fn close_modal(&mut self, _: &CloseModal, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn submit_url(&mut self, cx: &mut Context<Self>) {
        let url = self.url_input.read(cx).text().trim().to_owned();
        if is_valid_url(&url) && !self.loading_image {
            self.select_image(ImageRef::Url(url), cx);
        }
    }

    fn update_settings(&mut self, f: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        f(&mut self.settings);
        self.settings.save();
        cx.notify();
    }
}

fn is_selectable(drive: &Drive, image: Option<&SourceInfo>) -> bool {
    !constraints::statuses(drive, image).iter().any(|s| s.is_error())
}

fn is_valid_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && url.len() > "https://".len()
        && !url.contains(char::is_whitespace)
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Locked => "Locked",
        Status::TooSmall => "Too small",
        Status::ContainsImage => "Source drive",
        Status::System => "System drive",
        Status::Large => "Large drive",
    }
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

// ---------------------------------------------------------------- widgets --

#[derive(Clone, Copy)]
enum Kind {
    Primary,
    Plain,
    Danger,
}

/// A pill button; `on_click` runs only while `enabled`.
fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    kind: Kind,
    enabled: bool,
    cx: &mut Context<Burin>,
    on_click: impl Fn(&mut Burin, &mut Window, &mut Context<Burin>) + 'static,
) -> Stateful<Div> {
    let (bg, hover) = match kind {
        Kind::Primary => (PRIMARY, PRIMARY_HOVER),
        Kind::Plain => (SURFACE_2, BORDER),
        Kind::Danger => (DANGER, 0xc9433f),
    };
    let base = div()
        .id(id)
        .flex()
        .justify_center()
        .min_w(px(170.))
        .px(px(26.))
        .py(px(10.))
        .rounded(px(24.))
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into());
    if enabled {
        base.bg(c(bg))
            .cursor_pointer()
            .hover(move |s| s.bg(c(hover)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)))
    } else {
        base.bg(c(SURFACE_2)).text_color(c(MUTED)).opacity(0.6)
    }
}

/// A text link.
fn link(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    cx: &mut Context<Burin>,
    on_click: impl Fn(&mut Burin, &mut Window, &mut Context<Burin>) + 'static,
) -> Stateful<Div> {
    let base = div().id(id).px(px(4.)).py(px(2.)).text_size(px(13.)).child(label.into());
    if enabled {
        base.text_color(c(PRIMARY))
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)))
    } else {
        base.text_color(c(MUTED))
    }
}

fn icon(name: &'static str, size: f32, color: u32) -> impl IntoElement {
    svg().path(format!("icons/{name}.svg")).size(px(size)).text_color(c(color))
}

fn muted(text: impl Into<SharedString>) -> Div {
    div().text_color(c(MUTED)).text_size(px(12.)).child(text.into())
}

/// One line that ends in "…" instead of wrapping.
fn line(text: impl Into<SharedString>) -> Div {
    div().w_full().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text.into())
}

// ----------------------------------------------------------------- render --

impl Render for Burin {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_flashing();
        let body = if self.phase == Phase::Done && self.finished.is_some() {
            self.render_finish(cx).into_any_element()
        } else {
            self.render_steps(cx).into_any_element()
        };
        let modal = self.modal.is_some().then(|| self.render_modal(window, cx));

        div()
            .id("burin")
            .key_context("Burin")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::close_modal))
            .on_action(cx.listener(|this, _: &SubmitUrl, _, cx| {
                if matches!(this.modal, Some(Modal::Url)) {
                    this.submit_url(cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(BG))
            .font_family(crate::UI_FONT)
            .text_color(c(TEXT))
            .text_size(px(14.))
            // Drop an image anywhere on the window.
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(c(SURFACE)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if this.phase == Phase::Select
                    && this.modal.is_none()
                    && let Some(path) = paths.paths().first()
                {
                    this.select_image(ImageRef::File(path.clone()), cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(20.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(c(SURFACE_2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(icon("flash", 18., PRIMARY))
                            .child("Burin")
                            .child(div().text_size(px(11.)).text_color(c(MUTED)).child("GPUI")),
                    )
                    .child({
                        let gear = div().id("settings").p(px(6.)).rounded(px(8.)).child(icon("gear", 18., MUTED));
                        if busy {
                            gear.opacity(0.4)
                        } else {
                            gear.cursor_pointer().hover(|s| s.bg(c(SURFACE_2))).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| this.open_modal(Modal::Settings, window, cx),
                            ))
                        }
                    }),
            )
            .child(body)
            .children(modal)
    }
}

impl Burin {
    fn render_steps(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_flashing();
        let has_image = self.image.is_some();
        let has_target = !self.selected.is_empty();

        div()
            .flex_1()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(72.))
            .px(px(24.))
            .child(self.render_image_step(busy, cx))
            .child(connector(has_image))
            .child(self.render_drive_step(busy, cx))
            .child(connector(has_target))
            .child(self.render_flash_step(busy, has_image && has_target, cx))
    }

    fn render_image_step(&self, busy: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let step = step(icon("image", 40., TEXT));
        match &self.image {
            Some(image) => {
                let mut sub = String::new();
                if image.kind == SourceKind::Url {
                    sub.push_str(host_of(&image.path));
                    sub.push_str(" · ");
                }
                sub.push_str(&format::size(image.size.or(image.compressed_size)));
                if image.is_size_estimated {
                    sub.push_str(" (est.)");
                }
                if image.compression != Compression::None {
                    sub.push_str(&format!(" · {:?}", image.compression).to_lowercase());
                }
                let title = image.entry_name.clone().unwrap_or_else(|| image.name.clone());
                step.child(
                    step_info()
                        .child(
                            div()
                                .w_full()
                                .text_size(px(16.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis_middle()
                                .child(title),
                        )
                        .child(line(sub).text_color(c(MUTED)).text_size(px(12.)))
                        .when(!busy, |d| {
                            d.child(link("remove-image", "Remove", true, cx, |this, _, cx| {
                                this.image = None;
                                cx.notify();
                            }))
                        }),
                )
            }
            None => {
                let loading = self.loading_image;
                let from_file_label = if loading && !matches!(self.modal, Some(Modal::Url)) {
                    "Opening…"
                } else {
                    "Flash from file"
                };
                step.child(button("from-file", from_file_label, Kind::Primary, !loading, cx, |this, _, cx| {
                    this.pick_file(cx)
                }))
                .child(link("from-url", "Flash from URL", !loading, cx, |this, window, cx| {
                    this.open_modal(Modal::Url, window, cx)
                }))
                .child(muted("or drop an image here"))
            }
        }
    }

    fn render_drive_step(&self, busy: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let has_image = self.image.is_some();
        let color = if has_image { TEXT } else { BORDER };
        let step = step(icon("drive", 40., color));
        let selected = self.selected_drives();
        let open_selector = |this: &mut Burin, window: &mut Window, cx: &mut Context<Burin>| {
            let picked = this.selected.clone();
            let show_hidden = this.drives.iter().any(|d| d.is_system && picked.contains(&d.device));
            this.open_modal(Modal::Selector { picked, show_hidden }, window, cx);
        };
        if selected.is_empty() {
            let n = self.drives.len();
            let hint = match n {
                0 => "Plug a target drive".to_owned(),
                1 => "1 drive found".to_owned(),
                n => format!("{n} drives found"),
            };
            return step
                .child(button("select-target", "Select target", Kind::Primary, has_image, cx, open_selector))
                .child(muted(hint));
        }
        let (title, sub) = match selected.as_slice() {
            [one] => (one.description.clone(), format!("{} · {}", format::size(one.size), one.device)),
            many => (
                format!("{} targets", many.len()),
                many.iter().map(|d| d.device.as_str()).collect::<Vec<_>>().join(", "),
            ),
        };
        step.child(
            step_info()
                .child(
                    div()
                        .w_full()
                        .text_size(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis_middle()
                        .child(title),
                )
                .child(line(sub).text_color(c(MUTED)).text_size(px(12.)))
                .when(!busy, |d| d.child(link("change-target", "Change", true, cx, open_selector))),
        )
    }

    fn render_flash_step(&self, busy: bool, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let step = step(icon("flash", 40., if ready || busy { TEXT } else { BORDER }));
        if !busy {
            let hint = if self.settings.verify { "with validation" } else { "without validation" };
            return step
                .child(button("flash", "Flash!", Kind::Primary, ready, cx, |this, _, cx| this.on_flash_click(cx)))
                .child(muted(hint));
        }

        let progress = self.progress.as_ref();
        let pct = progress.and_then(|p| p.percentage);
        let verifying = progress.is_some_and(|p| p.stage == Stage::Verifying);
        let label = if self.cancelling {
            "Cancelling…".to_owned()
        } else if progress.is_none() {
            "Starting…".to_owned()
        } else if pct.is_some_and(|p| p >= 100.0) {
            "Finishing…".to_owned()
        } else {
            let pct = pct.map(|p| format!("{}% ", p.floor())).unwrap_or_default();
            format!("{pct}{}", if verifying { "Validating…" } else { "Flashing…" })
        };

        let meta = div().flex().gap(px(12.)).text_color(c(MUTED)).text_size(px(12.)).min_h(px(16.));
        let meta = match progress {
            None => meta.child("Waiting for authorization…"),
            Some(p) => meta
                .child(format!("{}/s", format::bytes(Some(p.speed))))
                .children(p.eta.map(|eta| format!("ETA: {}", format::duration(eta))))
                .when(p.failed > 0, |d| {
                    d.child(div().text_color(c(ERROR_TEXT)).child(format!("{} failed", p.failed)))
                }),
        };

        step.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(42.))
                        .rounded(px(24.))
                        .overflow_hidden()
                        .bg(c(SURFACE_2))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .h_full()
                                .rounded(px(24.))
                                .w(relative((pct.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32))
                                .bg(c(if verifying { VERIFYING } else { FLASHING })),
                        )
                        .child(div().relative().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(label)),
                )
                .child(meta)
                .child(link(
                    "cancel",
                    if verifying { "Skip validation & cancel" } else { "Cancel" },
                    !self.cancelling,
                    cx,
                    |this, _, cx| this.cancel(cx),
                )),
        )
        .when(!self.failures.is_empty(), |d| {
            let devices: Vec<_> = self.failures.iter().map(|f| f.device.as_str()).collect();
            d.child(
                div().text_color(c(ERROR_TEXT)).text_size(px(12.)).child(format!("{} failed", devices.join(", "))),
            )
        })
    }

    fn render_finish(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let finished = self.finished.as_ref().expect("checked by caller");
        let result = finished.result.as_ref();
        let ok = result.map_or(0, |r| r.successful.len());
        let failed: &[DeviceFailure] = result.map_or(&[], |r| &r.failed);
        let success = failed.is_empty();
        let title = if success {
            "Flash Completed!"
        } else if ok > 0 {
            "Flash partially completed"
        } else {
            "Flash Failed."
        };
        let name = |device: &str| {
            self.drives.iter().find(|d| d.device == device).map_or(device.to_owned(), |d| d.description.clone())
        };
        let plural = |n: usize| if n == 1 { "target" } else { "targets" };

        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .p(px(24.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(success, |d| {
                        d.child(
                            div()
                                .size(px(32.))
                                .rounded_full()
                                .bg(c(OK))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon("check", 22., TEXT)),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(24.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!success, |d| d.text_color(c(DANGER)))
                            .child(title),
                    ),
            )
            .child(div().text_color(c(MUTED)).child(
                self.image.as_ref().map(|i| i.name.clone()).unwrap_or_default(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .my(px(8.))
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(div().font_weight(FontWeight::BOLD).text_color(c(OK)).child(ok.to_string()))
                            .child(format!("successful {}", plural(ok))),
                    )
                    .when(!failed.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(c(ERROR_TEXT))
                                        .child(failed.len().to_string()),
                                )
                                .child(format!("failed {}", plural(failed.len()))),
                        )
                    })
                    .children(result.map(|r| {
                        let speed = if r.duration_secs > 0.0 {
                            format!(" · {}/s", format::bytes(Some(r.bytes_written as f64 / r.duration_secs)))
                        } else {
                            String::new()
                        };
                        muted(format!(
                            "{} in {}{speed}",
                            format::size(Some(r.bytes_written)),
                            format::duration(r.duration_secs)
                        ))
                    }))
                    .children(
                        result
                            .and_then(|r| r.checksum.clone())
                            .map(|sum| muted(format!("xxh3-128: {sum}")).font_family("monospace")),
                    ),
            )
            .children(failed.iter().map(|f| {
                div()
                    .w(px(520.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(c(SURFACE_2))
                    .child(format!("{} ({})", name(&f.device), f.device))
                    .child(div().text_color(c(ERROR_TEXT)).text_size(px(12.)).child(f.error.clone()))
            }))
            .child(button("flash-another", "Flash another", Kind::Primary, true, cx, |this, _, cx| {
                this.flash_another(cx)
            }))
    }

    fn render_modal(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let close = |this: &mut Burin, window: &mut Window, cx: &mut Context<Burin>| {
            this.close_modal(&CloseModal, window, cx)
        };
        let (title, wide, body, footer): (SharedString, bool, AnyElement, Option<AnyElement>) =
            match self.modal.as_ref().expect("checked by caller") {
                Modal::Settings => (
                    "Settings".into(),
                    false,
                    div()
                        .flex()
                        .flex_col()
                        .child(toggle("verify", "Validate write on success", self.settings.verify, cx, |s| {
                            s.verify = !s.verify
                        }))
                        .child(toggle("eject", "Eject on success", self.settings.eject, cx, |s| s.eject = !s.eject))
                        .into_any_element(),
                    None,
                ),
                Modal::Error { title, message } => (
                    title.clone(),
                    false,
                    div().line_height(relative(1.45)).child(message.clone()).into_any_element(),
                    Some(button("error-ok", "OK", Kind::Primary, true, cx, close).min_w(px(120.)).into_any_element()),
                ),
                Modal::Url => {
                    let url = self.url_input.read(cx).text().trim().to_owned();
                    let valid = is_valid_url(&url);
                    let busy = self.loading_image;
                    (
                        "Use image URL".into(),
                        false,
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(c(PRIMARY))
                                    .bg(c(BG))
                                    .child(self.url_input.clone()),
                            )
                            .child(muted("The image is streamed straight to the drive; nothing is saved to disk."))
                            .into_any_element(),
                        Some(
                            div()
                                .flex()
                                .gap(px(10.))
                                .child(button("url-cancel", "Cancel", Kind::Plain, true, cx, close).min_w(px(120.)))
                                .child(
                                    button(
                                        "url-ok",
                                        if busy { "Checking…" } else { "OK" },
                                        Kind::Primary,
                                        valid && !busy,
                                        cx,
                                        |this, _, cx| this.submit_url(cx),
                                    )
                                    .min_w(px(120.)),
                                )
                                .into_any_element(),
                        ),
                    )
                }
                Modal::Warning(drives) => {
                    let system = drives.iter().any(|d| d.is_system);
                    let title = if system {
                        "You are about to erase your computer's drives"
                    } else {
                        "You are about to erase an unusually large drive"
                    };
                    let text = if system {
                        "Selecting your system drive is dangerous and will erase your drive!"
                    } else {
                        "Make sure it doesn't contain files that you want to keep."
                    };
                    (
                        title.into(),
                        false,
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(text)
                            .children(drives.iter().map(|d| {
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(d.description.clone()))
                                    .child(
                                        div()
                                            .text_color(c(MUTED))
                                            .child(format!("{} · {}", d.device, format::size(d.size))),
                                    )
                            }))
                            .into_any_element(),
                        Some(
                            div()
                                .flex()
                                .gap(px(10.))
                                .child(
                                    button("warn-change", "Change target", Kind::Plain, true, cx, close)
                                        .min_w(px(120.)),
                                )
                                .child(
                                    button("warn-ok", "Yes, I'm sure", Kind::Danger, true, cx, move |this, _, cx| {
                                        this.start_flash(system, cx)
                                    })
                                    .min_w(px(120.)),
                                )
                                .into_any_element(),
                        ),
                    )
                }
                Modal::Selector { picked, show_hidden } => {
                    let (body, footer) = self.render_selector(picked, *show_hidden, cx);
                    ("Select target".into(), true, body, Some(footer))
                }
            };

        div()
            .id("backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgba(0x0000008c))
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.))
            .occlude()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_modal(&CloseModal, window, cx)))
            .child(
                div()
                    .id("modal")
                    // Clicks inside the dialog must not reach the backdrop.
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .w(px(if wide { 680. } else { 460. }))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .bg(c(SURFACE))
                    .rounded(px(12.))
                    .shadow_xl()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .px(px(20.))
                            .pt(px(16.))
                            .pb(px(8.))
                            .child(div().text_size(px(17.)).font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(
                                div()
                                    .id("modal-close")
                                    .px(px(8.))
                                    .rounded(px(8.))
                                    .text_size(px(22.))
                                    .text_color(c(MUTED))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(c(SURFACE_2)).text_color(c(TEXT)))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.close_modal(&CloseModal, window, cx)
                                    }))
                                    .child("×"),
                            ),
                    )
                    .child(div().id("modal-body").px(px(20.)).pt(px(8.)).pb(px(16.)).overflow_y_scroll().child(body))
                    .children(footer.map(|footer| {
                        div()
                            .flex()
                            .justify_end()
                            .items_center()
                            .gap(px(10.))
                            .px(px(20.))
                            .pt(px(12.))
                            .pb(px(16.))
                            .border_t_1()
                            .border_color(c(SURFACE_2))
                            .child(footer)
                    })),
            )
            .into_any_element()
    }

    fn render_selector(&self, picked: &[String], show_hidden: bool, cx: &mut Context<Self>) -> (AnyElement, AnyElement) {
        let image = self.image.as_ref();
        let hidden = self.drives.iter().filter(|d| d.is_system).count();
        let visible: Vec<&Drive> = self.drives.iter().filter(|d| show_hidden || !d.is_system).collect();

        let rows = visible.into_iter().enumerate().map(|(ix, drive)| {
            let statuses = constraints::statuses(drive, image);
            let enabled = !statuses.iter().any(|s| s.is_error());
            let checked = picked.contains(&drive.device);
            let mut meta = drive.device.clone();
            if !drive.mountpoints.is_empty() {
                let mounts: Vec<_> =
                    drive.mountpoints.iter().map(|m| m.label.clone().unwrap_or_else(|| m.path.clone())).collect();
                meta.push_str(&format!(" · {}", mounts.join(", ")));
            }
            let device = drive.device.clone();
            div()
                .id(("drive", ix))
                .flex()
                .items_center()
                .gap(px(12.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(if checked { c(PRIMARY) } else { gpui::transparent_black() })
                .bg(c(SURFACE_2))
                .when(!enabled, |d| d.opacity(0.45))
                .when(enabled, |d| {
                    d.cursor_pointer().hover(|s| s.border_color(c(BORDER))).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            if let Some(Modal::Selector { picked, .. }) = &mut this.modal {
                                match picked.iter().position(|p| p == &device) {
                                    Some(i) => drop(picked.remove(i)),
                                    None => picked.push(device.clone()),
                                }
                                cx.notify();
                            }
                        },
                    ))
                })
                .child(
                    div()
                        .flex_none()
                        .size(px(18.))
                        .rounded(px(4.))
                        .border_2()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(checked, |d| d.bg(c(PRIMARY)).border_color(c(PRIMARY)).child(icon("check", 14., TEXT)))
                        .when(!checked, |d| d.border_color(c(MUTED))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(line(drive.description.clone()).font_weight(FontWeight::SEMIBOLD))
                        .child(line(meta).text_color(c(MUTED)).text_size(px(12.))),
                )
                .child(div().flex().gap(px(4.)).children(statuses.iter().map(|s| {
                    let (bg, fg) = if s.is_error() { (0xd9534f33, ERROR_TEXT) } else { (0xfca3212e, WARNING) };
                    div()
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(10.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(rgba(bg))
                        .text_color(c(fg))
                        .child(status_label(*s))
                })))
                .child(div().w(px(80.)).flex().justify_end().text_color(c(MUTED)).child(format::size(drive.size)))
        });

        let body = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(self.drives.iter().all(|d| d.is_system && !show_hidden), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.))
                        .py(px(28.))
                        .text_color(c(MUTED))
                        .child(icon("drive", 48., MUTED))
                        .child("Plug a target drive"),
                )
            })
            .children(rows)
            .when(hidden > 0, |d| {
                let label = format!(
                    "{} {hidden} system {}",
                    if show_hidden { "Hide" } else { "Show" },
                    if hidden == 1 { "drive" } else { "drives" }
                );
                d.child(div().flex().child(link("toggle-hidden", label, true, cx, |this, _, cx| {
                    if let Some(Modal::Selector { show_hidden, .. }) = &mut this.modal {
                        *show_hidden = !*show_hidden;
                        cx.notify();
                    }
                })))
            })
            .into_any_element();

        let n = picked.len();
        let footer = div()
            .flex_1()
            .flex()
            .items_center()
            .justify_between()
            .child(muted(format!("{n} of {} selected", self.drives.len())).text_size(px(14.)))
            .child(
                button(
                    "select-confirm",
                    if n > 0 { format!("Select ({n})") } else { "Select".into() },
                    Kind::Primary,
                    n > 0,
                    cx,
                    |this, window, cx| {
                        if let Some(Modal::Selector { picked, .. }) = this.modal.take() {
                            this.selected = picked;
                        }
                        this.close_modal(&CloseModal, window, cx);
                    },
                )
                .min_w(px(120.)),
            )
            .into_any_element();
        (body, footer)
    }
}

fn step(icon: impl IntoElement) -> Div {
    div()
        .w(px(200.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.))
        .child(div().h(px(48.)).flex().items_center().justify_center().child(icon))
}

fn step_info() -> Div {
    div().w_full().flex().flex_col().items_center().text_center().gap(px(4.)).min_h(px(76.))
}

fn connector(lit: bool) -> Div {
    div().flex_shrink(1.).w(px(80.)).h(px(2.)).mt(px(24.)).rounded(px(1.)).bg(c(if lit { PRIMARY } else { SURFACE_2 }))
}

fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<Burin>,
    flip: impl Fn(&mut Settings) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(8.))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.update_settings(&flip, cx)))
        .child(
            div()
                .size(px(16.))
                .rounded(px(3.))
                .border_2()
                .flex()
                .items_center()
                .justify_center()
                .when(on, |d| d.bg(c(PRIMARY)).border_color(c(PRIMARY)).child(icon("check", 12., TEXT)))
                .when(!on, |d| d.border_color(c(MUTED))),
        )
        .child(label)
}

// Headless screenshots use the wgpu renderer, which GPUI only provides on Linux.
#[cfg(all(test, target_os = "linux"))]
mod screenshots;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_matches_the_web_ui() {
        assert!(is_valid_url("https://downloads.raspberrypi.com/os.img.xz"));
        assert!(is_valid_url("HTTP://host/x"));
        assert!(!is_valid_url("ftp://host/x"));
        assert!(!is_valid_url("https://"));
        assert!(!is_valid_url("https://host/a b"));
    }

    #[test]
    fn host_of_strips_scheme_and_path() {
        assert_eq!(host_of("https://example.com:8080/a/b?c"), "example.com:8080");
        assert_eq!(host_of("example.com"), "example.com");
    }
}
