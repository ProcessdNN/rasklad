use eframe::egui;

use super::{colored_explanation, explanation};

use crate::config::{AutostartMethod, Config};
use crate::settings_transfer::{self, AutostartUpdate, Transfer};

const FIELDS: [&str; 5] = [
    "Enabled",
    "Hotkey",
    "Caps combo",
    "Autostart",
    "Start minimized",
];

#[derive(Clone, Copy)]
struct Selection([bool; 5]);

impl Selection {
    const EXPORT: Self = Self([true; 5]);
    const IMPORT: Self = Self([true, true, true, false, false]);

    fn filter(self, source: Transfer) -> Transfer {
        let [enabled, hotkey, caps_combo, autostart, start_minimized] = self.0;
        Transfer {
            enabled: source.enabled.filter(|_| enabled),
            hotkey: source.hotkey.filter(|_| hotkey),
            caps_combo: source.caps_combo.filter(|_| caps_combo),
            autostart: source.autostart.filter(|_| autostart),
            start_minimized: source.start_minimized.filter(|_| start_minimized),
        }
    }
}

fn from_config(cfg: &Config) -> Transfer {
    Transfer {
        enabled: Some(cfg.enabled),
        hotkey: Some(cfg.hotkey),
        caps_combo: Some(cfg.caps_combo),
        autostart: Some(cfg.autostart),
        start_minimized: Some(cfg.start_minimized),
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "On"
    } else {
        "Off"
    }
}

fn preview_rows(current: &Config, incoming: Transfer) -> [Option<String>; 5] {
    [
        incoming
            .enabled
            .map(|v| format!("{} -> {}", on_off(current.enabled), on_off(v))),
        incoming
            .hotkey
            .map(|v| format!("{} -> {}", current.hotkey.display(), v.display())),
        incoming
            .caps_combo
            .map(|v| format!("{} -> {}", current.caps_combo.title(), v.title())),
        incoming
            .autostart
            .map(|v| format!("{} -> {}", current.autostart.title(), v.title())),
        incoming
            .start_minimized
            .map(|v| format!("{} -> {}", on_off(current.start_minimized), on_off(v))),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Export,
    Import,
}

pub(super) enum Action {
    Close,
    Apply(Transfer),
}

/// Keep pasted text bounded without turning a large paste into a valid
/// truncated prefix. A rejected edit clears the preview in the same frame.
#[derive(Default)]
struct ImportText {
    value: String,
    too_large: bool,
}

impl egui::TextBuffer for ImportText {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        &self.value
    }

    fn insert_text(&mut self, text: &str, char_index: usize) -> usize {
        if self.value.len().saturating_add(text.len()) > settings_transfer::MAX_BYTES {
            self.too_large = true;
            return 0;
        }
        self.value.insert_text(text, char_index)
    }

    fn delete_char_range(&mut self, range: std::ops::Range<usize>) {
        self.value.delete_char_range(range);
    }
}

pub(super) struct Panel {
    tab: Tab,
    exporting: Selection,
    compact: bool,
    copied: Option<String>,
    text: ImportText,
    preview: settings_transfer::Preview,
    importing: Selection,
    result: Option<Result<&'static str, &'static str>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            tab: Tab::Export,
            exporting: Selection::EXPORT,
            compact: false,
            copied: None,
            text: ImportText::default(),
            preview: settings_transfer::Preview::default(),
            importing: Selection::IMPORT,
            result: None,
        }
    }
}

