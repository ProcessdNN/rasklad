use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::Arc;

use eframe::egui;
use egui::ecolor::HsvaGamma;
use egui::emath::GuiRounding;

use crate::config::{AccentColor, Config};

use super::{colored_explanation, explanation, toggle_ui};

pub(super) enum Action {
    Apply(AccentColor),
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Accent,
    Surface,
}

pub(super) struct Picker {
    kind: Kind,
    color: AccentColor,
    hsv: HsvaGamma,
    hex: String,
    preview_on: bool,
    ring: Option<CachedRing>,
    wheel_drag: WheelDrag,
}

impl Picker {
    pub(super) fn new(kind: Kind, color: AccentColor) -> Self {
        Self {
            kind,
            color,
            hsv: Self::color32(color).into(),
            hex: color.hex(),
            preview_on: true,
            ring: None,
            wheel_drag: WheelDrag::default(),
        }
    }

    fn color32(color: AccentColor) -> egui::Color32 {
        let [r, g, b] = color.0;
        egui::Color32::from_rgb(r, g, b)
    }

    pub(super) fn kind(&self) -> Kind {
        self.kind
    }

    pub(super) fn selected_color(&self) -> AccentColor {
        self.color
    }

    pub(super) fn visuals(
        &self,
        cfg: &Config,
        system: crate::theme::SystemColors,
    ) -> egui::Visuals {
        let color = Some(self.selected_color());
        match self.kind {
            Kind::Accent => crate::theme::preview(cfg, color, None, system),
            Kind::Surface => crate::theme::preview(cfg, None, color, system),
        }
    }

    pub(super) fn paint_border(&self, ctx: &egui::Context, visuals: &egui::Visuals) {
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("picker-border"));
        let painter = ctx.layer_painter(layer);
        let edge = crate::theme::accent_border(visuals.selection.bg_fill, visuals.panel_fill);
        let width = 3.0 / painter.pixels_per_point();
        painter.rect_stroke(
            ctx.screen_rect()
                .round_to_pixels(painter.pixels_per_point()),
            8,
            (width, edge),
            egui::StrokeKind::Inside,
        );
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        selectable_hint(ui, "Pick a hue or enter a hex color.", None);
        let changed = ui
            .vertical_centered(|ui| {
                wheel(
                    ui,
                    &mut self.hsv.h,
                    Self::color32(self.color),
                    &mut self.ring,
                    &mut self.wheel_drag,
                )
            })
            .inner;
        ui.add_space(4.0);
        let mut degrees = self.hsv.h * 360.0;
        let hue = ui
            .add(
                egui::Slider::new(&mut degrees, 0.0..=359.0)
                    .text("Hue")
                    .suffix(" deg"),
            )
            .changed();
        if hue {
            self.hsv.h = degrees / 360.0;
        }
        let saturation = ui
            .add(egui::Slider::new(&mut self.hsv.s, 0.0..=1.0).text("Saturation"))
            .changed();
        let brightness = ui
            .add(egui::Slider::new(&mut self.hsv.v, 0.0..=1.0).text("Brightness"))
            .changed();
        if changed || hue || saturation || brightness {
            let [r, g, b, _] = egui::Color32::from(self.hsv).to_array();
            self.color = AccentColor([r, g, b]);
            self.hex = self.color.hex();
            ui.ctx().request_repaint();
        }

        ui.horizontal(|ui| {
            let hex = ui.label("Hex:");
            let v = ui.visuals();
            let ink = v
                .override_text_color
                .unwrap_or(v.widgets.inactive.text_color());
            let edit = with_readable_selection(ui, ink, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.hex)
                        .desired_width(80.0)
                        .char_limit(8)
                        .font(egui::TextStyle::Monospace)
                        .hint_text("#RRGGBB"),
                )
                .labelled_by(hex.id)
            });
            if edit.changed() {
                if let Some(color) = AccentColor::from_hex(&self.hex) {
                    self.color = color;
                    self.hsv = Self::color32(color).into();
                    ui.ctx().request_repaint();
                }
            }
        });
        let valid = AccentColor::from_hex(&self.hex).is_some();
        if !valid {
            selectable_hint(
                ui,
                "Enter six hex digits, such as #0078D4.",
                Some(super::error_color(ui)),
            );
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Preview button")
                .on_hover_text("Toggle the preview")
                .clicked()
            {
                self.preview_on = !self.preview_on;
            }
            let switch = toggle_ui(ui, &mut self.preview_on);
            let label = selectable_hint(ui, "Preview switch", None);
            switch.labelled_by(label.id);
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.add_enabled(valid, egui::Button::new("OK")).clicked() {
                Some(Action::Apply(self.color))
            } else if ui.button("Cancel").clicked() {
                Some(Action::Cancel)
            } else {
                None
            }
        })
        .inner
    }
}

