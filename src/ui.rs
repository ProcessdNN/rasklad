//! egui settings window, plus a dedicated event thread that owns the
//! tray/menu event receivers so clicks are handled instantly even while
//! the window is hidden (egui only repaints on demand).

#![cfg(windows)]

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui;
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;

use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

use crate::assets;
use crate::config::{self, AutostartMethod, CapsCombo, Config};
use crate::elevation;
use crate::hotkey::Hotkey;
use crate::settings_transfer::{AutostartUpdate, Transfer};
use crate::shared::{CaptureResult, Shared};
use crate::winshow;
use crate::worker::{self, menu_id, WorkerCmd};

mod transfer;

type ImportResult = Result<&'static str, &'static str>;

/// Explanations can be selected and copied for translation. Controls keep
/// their usual click and keyboard behavior.
fn explanation(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Label::new(text).selectable(true))
}

fn colored_explanation(ui: &mut egui::Ui, color: egui::Color32, text: &str) -> egui::Response {
    explanation(ui, egui::RichText::new(text).color(color))
}

/// The standard egui toggle switch (as in the egui demo): an animated
/// pill with a sliding knob.
fn toggle_ui(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired_size = ui.spacing().interact_size.y * egui::vec2(2.0, 1.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, "")
    });

    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool(response.id, *on);
        let visuals = ui.style().interact_selectable(&response, *on);
        let rect = rect.expand(visuals.expansion);
        let radius = 0.5 * rect.height();
        ui.painter().rect(
            rect,
            radius,
            visuals.bg_fill,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        let circle_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        let center = egui::pos2(circle_x, rect.center().y);
        ui.painter()
            .circle(center, 0.75 * radius, visuals.bg_fill, visuals.fg_stroke);
    }
    response
}

/// Entries of the ⋯ menu. `Exit` is drawn after a separator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Transfer,
    Autostart,
    Advanced,
    Exit,
}

const MENU_ITEMS: [(MenuAction, &str); 4] = [
    (MenuAction::Autostart, "Autostart…"),
    (MenuAction::Advanced, "Advanced…"),
    (MenuAction::Transfer, "Import / Export Settings…"),
    (MenuAction::Exit, "Exit"),
];

const MENU_ITEM_H: f32 = 24.0;
const MENU_SEP_H: f32 = 9.0;
const MENU_TEXT_LEFT: f32 = 9.0;
/// How far the menu travels while appearing, in points.
const MENU_SLIDE: f32 = 5.0;

fn menu_font() -> egui::FontId {
    egui::FontId::proportional(13.5)
}

/// A child window (Autostart / Advanced) that is only revealed once the OS
/// window really has the size we asked for.
///
/// winit creates a new window at the system default size (1440x789 here) and
/// applies `with_inner_size` a frame or two later, so a window that is shown
/// at creation flashes as a big empty rectangle first. Creating it hidden
/// and showing it once the size matches removes that flash.
#[derive(Default)]
struct ChildWindow {
    shown: bool,
    polls: u32,
}

impl ChildWindow {
    fn reset(&mut self) {
        self.shown = false;
        self.polls = 0;
    }

    /// True when the caller should paint (and the window is ready to show).
    ///
    /// The window is painted hidden for a couple of frames first: the first
    /// frame measures the content, the next one applies the height, and only
    /// then is the window shown - otherwise it would appear at the guess size
    /// and jump.
    fn ready(&mut self, ctx: &egui::Context) -> bool {
        if self.shown {
            return true;
        }
        self.polls += 1;
        let mapped = ctx.input(|i| i.viewport().inner_rect).is_some();
        // The cap matters: without it a viewport that never reports its rect
        // would keep this loop asking for repaints and spin a core forever.
        if (mapped && self.polls >= 3) || self.polls >= 30 {
            self.shown = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            return true;
        }
        ctx.request_repaint();
        false
    }
}

/// A small folder glyph that opens the log folder.
fn folder_button(ui: &mut egui::Ui) -> egui::Response {
    let size = egui::vec2(17.0, 15.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let color = if response.hovered() {
            ui.visuals().strong_text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let painter = ui.painter();
        // Tab on the left, body below it: reads as a folder at this size.
        let tab = egui::Rect::from_min_size(
            rect.min + egui::vec2(1.0, 0.0),
            egui::vec2(size.x * 0.42, size.y * 0.30),
        );
        painter.rect_filled(tab, 1.0, color);
        let body = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + 1.0, rect.min.y + size.y * 0.22),
            egui::pos2(rect.max.x - 1.0, rect.max.y),
        );
        painter.rect_stroke(
            body,
            2.0,
            egui::Stroke::new(1.2_f32, color),
            egui::StrokeKind::Inside,
        );
    }
    response.on_hover_text("Open the log folder")
}

/// Clears the "applying" hint when the worker leaves, however it leaves.
struct PendingGuard(Arc<Shared>);

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.autostart_pending.store(false, Ordering::SeqCst);
    }
}

/// A theme change in progress: the palette to blend from and to.
struct Fade {
    from: egui::Visuals,
    to: egui::Visuals,
    started: f64,
}

/// Colour for a warning that has to stay readable on either background.
fn warn_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(240, 180, 90)
    } else {
        egui::Color32::from_rgb(145, 90, 0)
    }
}

/// Same for errors: the dark theme's light red disappears on a white panel.
fn error_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::LIGHT_RED
    } else {
        egui::Color32::from_rgb(170, 30, 30)
    }
}

/// A hint that should not draw attention.
fn quiet_color(ui: &egui::Ui) -> egui::Color32 {
    if ui.visuals().dark_mode {
        egui::Color32::from_rgb(150, 150, 150)
    } else {
        egui::Color32::from_rgb(110, 110, 110)
    }
}

/// Space kept under the last widget of a child window.
const WINDOW_BOTTOM_PADDING: f32 = 12.0;

/// Tallest a child window is allowed to grow, a guard against a layout that
/// reports a bigger size every frame.
const WINDOW_MAX_HEIGHT: f32 = 900.0;