impl Panel {
    pub(super) fn set_result(&mut self, result: Result<&'static str, &'static str>) {
        self.result = Some(result);
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        current: &Config,
        pending: bool,
        blocked: bool,
        elevated: bool,
    ) -> Option<Action> {
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!pending, |ui| {
                ui.selectable_value(&mut self.tab, Tab::Export, "Export");
                ui.selectable_value(&mut self.tab, Tab::Import, "Import");
            });
        });
        ui.separator();

        match self.tab {
            Tab::Export => self.export(ui, current),
            Tab::Import => self.import(ui, current, pending, blocked, elevated),
        }
    }

    fn export(&mut self, ui: &mut egui::Ui, current: &Config) -> Option<Action> {
        explanation(ui, "Choose settings to include.");
        for (on, label) in self.exporting.0.iter_mut().zip(FIELDS) {
            if ui.checkbox(on, label).changed() {
                self.copied = None;
            }
        }
        ui.separator();
        if ui.checkbox(&mut self.compact, "Compact code").changed() {
            self.copied = None;
        }
        explanation(ui, "Settings text is not encrypted.");
        let selection = self.exporting.filter(from_config(current));
        let encoded = if self.compact {
            settings_transfer::encode_compact(&selection)
        } else {
            settings_transfer::encode(&selection)
        };
        match &encoded {
            Ok(line) => export_line(ui, line),
            Err(message) => {
                explanation(ui, *message);
            }
        }
        let close = ui
            .horizontal(|ui| {
                if ui
                    .add_enabled(encoded.is_ok(), egui::Button::new("Copy"))
                    .clicked()
                {
                    if let Ok(line) = &encoded {
                        ui.ctx().copy_text(line.clone());
                        self.copied = Some(line.clone());
                    }
                }
                ui.button("Close").clicked()
            })
            .inner;
        if self
            .copied
            .as_ref()
            .is_some_and(|copied| encoded.as_ref().ok() == Some(copied))
        {
            explanation(ui, egui::RichText::new("Copied.").weak());
        }
        close.then_some(Action::Close)
    }

    fn import(
        &mut self,
        ui: &mut egui::Ui,
        current: &Config,
        pending: bool,
        blocked: bool,
        elevated: bool,
    ) -> Option<Action> {
        explanation(ui, "Paste a settings line. Preview makes no changes.");
        ui.add_enabled_ui(!pending, |ui| {
            let changed = egui::ScrollArea::vertical()
                .id_salt("transfer-input")
                .max_height(45.0)
                .show(ui, |ui| {
                    // Singleline TextEdit strips line breaks from pasted text.
                    // Keep the original line breaks so validation can reject them.
                    let edit = egui::TextEdit::multiline(&mut self.text)
                        .lock_focus(false)
                        .desired_rows(1)
                        .desired_width(ui.available_width())
                        .font(egui::TextStyle::Monospace);
                    ui.add(edit).changed()
                })
                .inner;
            let too_large = std::mem::take(&mut self.text.too_large);
            if changed || too_large {
                if too_large {
                    self.text.value.clear();
                }
                self.importing = Selection::IMPORT;
                self.result = None;
                self.preview.update(&self.text.value, too_large);
            }
        });

        let mut selected = Transfer::default();
        if let Some(message) = self.preview.error() {
            colored_explanation(ui, super::error_color(ui), message);
        }
        if let Some(incoming) = self.preview.data() {
            explanation(ui, "Choose settings to apply (current -> incoming):");
            ui.add_enabled_ui(!pending, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("transfer-fields")
                    .max_height(110.0)
                    .show(ui, |ui| {
                        for ((on, field), values) in self
                            .importing
                            .0
                            .iter_mut()
                            .zip(FIELDS)
                            .zip(preview_rows(current, incoming))
                        {
                            if let Some(values) = values {
                                ui.horizontal_wrapped(|ui| {
                                    if ui.checkbox(on, field).changed() {
                                        self.result = None;
                                    }
                                    explanation(ui, values);
                                });
                            }
                        }
                    });
            });
            selected = self.importing.filter(incoming);
        }

        let changed = selected.changes(current);
        if self.preview.data().is_some() && !changed {
            let note = if selected == Transfer::default() {
                "Select at least one setting."
            } else {
                "The selected settings already match."
            };
            explanation(ui, egui::RichText::new(note).weak());
        }
        let update = AutostartUpdate::between(current, &selected.apply(current));
        let task_removal_first = update.is_some_and(AutostartUpdate::requires_task_removal_first);
        if task_removal_first {
            explanation(
                ui,
                "Turn off the scheduled task in Autostart before choosing a different method.",
            );
        } else if let Some(update) = update {
            let effect = if update.method == AutostartMethod::None {
                format!("This removes the {} entry.", update.previous.title())
            } else if update.previous == AutostartMethod::None {
                format!(
                    "This creates or replaces the {} entry.",
                    update.method.title()
                )
            } else if update.method == update.previous {
                format!("This updates the {} entry.", update.method.title())
            } else {
                "This replaces the existing Windows autostart entry.".to_owned()
            };
            explanation(ui, effect);
            if update.method.requires_admin() && update.previous != update.method {
                explanation(ui, "The scheduled task starts Rasklad as administrator.");
            }
            if update.needs_admin() && !elevated {
                explanation(ui, "Windows may ask for administrator approval.");
            }
        }
        if pending {
            explanation(ui, "Applying Windows change…");
        } else if blocked {
            explanation(ui, "Wait for the current autostart operation.");
        }
        if let Some(result) = self.result {
            match result {
                Ok(message) => {
                    explanation(ui, message);
                }
                Err(message) => {
                    colored_explanation(ui, super::error_color(ui), message);
                }
            }
        }

        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            let label = if update.is_some() {
                "Confirm Windows update & import"
            } else {
                "Apply selected"
            };
            if ui
                .add_enabled(
                    !blocked && !pending && !task_removal_first && changed,
                    egui::Button::new(label),
                )
                .clicked()
            {
                action = Some(Action::Apply(selected));
            }
            if ui
                .add_enabled(!pending, egui::Button::new("Cancel"))
                .clicked()
            {
                action = Some(Action::Close);
            }
        });
        action
    }
}

fn export_line(ui: &mut egui::Ui, line: &str) {
    let frame = egui::Frame::new()
        .inner_margin(4)
        .corner_radius(3)
        .fill(ui.visuals().extreme_bg_color)
        .stroke(ui.visuals().widgets.inactive.bg_stroke)
        .show(ui, |ui| {
            // Reserve a strip under the text. Growing the floating handle on
            // hover would otherwise hide the last few characters.
            let scroll = &mut ui.spacing_mut().scroll;
            scroll.floating = true;
            scroll.bar_width = 4.0;
            scroll.floating_width = 3.0;
            scroll.floating_allocated_width = 6.0;
            egui::ScrollArea::horizontal()
                .id_salt("transfer-output")
                .auto_shrink([false, true])
                .drag_to_scroll(false)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(line).monospace())
                            .extend()
                            .selectable(true),
                    );
                });
        });
    if frame.response.contains_pointer() {
        let color = ui.visuals().widgets.hovered.bg_stroke.color;
        ui.painter().rect_stroke(
            frame.response.rect,
            3,
            (1.0, color),
            egui::StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::TextBuffer as _;

    #[test]
    fn oversized_paste_cannot_be_accepted_as_a_truncated_valid_line() {
        let mut text = ImportText::default();
        let valid = r#"rasklad:1:{"enabled":true}"#;
        assert_eq!(text.insert_text(valid, 0), valid.len());
        assert_eq!(
            text.insert_text(&"é".repeat(settings_transfer::MAX_BYTES), valid.len()),
            0
        );
        assert!(text.too_large);
        assert_eq!(text.as_str(), valid);
    }
}