pub(super) fn selectable_hint(
    ui: &mut egui::Ui,
    text: &str,
    text_color: Option<egui::Color32>,
) -> egui::Response {
    let ink = text_color.unwrap_or_else(|| ui.visuals().text_color());
    with_readable_selection(ui, ink, |ui| match text_color {
        Some(ink) => colored_explanation(ui, ink, text),
        None => explanation(ui, text),
    })
}

fn with_readable_selection<R>(
    ui: &mut egui::Ui,
    ink: egui::Color32,
    draw: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.scope(|ui| {
        let v = ui.visuals_mut();
        // egui changes the selection background without recoloring the glyphs.
        v.selection.bg_fill = crate::theme::make_readable(v.selection.bg_fill, ink, 4.5);
        draw(ui)
    })
    .inner
}

/// A font-independent swatch remains visible even when the preset menu is closed.
pub(super) fn edit_button_for(
    ui: &mut egui::Ui,
    color: egui::Color32,
    label: &'static str,
) -> egui::Response {
    let response =
        ui.add(egui::Button::new("").min_size(egui::vec2(27.0, ui.spacing().interact_size.y)));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let center = response.rect.center();
    ui.painter().circle(
        center,
        6.0,
        color,
        (1.0, ui.visuals().widgets.inactive.fg_stroke.color),
    );
    // A diagonal brush mark distinguishes the swatch from a radio button.
    let mark = crate::theme::readable_on(color);
    ui.painter().line_segment(
        [
            center + egui::vec2(-2.0, 2.0),
            center + egui::vec2(2.0, -2.0),
        ],
        (1.5, mark),
    );
    response.on_hover_text(label)
}

const OUTER: f32 = 69.0;
const INNER: f32 = 51.0;

fn radial(hue: f32) -> egui::Vec2 {
    egui::Vec2::angled(hue * TAU - FRAC_PI_2)
}

fn hue_ring(center: egui::Pos2, pixels_per_point: f32) -> egui::Mesh {
    let pixel = pixels_per_point.recip();
    let segments = (TAU * OUTER * pixels_per_point / 4.0)
        .ceil()
        .clamp(72.0, 384.0) as u32;
    let mut mesh = egui::Mesh::default();
    mesh.reserve_vertices(4 * segments as usize);
    mesh.reserve_triangles(6 * segments as usize);
    for segment in 0..segments {
        let h = segment as f32 / segments as f32;
        let direction = radial(h);
        let color = egui::Color32::from(HsvaGamma {
            h,
            s: 1.0,
            v: 1.0,
            a: 1.0,
        });
        // The rasterizer does not feather custom meshes. Fade to transparent
        // over one physical pixel on both sides, including at fractional DPI.
        for (r, c) in [
            (OUTER + pixel * 0.5, egui::Color32::TRANSPARENT),
            (OUTER - pixel * 0.5, color),
            (INNER + pixel * 0.5, color),
            (INNER - pixel * 0.5, egui::Color32::TRANSPARENT),
        ] {
            mesh.colored_vertex(center + direction * r, c);
        }
        let here = segment * 4;
        let next = (segment + 1) % segments * 4;
        for band in 0..3 {
            mesh.add_triangle(here + band, here + band + 1, next + band);
            mesh.add_triangle(here + band + 1, next + band + 1, next + band);
        }
    }
    mesh
}

struct CachedRing {
    center: egui::Pos2,
    scale: f32,
    mesh: Arc<egui::Mesh>,
}

#[derive(Default)]
struct WheelDrag {
    active: bool,
}

impl WheelDrag {
    fn update(
        &mut self,
        press: Option<egui::Vec2>,
        pointer: Option<egui::Vec2>,
        released: bool,
    ) -> Option<f32> {
        if let Some(origin) = press {
            self.active = (INNER - 2.0..=OUTER + 2.0).contains(&origin.length());
        }
        let hue = if self.active {
            pointer
                .filter(|offset| offset.length_sq() >= 1.0)
                .map(|offset| (offset.angle() + FRAC_PI_2).rem_euclid(TAU) / TAU)
        } else {
            None
        };
        if released {
            self.active = false;
        }
        hue
    }
}