/// Resize a child window to its content, keeping the width fixed.
///
/// The height comes from the layout cursor, not from `Ui::min_rect`:
/// `CentralPanel` paints a background over the whole window and expands the
/// minimum rect to match, so measuring that would feed the window size back
/// into itself and make it grow a few pixels every frame.
fn fit_height(ctx: &egui::Context, ui: &egui::Ui, width: f32) {
    let Some(inner) = ctx.input(|i| i.viewport().inner_rect) else {
        return;
    };
    // `Ui` rects of a child viewport start at the window origin, so the top
    // of the available rect is the panel margin itself.
    let margin = ui.max_rect().top().max(0.0);
    let content = (ui.cursor().top() - margin).max(0.0);
    let target = (content + 2.0 * margin + WINDOW_BOTTOM_PADDING).min(WINDOW_MAX_HEIGHT);
    if (inner.height() - target).abs() > 1.0 {
        crate::diag::log(&format!(
            "window fit: {:.0} -> {target:.0} px",
            inner.height()
        ));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(width, target)));
    }
}

/// Hyperlink-styled label: light gray, easing to white on hover.
fn link_label(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let font_id = egui::FontId::proportional(13.5);
    let galley =
        ui.painter()
            .layout_no_wrap(text.to_owned(), font_id.clone(), egui::Color32::WHITE);
    let (rect, response) = ui.allocate_exact_size(galley.size(), egui::Sense::click());
    let t = ui.ctx().animate_value_with_time(
        response.id,
        if response.hovered() { 1.0 } else { 0.0 },
        0.15,
    );
    let gray = (175.0 + (245.0 - 175.0) * t) as u8;
    let color = egui::Color32::from_gray(gray);
    if ui.is_rect_visible(rect) {
        ui.painter()
            .text(rect.min, egui::Align2::LEFT_TOP, text, font_id, color);
        let y = rect.bottom() - 1.0;
        ui.painter().line_segment(
            [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
            egui::Stroke::new(1.0_f32, color),
        );
    }
    response
}

pub struct App {
    shared: Arc<Shared>,
    cmds: Sender<WorkerCmd>,
    worker: Option<JoinHandle<()>>,
    icon: Arc<egui::IconData>,
    elevated: bool,
    recording: bool,
    /// Why the last captured combo was refused (shown while recording).
    record_hint: Option<String>,
    admin_status: Option<String>,
    transfer: Option<transfer::Panel>,
    transfer_win: ChildWindow,
    import_result: Option<Receiver<ImportResult>>,
    autostart_open: bool,
    autostart_sel: AutostartMethod,

    /// One-off note from the startup autostart check (stale path repaired).
    autostart_note: Option<String>,
    autostart_win: ChildWindow,
    advanced_open: bool,
    /// When the reset button was armed, so the "Sure?" state can expire.
    reset_armed: Option<f64>,
    /// The confirmation window is open.
    confirm_open: bool,
    confirm_win: ChildWindow,
    advanced_win: ChildWindow,
    /// The ⋯ menu is drawn in this window as a floating card under the
    /// button (see `menu_popup`).
    menu_open: bool,
    focus_menu: bool,
    /// ⋯ button rect from the previous frame — the menu is anchored to it.
    menu_button_rect: egui::Rect,
    /// Menu card rect from the previous frame, for click-outside tests.
    menu_rect: egui::Rect,
    /// `InputState::time` when the menu was opened, drives the animation.
    menu_opened_at: f64,
    /// Last known focus state of our own window (for the debug log).
    was_focused: bool,
    /// Keys currently held, tracked by the in-window capture poll.
    rec_down: std::collections::HashSet<u32>,
    /// The diagnostics report has been copied at least once.
    diag_copied: bool,
    /// Filled by the thread that builds the diagnostics report.
    report_slot: Arc<std::sync::Mutex<Option<String>>>,
    /// Set while a theme change is fading.
    fade: Option<Fade>,
}

impl App {
    fn new(
        shared: Arc<Shared>,
        cmds: Sender<WorkerCmd>,
        worker: JoinHandle<()>,
        icon: Arc<egui::IconData>,
        start_hidden: bool,
    ) -> Self {
        // Verify the autostart entry at startup: the registry value, the
        // shortcut or the scheduled task outlives the exe it points at, so
        // after an update it can point at an old build or be an empty
        // command left by an earlier version. Repairing it silently would
        // hide the problem, so a note is kept for the Autostart window.
        {
            let method = shared.config.lock().unwrap().autostart;
            if method != AutostartMethod::None {
                let shared = shared.clone();
                shared.autostart_pending.store(true, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _pending = PendingGuard(shared.clone());
                    let state = config::autostart_state(method);
                    crate::diag::log(&format!("autostart check: {state:?}"));
                    if !state.is_broken() {
                        // A stale-but-valid path is reported in the Autostart
                        // window, not rewritten behind the user's back.
                        if state.is_stale_but_valid() {
                            if let Some(note) = state.message() {
                                *shared.autostart_note.lock().unwrap() = Some(note);
                            }
                        }
                        return;
                    }
                    let start_minimized = shared.config.lock().unwrap().start_minimized;
                    // Recreating the logon task needs administrator rights; a
                    // background repair cannot ask for them.
                    let allowed = !method.requires_admin() || elevation::is_elevated();
                    let repaired =
                        allowed && config::apply_autostart(method, start_minimized).is_ok();
                    crate::diag::log(&format!("autostart repair: ok={repaired}"));
                    match (allowed, repaired) {
                        // Nothing was attempted, so this is not a failure - just
                        // something the user has to do.
                        (false, _) => {
                            let note = state
                                .message()
                                .unwrap_or_else(|| "Autostart entry needs attention.".into());
                            *shared.autostart_note.lock().unwrap() =
                                Some(format!("{note} Needs administrator rights to repair."));
                        }
                        (true, true) => {
                            *shared.autostart_note.lock().unwrap() =
                                Some("Autostart entry repaired.".into());
                        }
                        (true, false) => {
                            let note = state
                                .message()
                                .unwrap_or_else(|| "Autostart entry is broken.".into());
                            *shared.autostart_error.lock().unwrap() =
                                Some(format!("{note} Repair failed — re-apply it by hand."));
                        }
                    }
                });
            }
        }

        if start_hidden {
            // The window is created off screen (see `run`), so the frame
            // eframe paints before we can hide it lands where nobody looks.
            // Hiding it natively is the only reliable way: a hidden window
            // gets no further frames, so a viewport command would wait for
            // the next repaint.
            std::thread::spawn(|| {
                let started = std::time::Instant::now();
                for _ in 0..1000 {
                    if crate::winshow::hide_main_window_if_visible() {
                        let at = crate::winshow::main_window_position()
                            .map(|(x, y)| format!("{x},{y}"))
                            .unwrap_or_else(|| "?".into());
                        crate::diag::log(&format!(
                            "startup: window hidden after {} ms (was at {at})",
                            started.elapsed().as_millis()
                        ));
                        // Move it to the middle only after the hide has
                        // settled: ShowWindow is asynchronous when it comes
                        // from another thread, and moving a still-visible
                        // window is exactly what made it flash in the centre.
                        std::thread::sleep(Duration::from_millis(500));
                        crate::winshow::center_main_window();
                        if let Some((x, y)) = crate::winshow::main_window_position() {
                            crate::diag::log(&format!("startup: window moved to {x},{y}"));
                        }
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                crate::diag::log("startup: window never appeared");
            });
        }

        Self {
            shared,
            cmds,
            worker: Some(worker),
            icon,
            elevated: elevation::is_elevated(),
            recording: false,
            record_hint: None,
            admin_status: None,
            transfer: None,
            transfer_win: ChildWindow::default(),
            import_result: None,
            autostart_open: false,
            autostart_sel: AutostartMethod::RegistryRun,

            autostart_note: None,
            autostart_win: ChildWindow::default(),
            advanced_open: false,
            reset_armed: None,
            confirm_open: false,
            confirm_win: ChildWindow::default(),
            advanced_win: ChildWindow::default(),
            menu_open: false,
            focus_menu: false,
            menu_button_rect: egui::Rect::NOTHING,
            menu_rect: egui::Rect::NOTHING,
            menu_opened_at: 0.0,
            was_focused: false,
            rec_down: std::collections::HashSet::new(),
            diag_copied: false,
            report_slot: Arc::new(std::sync::Mutex::new(None)),
            fade: None,
        }
    }

    fn config(&self) -> Config {
        self.shared.config.lock().unwrap().clone()
    }

    fn save_settings(&self, update: impl FnOnce(&Config) -> Config) -> bool {
        let saved = self.shared.update_config(update);
        if let Err(e) = saved.as_ref() {
            crate::diag::log(&format!("settings could not be saved: {e}"));
        }
        self.shared
            .settings_save_failed
            .store(saved.is_err(), Ordering::SeqCst);
        saved.is_ok()
    }

    fn set_hotkey(&self, hotkey: Hotkey) {
        self.save_settings(|cfg| Config {
            hotkey,
            ..cfg.clone()
        });
    }

    fn set_autostart(&mut self, ctx: &egui::Context, method: AutostartMethod) {
        let cfg = self.config();
        self.apply_autostart(ctx, method, cfg.start_minimized);
    }

    fn set_start_minimized(&self, on: bool) {
        if !self.shared.autostart_pending.load(Ordering::SeqCst) {
            self.save_settings(|cfg| Config {
                start_minimized: on,
                ..cfg.clone()
            });
        }
    }

    fn apply_autostart(
        &mut self,
        ctx: &egui::Context,
        method: AutostartMethod,
        start_minimized: bool,
    ) {
        self.start_autostart_update(
            ctx,
            AutostartUpdate {
                previous: self.config().autostart,
                method,
                start_minimized,
            },
            Transfer {
                autostart: Some(method),
                ..Transfer::default()
            },
            false,
        );
    }

    fn set_caps_combo(&self, caps_combo: CapsCombo) {
        self.save_settings(|cfg| Config {
            caps_combo,
            ..cfg.clone()
        });
    }

    fn import_settings(&mut self, ctx: &egui::Context, displayed: &Config, selection: Transfer) {
        if selection == Transfer::default() || self.shared.autostart_pending.load(Ordering::SeqCst)
        {
            return;
        }

        let current = self.config();
        let next = selection.apply(&current);
        let update = AutostartUpdate::between(&current, &next);
        // Keep the Windows confirmation tied to the entry described in the UI.
        if update != AutostartUpdate::between(displayed, &selection.apply(displayed)) {
            if let Some(panel) = &mut self.transfer {
                panel.set_result(Err("Autostart changed. Review the preview again."));
            }
            return;
        }
        let Some(update) = update else {
            let result = if next == current {
                Ok("No changes to import.")
            } else if self.save_settings(|cfg| selection.apply(cfg)) {
                worker::refresh_tray(&self.shared, &self.cmds);
                Ok("Settings imported.")
            } else {
                Err("Could not save settings. No changes were applied.")
            };
            if let Some(panel) = &mut self.transfer {
                panel.set_result(result);
            }
            return;
        };

        self.start_autostart_update(ctx, update, selection, true);
    }

    /// The regular Autostart window and transfer both use this worker. Keep
    /// the proposed settings out of the config until Windows reports success.
    fn start_autostart_update(
        &mut self,
        ctx: &egui::Context,
        update: AutostartUpdate,
        selection: Transfer,
        importing: bool,
    ) {
        if update.requires_task_removal_first() {
            let message = "Turn off the scheduled task before choosing another autostart method.";
            *self.shared.autostart_error.lock().unwrap() = Some(message.into());
            if let Some(panel) = &mut self.transfer {
                panel.set_result(Err(message));
            }
            return;
        }
        if self.shared.autostart_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        self.autostart_note = None;
        *self.shared.autostart_note.lock().unwrap() = None;
        *self.shared.autostart_error.lock().unwrap() = None;
        let shared = self.shared.clone();
        let ctx = ctx.clone();
        let cmds = self.cmds.clone();
        let response = importing.then(|| {
            let (send, receive) = mpsc::channel();
            self.import_result = Some(receive);
            send
        });
        std::thread::spawn(move || {
            let pending = PendingGuard(shared.clone());
            let outcome = elevation::apply_autostart(
                update.method,
                update.start_minimized,
                update.needs_admin(),
            )
            .and_then(|_| {
                // Keep any concurrent edits to fields the user did not select.
                shared
                    .update_config(|cfg| selection.apply(cfg))
                    .map_err(|e| {
                        crate::diag::log(&format!("autostart settings could not be saved: {e}"));
                        "Windows entry changed, but settings could not be saved."
                    })
            });
            let result = match outcome {
                Ok(()) => {
                    shared.settings_save_failed.store(false, Ordering::SeqCst);
                    if selection.enabled.is_some() {
                        worker::refresh_tray(&shared, &cmds);
                    }
                    *shared.autostart_note.lock().unwrap() = Some("Autostart updated.".to_string());
                    Ok("Settings imported.")
                }
                Err(message) => {
                    *shared.autostart_error.lock().unwrap() = Some(message.to_string());
                    Err(message)
                }
            };
            drop(pending);
            if let Some(response) = response {
                let _ = response.send(result);
            }
            ctx.request_repaint();
        });
    }

    fn transfer_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        let builder = self
            .child_builder(ctx, "Import / Export Settings", [340.0, 330.0])
            .with_visible(self.transfer_win.shown);
        let mut action = None;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("settings-transfer-window"),
            builder,
            |ctx, _class| {
                if !self.transfer_win.ready(ctx) {
                    return;
                }
                let pending = self.import_result.is_some();
                let close = ctx.input(|i| i.viewport().close_requested());
                if close {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                if !pending && (close || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
                    action = Some(transfer::Action::Close);
                    return;
                }
                if let Some(panel) = &mut self.transfer {
                    let blocked = self.shared.autostart_pending.load(Ordering::SeqCst);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            action = panel.show(ui, cfg, pending, blocked, self.elevated);
                        });
                    });
                }
            },
        );
        match action {
            Some(transfer::Action::Close) => {
                self.transfer = None;
                self.transfer_win.reset();
            }
            Some(transfer::Action::Apply(selection)) => self.import_settings(ctx, cfg, selection),
            None => {}
        }
    }

    /// Read the physical key state while recording and turn the first
    /// non-modifier press into a hotkey. `GetAsyncKeyState` is global, so
    /// this works regardless of which window the hook can see.
    fn poll_capture(&mut self) {
        let mods = crate::hook::current_modifiers();
        for &vk_code in record_key_list() {
            let down = crate::hook::key_down(vk_code);
            let was = self.rec_down.contains(&vk_code);
            if down && !was {
                self.rec_down.insert(vk_code);
                if vk_code == crate::vk::VK_ESCAPE {
                    self.recording = false;
                    self.record_hint = None;
                    self.shared.capturing.store(false, Ordering::SeqCst);
                    return;
                }
                if crate::vk::is_modifier(vk_code) {
                    continue;
                }
                let hotkey = Hotkey {
                    vk: vk_code,
                    ctrl: mods.ctrl,
                    alt: mods.alt,
                    shift: mods.shift,
                    win: mods.win,
                };
                match hotkey.validate() {
                    Ok(()) => {
                        self.recording = false;
                        self.record_hint = None;
                        self.shared.capturing.store(false, Ordering::SeqCst);
                        self.set_hotkey(hotkey);
                        return;
                    }
                    Err(hint) => {
                        self.record_hint = Some(hint.to_string());
                        return;
                    }
                }
            } else if !down && was {
                self.rec_down.remove(&vk_code);
            }
        }
    }

    fn stop_recording(&mut self) {
        self.shared.capturing.store(false, Ordering::SeqCst);
        self.shared.capture.lock().unwrap().take();
        self.recording = false;
        self.record_hint = None;
        self.rec_down.clear();
    }

    fn quit(&mut self) {
        // Do not tear down the process between changing Windows and saving.
        // Taking the same flag also prevents a new update during shutdown.
        if self.shared.autostart_pending.swap(true, Ordering::SeqCst) {
            self.admin_status = Some("Wait for the Windows update before exiting.".into());
            return;
        }
        let _ = self.cmds.send(WorkerCmd::Shutdown);
        worker::notify(&self.shared);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        std::process::exit(0);
    }

    /// Center a child window builder on the main window.
    fn child_builder(
        &self,
        ctx: &egui::Context,
        title: &str,
        size: [f32; 2],
    ) -> egui::ViewportBuilder {
        let mut builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_icon(self.icon.clone());
        if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
            let c = outer.center();
            builder = builder.with_position(egui::pos2(c.x - size[0] / 2.0, c.y - size[1] / 2.0));
        }
        builder
    }

    /// Ask the one question a reset cannot answer by itself.
    fn confirm_viewport(&mut self, ctx: &egui::Context) {
        let width = 320.0;
        let builder = self
            .child_builder(ctx, "Reset settings", [width, 150.0])
            .with_visible(self.confirm_win.shown);
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("reset-confirm-window"),
            builder,
            |ctx, _class| {
                if !self.confirm_win.ready(ctx) {
                    return;
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.confirm_open = false;
                    self.confirm_win.reset();
                    return;
                }
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(2.0);
                    explanation(ui, "Reset everything to its defaults?");
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            "The hotkey, the caps combo and both switches go back to how \
                             they were on first run.",
                        )
                        .selectable(true),
                    );
                    ui.add_space(8.0);
                    explanation(ui, "Remove the autostart entry as well?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Keep autostart").clicked() {
                            self.reset_settings(ctx, false);
                        }
                        if ui.button("Clear autostart").clicked() {
                            self.reset_settings(ctx, true);
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_open = false;
                            self.confirm_win.reset();
                        }
                    });
                    fit_height(ctx, ui, width);
                });
            },
        );
    }

    /// Put the settings back to their defaults, and make the autostart entry
    /// follow: removed, or rewritten with the default argument list.
    fn reset_settings(&mut self, ctx: &egui::Context, clear_autostart: bool) {
        if self.shared.autostart_pending.load(Ordering::SeqCst) {
            return;
        }
        let original = self.config();
        let method = if clear_autostart {
            AutostartMethod::None
        } else {
            original.autostart
        };
        if !self.save_settings(|cfg| Config {
            autostart: cfg.autostart,
            ..Config::default()
        }) {
            self.confirm_open = false;
            self.confirm_win.reset();
            return;
        }
        worker::refresh_tray(&self.shared, &self.cmds);
        crate::diag::log("settings reset");

        self.confirm_open = false;
        self.confirm_win.reset();
        self.reset_armed = None;
        self.autostart_sel = AutostartMethod::RegistryRun;
        // The keyboard hook reads the configuration on every event, so the
        // default hotkey is live immediately; the entry still has to be
        // rewritten to match.
        if clear_autostart || method != AutostartMethod::None {
            self.apply_autostart(ctx, method, true);
        }
        ctx.request_repaint();
    }

    fn advanced_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        let width = 300.0;
        let builder = self
            .child_builder(ctx, "Advanced settings", [width, 120.0])
            .with_visible(self.advanced_win.shown);
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("advanced-window"),
            builder,
            |ctx, _class| {
                if !self.advanced_win.ready(ctx) {
                    return;
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.advanced_open = false;
                    self.advanced_win.reset();
                    self.reset_armed = None;
                }
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new("Caps Lock toggles with:").selectable(true));
                        egui::ComboBox::from_id_salt("caps-combo")
                            .selected_text(cfg.caps_combo.title())
                            .show_ui(ui, |ui| {
                                for c in CapsCombo::ALL {
                                    if ui
                                        .selectable_label(cfg.caps_combo == c, c.title())
                                        .clicked()
                                    {
                                        self.set_caps_combo(c);
                                    }
                                }
                            });
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);

                    let mut logging = crate::diag::is_enabled();
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(&mut logging, "Debug log (this session only)")
                            .changed()
                        {
                            crate::diag::enable(logging);
                        }
                        // Only useful while there is something in the file.
                        if logging && folder_button(ui).clicked() {
                            if let Some(dir) = crate::diag::log_dir() {
                                crate::winshow::open_folder(&dir);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    if ui.button("Copy diagnostics").clicked() {
                        // Building the report asks the Task Scheduler about the
                        // autostart entry, which takes a few hundred
                        // milliseconds. Do it off the UI thread and copy the
                        // text once it is ready.
                        let slot = self.report_slot.clone();
                        let cfg = cfg.clone();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let text = crate::diag::report(&cfg);
                            *slot.lock().unwrap() = Some(text);
                            ctx.request_repaint();
                        });
                    }
                    if self.diag_copied {
                        ui.add_space(2.0);
                        explanation(ui, "Copied to clipboard.");
                    }

                    ui.add_space(10.0);
                    let now = ctx.input(|i| i.time);
                    let armed = self.reset_armed.is_some_and(|at| now - at < 4.0);
                    if !armed {
                        self.reset_armed = None;
                    }
                    let label = if armed { "Sure?" } else { "Reset to defaults" };
                    if ui.button(label).clicked() {
                        if armed {
                            self.reset_armed = None;
                            self.confirm_open = true;
                        } else {
                            self.reset_armed = Some(now);
                        }
                    }
                    if armed {
                        ui.add_space(2.0);
                        explanation(
                            ui,
                            egui::RichText::new("Click again to continue.")
                                .weak()
                                .size(11.0),
                        );
                    }

                    fit_height(ctx, ui, width);
                });
            },
        );
    }

    fn autostart_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        // Pop next to the main window instead of wherever the WM puts it.
        let width = 320.0;
        let builder = self
            .child_builder(ctx, "Autostart", [width, 160.0])
            .with_visible(self.autostart_win.shown);
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("autostart-window"),
            builder,
            |ctx, _class| {
                if !self.autostart_win.ready(ctx) {
                    return;
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.autostart_open = false;
                    self.autostart_win.reset();
                    // The note is a one-off answer to the last action; keep
                    // it for this visit only.
                    self.autostart_note = None;
                    *self.shared.autostart_note.lock().unwrap() = None;
                }
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add_space(2.0);

                    let sel = if cfg.autostart != AutostartMethod::None {
                        cfg.autostart
                    } else {
                        self.autostart_sel
                    };
                    let mut on = cfg.autostart != AutostartMethod::None;

                    let applying = self.shared.autostart_pending.load(Ordering::SeqCst);
                    ui.add_enabled_ui(!applying, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Autostart");
                            if toggle_ui(ui, &mut on).changed() {
                                self.set_autostart(
                                    ctx,
                                    if on { sel } else { AutostartMethod::None },
                                );
                            }
                        });

                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label("Method:");
                            // Always enabled: pick the method first, then flip
                            // the toggle — or switch methods while already on.
                            egui::ComboBox::from_id_salt("autostart-method")
                                .selected_text(sel.title())
                                .show_ui(ui, |ui| {
                                    for m in AutostartMethod::ALL {
                                        let label = if m.requires_admin() {
                                            format!("{} (recommended)", m.title())
                                        } else {
                                            m.title().to_string()
                                        };
                                        if ui.selectable_label(sel == m, label).clicked() {
                                            self.autostart_sel = m;
                                            if on {
                                                self.set_autostart(ctx, m);
                                            }
                                        }
                                    }
                                });
                        });

                        ui.add_space(8.0);
                        let mut minimized = cfg.start_minimized;
                        if ui
                            .checkbox(&mut minimized, "Start minimized in the tray")
                            .changed()
                        {
                            self.set_start_minimized(minimized);
                        }
                    });

                    // What Windows will actually run. The autostart questions
                    // that took the longest to answer were always about this
                    // line, so it is on screen instead of in the docs.
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Starts:").weak().size(11.0));
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(crate::config::command_preview(
                                cfg.start_minimized,
                            ))
                            .monospace()
                            .size(10.5),
                        )
                        .wrap()
                        .selectable(true),
                    );

                    // Registry and Startup-folder entries run with the normal
                    // user token: only the logon task can start elevated, and
                    // only it does so without a UAC prompt.
                    if sel != AutostartMethod::None && !sel.requires_admin() {
                        ui.add_space(8.0);
                        colored_explanation(
                            ui,
                            warn_color(ui),
                            "Starts without administrator rights. The scheduled task is the only \
                             method that starts elevated, and it does so without a UAC prompt.",
                        );
                    }

                    if self.shared.autostart_pending.load(Ordering::SeqCst) {
                        ui.add_space(6.0);
                        let needs_uac = sel.requires_admin() && !elevation::is_elevated();
                        colored_explanation(
                            ui,
                            quiet_color(ui),
                            if needs_uac {
                                "Waiting for the UAC prompt…"
                            } else {
                                "Applying…"
                            },
                        );
                    }
                    if let Some(note) = &self.autostart_note {
                        ui.add_space(6.0);
                        colored_explanation(ui, warn_color(ui), note.as_str());
                    }
                    if let Some(err) = self.shared.autostart_error.lock().unwrap().as_deref() {
                        ui.add_space(6.0);
                        colored_explanation(ui, error_color(ui), err);
                    }
                    fit_height(ctx, ui, width);
                });
            },
        );
    }

    /// The ⋯ menu: a card under the button, drawn inside this window.
    ///
    /// `popup_below_widget` (the first attempt) sizes a popup to the width
    /// of the widget it hangs off; the "…" button is ~24 pt, so every label
    /// was squeezed into a column of single letters. The width is now
    /// measured from the labels themselves, so nothing wraps. The card fades
    /// in (egui's own `Area` fade) and slides up into place — no extra OS
    /// window, so nothing flashes or jumps on the way in.
    fn menu_popup(&mut self, ctx: &egui::Context) {
        let font = menu_font();
        let text_w = ctx.fonts(|f| {
            MENU_ITEMS
                .iter()
                .map(|(_, label)| {
                    f.layout_no_wrap((*label).to_owned(), font.clone(), egui::Color32::WHITE)
                        .size()
                        .x
                })
                .fold(0.0_f32, f32::max)
        });
        let content_w = (MENU_TEXT_LEFT + text_w + 14.0).max(112.0).round();

        let frame = egui::Frame::popup(&ctx.style());
        let pad = frame.total_margin().sum().x;

        // Slide: the card starts a few points lower and eases up under the
        // button, in step with the fade `Area` applies on its first frame.
        let anim = ctx.style().animation_time as f64;
        let t = (((ctx.input(|i| i.time) - self.menu_opened_at) / anim.max(0.001)) as f32)
            .clamp(0.0, 1.0);
        if t < 1.0 {
            ctx.request_repaint();
        }
        let ease = 1.0 - (1.0 - t).powi(3);
        let anchor = self.menu_button_rect;
        let pos = egui::pos2(
            anchor.right() - (content_w + pad),
            anchor.bottom() + 2.0 + (1.0 - ease) * MENU_SLIDE,
        );

        let mut chosen = None;
        let focus_menu = std::mem::take(&mut self.focus_menu);
        let area = egui::Area::new(egui::Id::new("rasklad-main-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .movable(false)
            .interactable(true);

        let shown = area.show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(content_w);
                ui.spacing_mut().item_spacing.y = 0.0;
                let text_color = ui.visuals().text_color();
                let hot_color = ui.visuals().strong_text_color();
                let hover_fill = ui.visuals().widgets.hovered.weak_bg_fill;
                let sep_color = ui.visuals().window_stroke().color.gamma_multiply(0.7);

                for (action, label) in MENU_ITEMS {
                    if action == MenuAction::Exit {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(content_w, MENU_SEP_H),
                            egui::Sense::hover(),
                        );
                        let y = rect.center().y;
                        ui.painter().line_segment(
                            [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                            egui::Stroke::new(1.0_f32, sep_color),
                        );
                    }

                    let (rect, resp) = ui.allocate_exact_size(
                        egui::vec2(content_w, MENU_ITEM_H),
                        egui::Sense::click(),
                    );
                    if focus_menu && action == MENU_ITEMS[0].0 {
                        resp.request_focus();
                    }
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                    });
                    let hot = resp.hovered() || resp.has_focus();
                    if hot {
                        ui.painter().rect_filled(rect, 4.0, hover_fill);
                    }
                    ui.painter().text(
                        egui::pos2(rect.left() + MENU_TEXT_LEFT, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        label,
                        font.clone(),
                        if hot { hot_color } else { text_color },
                    );
                    if resp.clicked() {
                        chosen = Some(action);
                    }
                    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
            });
        });

        self.menu_rect = shown.response.rect;

        if let Some(action) = chosen {
            ctx.request_repaint();
            self.menu_open = false;
            match action {
                MenuAction::Transfer => {
                    self.stop_recording();
                    self.transfer.get_or_insert_with(transfer::Panel::default);
                }
                MenuAction::Autostart => self.autostart_open = true,
                MenuAction::Advanced => self.advanced_open = true,
                MenuAction::Exit => self.quit(),
            }
        }
    }

    /// Esc, a click outside the button/menu, or the window losing focus
    /// closes the menu.
    fn dismiss_menu(&mut self, ctx: &egui::Context) {
        if !self.menu_open {
            return;
        }
        let inside = self.menu_button_rect.union(self.menu_rect).expand(4.0);
        let clicked_outside = ctx.input(|i| i.pointer.any_pressed())
            && ctx
                .input(|i| i.pointer.interact_pos())
                .is_none_or(|p| !inside.contains(p));
        let lost_focus = ctx.input(|i| i.viewport().focused) == Some(false);
        if clicked_outside || lost_focus || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.menu_open = false;
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(result) = self.import_result.as_ref() {
            let result = match result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => {
                    Some(Err("Could not finish the Windows update."))
                }
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.import_result = None;
                if let Some(panel) = &mut self.transfer {
                    panel.set_result(result);
                }
            }
        }

        // Hotkey capture finished in the hook.
        let capture = self.shared.capture.lock().unwrap().take();
        if let Some(res) = capture.filter(|_| self.recording && self.transfer.is_none()) {
            match res {
                CaptureResult::Captured(hk) => {
                    self.recording = false;
                    self.record_hint = None;
                    self.set_hotkey(hk);
                }
                CaptureResult::Cancelled => {
                    self.recording = false;
                    self.record_hint = None;
                }
                // Not a usable hotkey: keep recording, just explain why.
                CaptureResult::Rejected(hint) => {
                    self.record_hint = Some(hint.to_string());
                }
            }
        }

        if self.autostart_note.is_none() {
            if let Some(note) = self.shared.autostart_note.lock().unwrap().take() {
                self.autostart_note = Some(note);
            }
        }

        // Window close button hides to tray instead of exiting.
        // Windows said the theme or the accent changed.
        if self.shared.theme_dirty.swap(false, Ordering::SeqCst) {
            let to = crate::theme::current();
            if crate::winshow::animations_enabled() {
                self.fade = Some(Fade {
                    from: ctx.style().visuals.clone(),
                    to,
                    started: ctx.input(|i| i.time),
                });
            } else {
                self.fade = None;
                ctx.set_visuals(to);
            }
        }
        // Advance a running fade; at the end the blend equals the new palette.
        if let Some(fade) = self.fade.take() {
            let elapsed = ctx.input(|i| i.time) - fade.started;
            let t = (elapsed / crate::theme::FADE_SECONDS) as f32;
            ctx.set_visuals(crate::theme::lerp(
                &fade.from,
                &fade.to,
                crate::theme::ease(t),
            ));
            if t < 1.0 {
                ctx.request_repaint();
                self.fade = Some(fade);
            }
        }

        // The diagnostics report is built on a worker thread; copy it here,
        // where the egui output is actually collected.
        if let Some(text) = self.report_slot.lock().unwrap().take() {
            ctx.copy_text(text);
            self.diag_copied = true;
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.menu_open = false;
        }

        self.dismiss_menu(ctx);

        // Hotkey capture also runs here, not only in the hook: the global
        // hook is not called for keystrokes aimed at our own window on this
        // machine, and recording is always done in this window.
        if self.recording && self.transfer.is_none() {
            ctx.request_repaint_after(Duration::from_millis(16));
            self.poll_capture();
        }

        // Log focus transitions: the hook not seeing keys while our own
        // window is focused is the one thing that needs a trace.
        let focused = ctx.input(|i| i.viewport().focused) == Some(true);
        if focused != self.was_focused {
            self.was_focused = focused;
            crate::diag::log(&format!("window focused={focused}"));
        }

        let cfg = self.config();

        egui::CentralPanel::default().show(ctx, |ui| {
            // No in-window title — the title bar already says "Rasklad".
            // The settings button shares the subtitle row.
            ui.horizontal(|ui| {
                ui.add(egui::Label::new("Switch keyboard layout with a hotkey.").selectable(true));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // The menu is drawn by `menu_popup` — a measured width,
                    // so labels never wrap, and anchored to this button.
                    let resp = ui.button("Settings").on_hover_text("Settings menu");
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Settings menu")
                    });
                    self.menu_button_rect = resp.rect;
                    if resp.clicked() {
                        if self.menu_open {
                            self.menu_open = false;
                        } else {
                            self.menu_open = true;
                            self.focus_menu = true;
                            self.menu_opened_at = ctx.input(|i| i.time);
                        }
                    }
                });
            });
            ui.add_space(8.0);

            let mut enabled = cfg.enabled;
            ui.horizontal(|ui| {
                if toggle_ui(ui, &mut enabled).changed()
                    && !worker::set_enabled(&self.shared, &self.cmds, enabled)
                {
                    enabled = cfg.enabled;
                    ctx.request_repaint();
                }
                ui.label(if enabled { "Enabled" } else { "Disabled" });
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Hotkey:");
                ui.monospace(cfg.hotkey.display());
                if self.recording {
                    explanation(ui, "press keys…");
                    if ui.button("Cancel").clicked() {
                        self.recording = false;
                        self.record_hint = None;
                        self.shared.capturing.store(false, Ordering::SeqCst);
                    }
                } else {
                    if ui
                        .add_enabled(self.transfer.is_none(), egui::Button::new("Record"))
                        .clicked()
                    {
                        self.stop_recording();
                        self.recording = true;
                        self.record_hint = None;
                        // Seed with keys already held so a modifier that was
                        // down before recording is not treated as a press.
                        self.rec_down = record_key_list()
                            .iter()
                            .copied()
                            .filter(|&vk| crate::hook::key_down(vk))
                            .collect();
                        self.shared.capturing.store(true, Ordering::SeqCst);
                    }
                    if ui.button("Reset").clicked() {
                        self.set_hotkey(Hotkey::default());
                    }
                }
            });
            if self.recording {
                if let Some(hint) = &self.record_hint {
                    ui.add_space(2.0);
                    colored_explanation(ui, warn_color(ui), hint.as_str());
                }
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(4.0);
            ui.add(egui::Label::new("Lives in the system tray.").selectable(true));
            if !self.elevated {
                ui.add(
                    egui::Label::new("Not running as administrator — layout switching")
                        .selectable(true),
                );
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new("won't work in elevated windows.").selectable(true));
                    if !self.shared.autostart_pending.load(Ordering::SeqCst)
                        && link_label(ui, "relaunch as admin").clicked()
                    {
                        if elevation::relaunch_elevated() {
                            self.quit();
                        } else {
                            self.admin_status = Some(
                                "relaunch failed — UAC prompt was declined or blocked".to_string(),
                            );
                        }
                    }
                });
            }
            if let Some(err) = &self.admin_status {
                colored_explanation(ui, error_color(ui), err.as_str());
            }

            if self.shared.settings_save_failed.load(Ordering::SeqCst) {
                colored_explanation(ui, error_color(ui), "Settings were not saved.");
                fit_height(ctx, ui, 340.0);
            }

            // Version in the corner: painted, not laid out, so it costs no
            // height and cannot be selected. It sits in the panel margin,
            // clear of the text above it.
            let corner = ui.max_rect().right_bottom() + egui::vec2(6.0, 5.0);
            ui.painter().text(
                corner,
                egui::Align2::RIGHT_BOTTOM,
                concat!("v", env!("CARGO_PKG_VERSION")),
                egui::FontId::proportional(10.0),
                ui.visuals().weak_text_color(),
            );
        });

        if self.transfer.is_some() {
            self.transfer_viewport(ctx, &cfg);
        }
        if self.autostart_open {
            self.autostart_viewport(ctx, &cfg);
        }
        if self.advanced_open {
            self.advanced_viewport(ctx, &cfg);
        }
        if self.confirm_open {
            self.confirm_viewport(ctx);
        }
        if self.menu_open {
            self.menu_popup(ctx);
        }

        // Repaint periodically so capture results and toggle state stay
        // fresh; tray/menu events additionally trigger request_repaint().
        ctx.request_repaint_after(Duration::from_millis(200));
    }
}

