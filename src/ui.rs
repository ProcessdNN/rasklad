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
use crate::config::{self, Accent, AccentColor, AutostartMethod, CapsCombo, Config, Surface};
use crate::elevation;
use crate::hotkey::Hotkey;
use crate::settings_transfer::{AutostartUpdate, Transfer};
use crate::shared::{CaptureResult, Shared};
use crate::startup::{Action as StartupAction, AdminPreference, Answer};
use crate::winshow;
use crate::worker::{self, menu_id, WorkerCmd};

mod accent_picker;
mod child_window;
mod layout;
mod title_bar;
mod transfer;

use child_window::ChildWindow;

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
        let (fill, stroke) = crate::theme::switch_thumb(ui.visuals(), &visuals);
        ui.painter().circle(center, 0.75 * radius, fill, stroke);
    }
    response
}

fn palette_row<T: Copy + PartialEq, const N: usize>(
    ui: &mut egui::Ui,
    label: &str,
    current: T,
    choices: [T; N],
    name: fn(T) -> &'static str,
    color: egui::Color32,
    edit_label: &'static str,
) -> (Option<T>, bool) {
    ui.horizontal_wrapped(|ui| {
        let label_id = explanation(ui, label).id;
        let mut picked = None;
        egui::ComboBox::from_id_salt(label)
            .width(86.0)
            .selected_text(name(current))
            .show_ui(ui, |ui| {
                for choice in choices {
                    if ui
                        .selectable_label(current == choice, name(choice))
                        .clicked()
                    {
                        picked = Some(choice);
                    }
                }
            })
            .response
            .labelled_by(label_id);
        let edit = accent_picker::edit_button_for(ui, color, edit_label).clicked();
        (picked, edit)
    })
    .inner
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
    (MenuAction::Autostart, "Autostart"),
    (MenuAction::Advanced, "Settings"),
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

/// Reapply a title color once a newly created native child can be shown.
fn ready_child(
    window: &mut ChildWindow,
    ctx: &egui::Context,
    captions: &mut crate::caption::Native,
) -> bool {
    let was_shown = window.shown;
    let ready = window.ready(ctx);
    if ready && !was_shown {
        captions.windows_changed();
    }
    ready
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

fn warn_color(ui: &egui::Ui) -> egui::Color32 {
    let v = ui.visuals();
    let color = if v.dark_mode {
        egui::Color32::from_rgb(240, 180, 90)
    } else {
        egui::Color32::from_rgb(145, 90, 0)
    };
    crate::theme::make_readable(color, v.panel_fill, 4.5)
}

fn error_color(ui: &egui::Ui) -> egui::Color32 {
    let v = ui.visuals();
    let color = if v.dark_mode {
        egui::Color32::LIGHT_RED
    } else {
        egui::Color32::from_rgb(170, 30, 30)
    };
    crate::theme::make_readable(color, v.panel_fill, 4.5)
}

fn quiet_color(ui: &egui::Ui) -> egui::Color32 {
    crate::theme::quiet_text(ui.visuals())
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
    startup_remember: Option<bool>,
    transfer: Option<transfer::Panel>,
    transfer_win: ChildWindow,
    import_result: Option<Receiver<ImportResult>>,
    autostart_open: bool,
    autostart_sel: AutostartMethod,

    /// One-off note from the startup autostart check (stale path repaired).
    autostart_note: Option<String>,
    autostart_win: ChildWindow,
    advanced_open: bool,
    system_colors: crate::theme::SystemColors,
    accent_picker: Option<accent_picker::Picker>,
    accent_win: ChildWindow,
    title_draft: Option<config::TitleBar>,
    title_win: ChildWindow,
    captions: crate::caption::Native,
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
        startup: StartupAction,
        system_colors: crate::theme::SystemColors,
    ) -> Self {
        crate::raw_keyboard::release_winit_keyboard();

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
            startup_remember: (startup == StartupAction::ShowPrompt).then_some(false),
            admin_status: match startup {
                StartupAction::ApprovalFailed(error) => Some(error),
                _ => None,
            },
            transfer: None,
            transfer_win: ChildWindow::default(),
            import_result: None,
            autostart_open: false,
            autostart_sel: AutostartMethod::RegistryRun,

            autostart_note: None,
            autostart_win: ChildWindow::default(),
            advanced_open: false,
            system_colors,
            accent_picker: None,
            accent_win: ChildWindow::default(),
            title_draft: None,
            title_win: ChildWindow::default(),
            captions: crate::caption::Native::default(),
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
        let builder = self.child_builder(
            ctx,
            "Import / Export Settings",
            [340.0, 330.0],
            self.transfer_win.shown,
        );
        let mut action = None;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("settings-transfer-window"),
            builder,
            |ctx, _class| {
                if !ready_child(&mut self.transfer_win, ctx, &mut self.captions) {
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
                    layout::panel(ctx, |ui| {
                        action = panel.show(ui, cfg, pending, blocked, self.elevated);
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
                    self.stop_recording();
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
                        self.stop_recording();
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
        self.shared.recording.stop();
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

    /// Center a child when it opens, then leave both windows free to move.
    fn child_builder(
        &self,
        ctx: &egui::Context,
        title: &str,
        size: [f32; 2],
        shown: bool,
    ) -> egui::ViewportBuilder {
        let builder = layout::viewport(size)
            .with_visible(shown)
            .with_title(title)
            .with_icon(self.icon.clone());
        if !shown {
            if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                let center = outer.center();
                return builder.with_position(center - egui::Vec2::from(size) / 2.0);
            }
        }
        builder
    }

    /// Ask the one question a reset cannot answer by itself.
    fn confirm_viewport(&mut self, ctx: &egui::Context) {
        let builder = self.child_builder(
            ctx,
            "Reset settings",
            [320.0, 165.0],
            self.confirm_win.shown,
        );
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("reset-confirm-window"),
            builder,
            |ctx, _class| {
                if !ready_child(&mut self.confirm_win, ctx, &mut self.captions) {
                    return;
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.confirm_open = false;
                    self.confirm_win.reset();
                    return;
                }
                layout::panel(ctx, |ui| {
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
                    ui.horizontal_wrapped(|ui| {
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
        self.shared.theme_dirty.store(true, Ordering::SeqCst);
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

    fn startup_prompt(&mut self, ctx: &egui::Context) {
        let Some(mut remember) = self.startup_remember else {
            return;
        };
        let mut answer = None;
        if ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            answer = Some(Answer::Dismiss);
        } else {
            layout::panel(ctx, |ui| {
                ui.add_space(4.0);
                explanation(ui, "Run Rasklad as administrator?");
                explanation(
                    ui,
                    "This lets the hotkey work in administrator windows. Windows may ask for approval.",
                );
                ui.add_space(4.0);
                ui.checkbox(&mut remember, "Don't ask again");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let busy = self.shared.autostart_pending.load(Ordering::SeqCst);
                    if ui.add_enabled(!busy, egui::Button::new("Yes")).clicked() {
                        answer = Some(Answer::Yes);
                    }
                    if ui.button("No").clicked() {
                        answer = Some(Answer::No);
                    }
                });
            });
        }
        let Some(answer) = answer else {
            self.startup_remember = Some(remember);
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        };

        self.startup_remember = None;
        let (request, preference) = answer.decision(remember);
        let result = request.then(elevation::relaunch_elevated);
        if let Some(preference) = preference.filter(|_| !matches!(result, Some(Err(_)))) {
            self.save_settings(|cfg| Config {
                startup_admin: preference,
                ..cfg.clone()
            });
        }
        match result {
            Some(Ok(())) => self.quit(),
            Some(Err(error)) => self.admin_status = Some(error),
            None => {}
        }

        layout::finish_startup_prompt(ctx);
        ctx.request_repaint();
    }

    fn save_palette(&self, ctx: &egui::Context, update: impl FnOnce(&Config) -> Config) -> bool {
        let saved = self.save_settings(update);
        if saved {
            self.shared.theme_dirty.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        }
        saved
    }

    fn open_picker(&mut self, kind: accent_picker::Kind, color: AccentColor) {
        if self
            .accent_picker
            .as_ref()
            .is_some_and(|p| p.kind() == kind)
        {
            self.accent_win.request_focus();
            return;
        }
        self.accent_picker = Some(accent_picker::Picker::new(kind, color));
        self.accent_win.reset();
    }

    fn accent_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        use accent_picker::{Action, Kind};
        let Some(kind) = self.accent_picker.as_ref().map(|p| p.kind()) else {
            return;
        };
        let title = match kind {
            Kind::Accent => "Custom accent",
            Kind::Surface => "Custom background",
        };
        let builder = self.child_builder(ctx, title, [320.0, 375.0], self.accent_win.shown);
        let mut action = None;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("custom-color-window"),
            builder,
            |ctx, _class| {
                if !ready_child(&mut self.accent_win, ctx, &mut self.captions) {
                    return;
                }
                if ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape))
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    action = Some(Action::Cancel);
                    return;
                }
                if let Some(picker) = &mut self.accent_picker {
                    let visuals = picker.visuals(cfg, self.system_colors);
                    layout::panel_with_visuals(ctx, &visuals, |ui| {
                        action = picker.show(ui);
                        if self.shared.settings_save_failed.load(Ordering::SeqCst) {
                            accent_picker::selectable_hint(
                                ui,
                                "Settings were not saved.",
                                Some(error_color(ui)),
                            );
                        }
                    });
                    picker.paint_border(ctx, &visuals);
                }
            },
        );
        let close = match action {
            Some(Action::Apply(color)) => self.save_palette(ctx, |cfg| match kind {
                Kind::Accent => Config {
                    accent: Accent::Custom,
                    custom_accent: Some(color),
                    ..cfg.clone()
                },
                Kind::Surface => Config {
                    surface: Surface::Custom,
                    custom_surface: Some(color),
                    ..cfg.clone()
                },
            }),
            Some(Action::Cancel) => true,
            None => false,
        };
        if close {
            self.accent_picker = None;
            self.accent_win.reset();
        }
    }

    fn palette_controls(&mut self, ui: &mut egui::Ui, cfg: &Config) {
        use accent_picker::Kind;
        let system = self.system_colors;
        let accent = crate::theme::accent_color(cfg.accent, cfg.custom_accent, system);
        let swatch = |c: egui::Color32| AccentColor([c.r(), c.g(), c.b()]);
        let accent = accent.unwrap_or_else(|| swatch(ui.visuals().selection.bg_fill));
        let render = |AccentColor([r, g, b])| egui::Color32::from_rgb(r, g, b);
        let (choice, edit) = palette_row(
            ui,
            "Accent:",
            cfg.accent,
            Accent::ALL,
            Accent::label,
            render(accent),
            "Edit custom accent",
        );
        if edit || (choice == Some(Accent::Custom) && cfg.custom_accent.is_none()) {
            self.open_picker(Kind::Accent, cfg.custom_accent.unwrap_or(accent));
        } else if let Some(preset) = choice.filter(|p| *p != cfg.accent) {
            if self.save_palette(ui.ctx(), |cfg| Config {
                accent: preset,
                ..cfg.clone()
            }) && self
                .accent_picker
                .as_ref()
                .is_some_and(|p| p.kind() == Kind::Accent)
            {
                self.accent_picker = None;
                self.accent_win.reset();
            }
        }

        let panel = crate::theme::surface_color(cfg, system);
        let (choice, edit) = palette_row(
            ui,
            "Background:",
            cfg.surface,
            Surface::ALL,
            Surface::label,
            panel,
            "Edit custom background",
        );
        if edit || (choice == Some(Surface::Custom) && cfg.custom_surface.is_none()) {
            self.open_picker(
                Kind::Surface,
                cfg.custom_surface.unwrap_or_else(|| swatch(panel)),
            );
        } else if let Some(preset) = choice.filter(|p| *p != cfg.surface) {
            if self.save_palette(ui.ctx(), |cfg| Config {
                surface: preset,
                ..cfg.clone()
            }) && self
                .accent_picker
                .as_ref()
                .is_some_and(|p| p.kind() == Kind::Surface)
            {
                self.accent_picker = None;
                self.accent_win.reset();
            }
        }

        if ui.button("Title bar color…").clicked() {
            if self.title_draft.is_none() {
                self.title_draft = Some(cfg.title_bar);
                self.title_win.reset();
            } else {
                self.title_win.request_focus();
            }
        }
    }

    fn advanced_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        let builder = self.child_builder(
            ctx,
            "Advanced settings",
            layout::ADVANCED_SIZE,
            self.advanced_win.shown,
        );
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("advanced-window"),
            builder,
            |ctx, _class| {
                if !ready_child(&mut self.advanced_win, ctx, &mut self.captions) {
                    return;
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.advanced_open = false;
                    self.title_draft = None;
                    self.title_win.reset();
                    self.advanced_win.reset();
                    self.accent_picker = None;
                    self.accent_win.reset();
                    self.reset_armed = None;
                }
                layout::panel(ctx, |ui| {
                    ui.add_space(2.0);
                    layout::choice(
                        ui,
                        "caps-combo",
                        "Caps Lock toggles with:",
                        cfg.caps_combo.title(),
                        |ui| {
                            for c in CapsCombo::ALL {
                                if ui
                                    .selectable_label(cfg.caps_combo == c, c.title())
                                    .clicked()
                                {
                                    self.set_caps_combo(c);
                                }
                            }
                        },
                    );

                    ui.add_space(8.0);
                    self.palette_controls(ui, cfg);

                    ui.add_space(8.0);
                    let mut preference = cfg.startup_admin;
                    layout::choice(
                        ui,
                        "startup-admin",
                        "Administrator on launch:",
                        preference.label(),
                        |ui| {
                            for choice in AdminPreference::ALL {
                                ui.selectable_value(&mut preference, choice, choice.label());
                            }
                        },
                    );
                    if preference != cfg.startup_admin {
                        self.save_settings(|cfg| Config {
                            startup_admin: preference,
                            ..cfg.clone()
                        });
                    }
                    explanation(
                        ui,
                        "Applies when you open Rasklad yourself. Windows may ask for approval.",
                    );

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);

                    let mut logging = crate::diag::is_enabled();
                    ui.horizontal_wrapped(|ui| {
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
                });
            },
        );
    }

    fn autostart_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        // Pop next to the main window instead of wherever the WM puts it.
        let builder =
            self.child_builder(ctx, "Autostart", [340.0, 225.0], self.autostart_win.shown);
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("autostart-window"),
            builder,
            |ctx, _class| {
                if !ready_child(&mut self.autostart_win, ctx, &mut self.captions) {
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
                layout::panel(ctx, |ui| {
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
                        // The method can be selected before turning autostart on.
                        layout::choice(ui, "autostart-method", "Method:", sel.title(), |ui| {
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
                let hot_color = ui.visuals().widgets.hovered.fg_stroke.color;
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
                    if self.transfer.is_some() {
                        self.transfer_win.request_focus();
                    } else {
                        self.stop_recording();
                        self.transfer = Some(transfer::Panel::default());
                    }
                }
                MenuAction::Autostart => {
                    if self.autostart_open {
                        self.autostart_win.request_focus();
                    }
                    self.autostart_open = true;
                }
                MenuAction::Advanced => {
                    if self.advanced_open {
                        self.advanced_win.request_focus();
                    }
                    self.advanced_open = true;
                }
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
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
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
        let capture = self.shared.recording.take();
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
            let cfg = self.config();
            self.system_colors = crate::theme::SystemColors::read();
            self.captions.system_changed();
            let to = crate::theme::preview(&cfg, None, None, self.system_colors);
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

        if self.startup_remember.is_some() {
            self.sync_title_bars(ctx, frame, &self.config());
            self.startup_prompt(ctx);
            return;
        }

        // The diagnostics report is built on a worker thread; copy it here,
        // where the egui output is actually collected.
        if let Some(text) = self.report_slot.lock().unwrap().take() {
            ctx.copy_text(text);
            self.diag_copied = true;
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.stop_recording();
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

        layout::main_panel(ctx, |ui| {
            // No in-window title — the title bar already says "Rasklad".
            // The settings button shares the subtitle row.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let resp = layout::settings_button(ui);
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
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new("Switch keyboard layout with a hotkey.")
                                .wrap()
                                .selectable(true),
                        );
                    });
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
            ui.horizontal_wrapped(|ui| {
                ui.label("Hotkey:");
                ui.monospace(cfg.hotkey.display());
                if self.recording {
                    explanation(ui, "press keys…");
                    if ui.button("Cancel").clicked() {
                        self.stop_recording();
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
                        self.shared.recording.begin();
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
            if !self.elevated
                && layout::main_admin_note(
                    ui,
                    !self.shared.autostart_pending.load(Ordering::SeqCst),
                    crate::theme::admin_link_color,
                )
            {
                match elevation::relaunch_elevated() {
                    Ok(()) => self.quit(),
                    Err(error) => self.admin_status = Some(error),
                }
            }
            if let Some(err) = &self.admin_status {
                colored_explanation(ui, error_color(ui), err.as_str());
            }

            if self.shared.settings_save_failed.load(Ordering::SeqCst) {
                colored_explanation(ui, error_color(ui), "Settings were not saved.");
            }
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
        if self.accent_picker.is_some() {
            self.accent_viewport(ctx, &cfg);
        }
        if self.title_draft.is_some() {
            self.title_viewport(ctx, &cfg);
        }
        if self.confirm_open {
            self.confirm_viewport(ctx);
        }
        if self.menu_open {
            self.menu_popup(ctx);
        }

        self.sync_title_bars(ctx, frame, &cfg);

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
    startup: StartupAction,
) -> eframe::Result<()> {
    // Window/taskbar icon: 64px stays sharp on scaled displays and
    // Windows derives the 16px title-bar icon from it.
    let (rgba, w, h) = assets::icon_rgba(64);
    let icon = Arc::new(egui::IconData {
        rgba,
        width: w,
        height: h,
    });

    let size = layout::main_size(
        startup == StartupAction::ShowPrompt,
        elevation::is_elevated(),
    );
    let mut viewport = layout::viewport(size)
        .with_title("Rasklad")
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
    eframe::run_native(
        "Rasklad",
        options,
        Box::new(move |cc| {
            // Only explanatory text is selectable; button/field labels aren't.
            cc.egui_ctx
                .style_mut(|s| s.interaction.selectable_labels = false);
            let system_colors = crate::theme::SystemColors::read();
            let visuals =
                crate::theme::preview(&shared.config.lock().unwrap(), None, None, system_colors);
            cc.egui_ctx.set_visuals(visuals);
            spawn_events(
                cc.egui_ctx.clone(),
                shared.clone(),
                app_cmds,
                show_event.0 as usize,
            );
            Ok(Box::new(App::new(
                shared,
                cmds,
                worker,
                icon,
                !visible,
                startup,
                system_colors,
            )))
        }),
    )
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