fn wheel(
    ui: &mut egui::Ui,
    hue: &mut f32,
    selected: egui::Color32,
    cache: &mut Option<CachedRing>,
    drag: &mut WheelDrag,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::Vec2::splat(2.0 * OUTER + 8.0),
        egui::Sense::click_and_drag(),
    );
    let center = rect.center();
    let primary = egui::PointerButton::Primary;
    let held = response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
    let clicked = response.clicked_by(primary);
    let ended = response.drag_stopped_by(primary);
    let pointer = response
        .interact_pointer_pos()
        .filter(|_| held || clicked || ended)
        .map(|pos| pos - center);
    let press = if held && !drag.active {
        ui.input(|i| i.pointer.press_origin()).map(|pos| {
            ui.ctx()
                .layer_transform_from_global(response.layer_id)
                .map_or(pos, |transform| transform * pos)
                - center
        })
    } else if clicked {
        pointer
    } else {
        None
    };
    let next = drag.update(press, pointer, !held);
    let changed = next.is_some_and(|next| *hue != next);
    if let Some(next) = next {
        *hue = next;
    }
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let scale = ui.ctx().pixels_per_point();
        let ring = match cache {
            Some(ring) if ring.center == center && ring.scale == scale => ring,
            _ => cache.insert(CachedRing {
                center,
                scale,
                mesh: Arc::new(hue_ring(center, scale)),
            }),
        };
        painter.add(egui::Shape::mesh(ring.mesh.clone()));
        painter.circle_filled(center, INNER - 1.5, selected);
        let marker = center + radial(*hue) * (OUTER + INNER) * 0.5;
        painter.circle_stroke(marker, 4.5, (3.0, egui::Color32::BLACK));
        painter.circle_stroke(marker, 4.5, (1.2, egui::Color32::WHITE));
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drag_preserves_angle_far_outside_the_ring_until_release() {
        let start = egui::vec2(0.0, -OUTER);
        let mut drag = WheelDrag::default();
        assert_eq!(drag.update(Some(start), Some(start), false), Some(0.0));
        assert_eq!(
            drag.update(None, Some(egui::vec2(1000.0, 0.0)), false),
            Some(0.25)
        );
        assert_eq!(
            drag.update(None, Some(egui::vec2(0.0, 4.0)), false),
            Some(0.5)
        );
        assert_eq!(drag.update(None, Some(egui::Vec2::ZERO), false), None);
        assert!(drag.active);
        assert_eq!(
            drag.update(None, Some(egui::vec2(-1000.0, 0.0)), true),
            Some(0.75)
        );
        assert_eq!(drag.update(None, Some(start), false), None);
    }

    #[test]
    fn drag_that_starts_in_the_center_cannot_pick_a_hue() {
        let mut drag = WheelDrag::default();
        let top = egui::vec2(0.0, -OUTER);
        assert_eq!(drag.update(Some(egui::Vec2::ZERO), Some(top), false), None);
        assert_eq!(drag.update(None, Some(top), false), None);
        assert!(!drag.active);
    }

    #[test]
    fn wheel_uses_the_captured_pointer_outside_the_viewport() {
        use egui::{CentralPanel, Context, Event, Modifiers, PointerButton, RawInput, Rect};
        let ctx = Context::default();
        let mut hue = 0.0;
        let mut ring = None;
        let mut drag = WheelDrag::default();
        let mut frame = |events| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(200.0, 160.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    wheel(ui, &mut hue, egui::Color32::RED, &mut ring, &mut drag);
                });
            });
            (hue, ring.as_ref().unwrap().center)
        };
        let (_, center) = frame(vec![]);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let top = center - egui::vec2(0.0, OUTER);
        frame(vec![Event::PointerMoved(top), button(top, true)]);
        let outside = center + egui::vec2(400.0, 0.0);
        let (hue, _) = frame(vec![Event::PointerMoved(outside)]);
        assert!((hue - 0.25).abs() < 0.001);
        let bottom = center + egui::vec2(0.0, OUTER * 8.0);
        let (hue, _) = frame(vec![Event::PointerMoved(bottom), button(bottom, false)]);
        assert!((hue - 0.5).abs() < 0.001);
        let (hue, _) = frame(vec![Event::PointerMoved(top)]);
        assert!((hue - 0.5).abs() < 0.001);
    }

    #[test]
    fn ring_feathers_one_physical_pixel_at_each_edge() {
        for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
            let mesh = hue_ring(egui::Pos2::ZERO, scale);
            assert!(mesh.is_valid());
            for band in mesh.vertices.as_chunks::<4>().0 {
                for (edge, solid) in [(0, 1), (3, 2)] {
                    assert_eq!(band[edge].color.a(), 0);
                    assert_eq!(band[solid].color.a(), 255);
                    assert!((band[edge].pos.distance(band[solid].pos) * scale - 1.0).abs() < 0.001);
                }
            }
        }
    }
}