/// Drains tray-icon, tray-menu and second-instance events and reacts
/// immediately. Besides egui viewport commands it also raises the native
/// window directly — Windows refuses SetForegroundWindow to background
/// processes, so without this the window only flashes on the taskbar.
fn spawn_events(
    ctx: egui::Context,
    shared: Arc<Shared>,
    cmds: Sender<WorkerCmd>,
    show_event: usize,
) {
    // Used by the menu and by `--reset`, which asks through a named event.
    let shutdown = |cmds: &Sender<WorkerCmd>, shared: &Shared| {
        if shared.autostart_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = cmds.send(WorkerCmd::Shutdown);
        worker::notify(shared);
        // Give the worker a moment to unhook and drop the tray icon before
        // the process dies.
        std::thread::sleep(Duration::from_millis(250));
        std::process::exit(0);
    };
    // SYNCHRONIZE: the crate only exposes it as a file access right, so the
    // bit is spelled out here.
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let quit_event = unsafe {
        windows::Win32::System::Threading::OpenEventW(
            windows::Win32::System::Threading::EVENT_MODIFY_STATE
                | windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS(SYNCHRONIZE),
            false,
            windows::core::w!("rasklad-quit"),
        )
        .ok()
    }
    // Raw handles are not `Send`; the events thread rebuilds it, the same way
    // it does with the show event.
    .map_or(0, |handle| handle.0 as usize);

    let show = |ctx: &egui::Context| {
        // A --minimized start parks the window outside the screen.
        crate::winshow::ensure_on_screen();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        winshow::raise_main_window();
    };
    std::thread::spawn(move || loop {
        let show_event = HANDLE(show_event as *mut _);
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            match ev {
                // Toggle on release only: the press would otherwise undo it.
                TrayIconEvent::Click {
                    button: MouseButton::Middle,
                    button_state: MouseButtonState::Up,
                    ..
                } => {
                    let on = !shared.config.lock().unwrap().enabled;
                    worker::set_enabled(&shared, &cmds, on);
                    ctx.request_repaint();
                }
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => show(&ctx),
                _ => {}
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            match ev.id.0.as_str() {
                // The same thing a left click does, spelled out: opening the
                // window from the menu is not something to guess at.
                menu_id::SETTINGS => show(&ctx),
                menu_id::ENABLED => {
                    let on = !shared.config.lock().unwrap().enabled;
                    worker::set_enabled(&shared, &cmds, on);
                    ctx.request_repaint();
                }
                menu_id::QUIT => shutdown(&cmds, &shared),
                _ => {}
            }
        }
        if quit_event != 0 {
            let event = HANDLE(quit_event as *mut _);
            if unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0 {
                let _ = unsafe { ResetEvent(event) };
                crate::diag::log("quit requested from another process");
                shutdown(&cmds, &shared);
            }
        }
        // The watcher window runs on the worker thread and only sets a flag;
        // this loop is what turns it into a repaint.
        if shared.theme_dirty.load(Ordering::SeqCst) {
            ctx.request_repaint();
        }
        unsafe {
            if WaitForSingleObject(show_event, 0) == WAIT_OBJECT_0 {
                let _ = ResetEvent(show_event);
                show(&ctx);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    });
}

pub fn run(
    shared: Arc<Shared>,
    cmds: Sender<WorkerCmd>,
    worker: JoinHandle<()>,
    show_event: HANDLE,
    visible: bool,
) {
    // Window/taskbar icon: 64px stays sharp on scaled displays and
    // Windows derives the 16px title-bar icon from it.
    let (rgba, w, h) = assets::icon_rgba(64);
    let icon = Arc::new(egui::IconData {
        rgba,
        width: w,
        height: h,
    });

    // The admin warning takes ~60px at the bottom — don't reserve it
    // when running elevated.
    let height = if elevation::is_elevated() {
        140.0
    } else {
        200.0
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Rasklad")
        .with_inner_size([340.0, height])
        .with_resizable(false)
        .with_maximize_button(false)
        .with_visible(visible)
        .with_icon(icon.clone());
    if !visible {
        // eframe paints one frame before we can hide the window. Park it far
        // outside the screen so that frame lands where nobody looks; it is
        // moved to the centre right after being hidden.
        viewport = viewport.with_position(egui::pos2(-32_000.0, -32_000.0));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let app_cmds = cmds.clone();
    let _ = eframe::run_native(
        "Rasklad",
        options,
        Box::new(move |cc| {
            // Only explanatory text is selectable; button/field labels aren't.
            cc.egui_ctx
                .style_mut(|s| s.interaction.selectable_labels = false);
            // Follow the Windows theme, and its accent colour with it.
            cc.egui_ctx.set_visuals(crate::theme::current());
            spawn_events(
                cc.egui_ctx.clone(),
                shared.clone(),
                app_cmds,
                show_event.0 as usize,
            );
            Ok(Box::new(App::new(shared, cmds, worker, icon, !visible)))
        }),
    );
}

/// Virtual keys polled while recording a hotkey. Covers letters, digits,
/// function keys, navigation/editing keys, numpad, punctuation, media and
/// the modifiers themselves (tracked, never used as the main key).
fn record_key_list() -> &'static [u32] {
    use std::sync::OnceLock;
    static KEYS: OnceLock<Vec<u32>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut v = vec![
            0x08, 0x09, 0x0D, 0x13, 0x14, 0x1B, 0x20, 0x2C, 0x2D, 0x2E, 0x90, 0x91,
        ];
        v.extend(0x21..=0x28); // PgUp..Down, arrows
        v.extend(0x30..=0x39); // digits
        v.extend(0x41..=0x5A); // letters
        v.extend(0x5B..=0x5D); // Win, Win, Menu
        v.extend(0x60..=0x6F); // numpad
        v.extend(0x70..=0x87); // F1..F24
        v.extend(0xA0..=0xA5); // L/R shift, ctrl, alt
        v.extend(0xBA..=0xC0); // ; = , - . / ~
        v.extend(0xDB..=0xDE); // [ \\ ] '
        v
    })
}
