use eframe::egui;

use super::{colored_explanation, error_color, explanation, layout, App};
use crate::{caption, config::Config, theme};

pub(super) fn id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("title-bar-window")
}

impl App {
    pub(super) fn sync_title_bars(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        cfg: &Config,
    ) {
        let panel = self
            .fade
            .as_ref()
            .map_or_else(|| ctx.style().visuals.panel_fill, |fade| fade.to.panel_fill);
        self.captions.sync(frame, cfg.title_bar, panel);
    }

    pub(super) fn title_viewport(&mut self, ctx: &egui::Context, cfg: &Config) {
        let Some(mut draft) = self.title_draft else {
            return;
        };
        let panel = theme::surface_color(cfg, self.system_colors);
        let builder =
            self.child_builder(ctx, "Title bar color", [316.0, 212.0], self.title_win.shown);
        let mut close = false;
        ctx.show_viewport_immediate(id(), builder, |ctx, _| {
            if !super::ready_child(&mut self.title_win, ctx, &mut self.captions) {
                return;
            }
            if ctx.input(|i| i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                close = true;
                return;
            }

            layout::panel(ctx, |ui| {
                ui.checkbox(&mut draft.keep_system, "Keep system title bar");
                let forced = self.captions.high_contrast();
                ui.add_enabled_ui(!draft.keep_system && !forced, |ui| {
                    let label = explanation(ui, "Darken title bar").id;
                    ui.add(egui::Slider::new(&mut draft.amount, 0..=100).suffix("%"))
                        .labelled_by(label);
                });
                match caption::tint(draft, panel, forced) {
                    Some((fill, ink)) => {
                        egui::Frame::new()
                            .fill(fill)
                            .inner_margin(5)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                explanation(ui, egui::RichText::new("Rasklad").color(ink));
                            });
                    }
                    None => {
                        explanation(ui, "Windows controls the title bar.");
                    }
                }
                explanation(
                    ui,
                    "0% matches Background. Higher values darken the title bar.",
                );
                explanation(
                    ui,
                    "On Windows 10 and in contrast themes, Windows keeps its own colors.",
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Save").clicked() {
                        close = self.save_settings(|cfg| Config {
                            title_bar: draft,
                            ..cfg.clone()
                        });
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                    close |= ui.button("Cancel").clicked();
                });
                if self
                    .shared
                    .settings_save_failed
                    .load(super::Ordering::SeqCst)
                {
                    colored_explanation(ui, error_color(ui), "Settings were not saved.");
                }
            });
        });
        if close {
            self.title_draft = None;
            self.title_win.reset();
        } else {
            self.title_draft = Some(draft);
        }
    }
}
