#[cfg(windows)]
use eframe::egui;

pub(super) const ADVANCED_SIZE: [f32; 2] = [326.0, 326.0];

const MAIN_WIDTH: f32 = 340.0;
const PROMPT_HEIGHT: f32 = 140.0;
const ELEVATED_HEIGHT: f32 = 176.0;
// Leave room for the version strip, a wrapped hotkey row and one status line.
const STANDARD_HEIGHT: f32 = 232.0;

pub(super) fn main_size(prompt: bool, elevated: bool) -> [f32; 2] {
    [
        MAIN_WIDTH,
        if prompt {
            PROMPT_HEIGHT
        } else if elevated {
            ELEVATED_HEIGHT
        } else {
            STANDARD_HEIGHT
        },
    ]
}

pub(super) fn finish_startup_prompt(ctx: &egui::Context) {
    let size = ctx.input(|i| {
        let view = i.viewport();
        let current = view
            .inner_rect
            .map_or(egui::vec2(MAIN_WIDTH, PROMPT_HEIGHT), |r| r.size());
        let chrome = match (view.outer_rect, view.inner_rect) {
            (Some(outer), Some(inner)) => (outer.height() - inner.height()).max(0.0),
            _ => 0.0,
        };
        let height = view.monitor_size.map_or(STANDARD_HEIGHT, |screen| {
            STANDARD_HEIGHT.min(screen.y - chrome)
        });
        // Grow only once when the prompt becomes the main window. Keep its
        // width and don't shrink a window the user already made taller.
        (height > current.y + 1.0).then(|| egui::vec2(current.x, height))
    });
    if let Some(size) = size {
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
    }
}

pub(super) fn viewport(size: [f32; 2]) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_inner_size(size)
        .with_min_inner_size([260.0, 130.0])
        .with_resizable(true)
        .with_maximize_button(false)
}

pub(super) fn panel<R>(
    ctx: &egui::Context,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    egui::CentralPanel::default()
        .show(ctx, |ui| scroll(ui, contents))
        .inner
}

pub(super) fn panel_with_visuals(
    ctx: &egui::Context,
    visuals: &egui::Visuals,
    contents: impl FnOnce(&mut egui::Ui),
) {
    let frame = egui::Frame::central_panel(&ctx.style()).fill(visuals.panel_fill);
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        *ui.visuals_mut() = visuals.clone();
        scroll(ui, contents);
    });
}

fn scroll<R>(
    ui: &mut egui::Ui,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    // Keep the scrollbar beside the settings so the last control remains clickable.
    ui.spacing_mut().scroll.floating = false;
    ui.spacing_mut().scroll.bar_width = 6.0;
    let area = egui::ScrollArea::vertical().auto_shrink([false, false]);
    if ui.visuals().dark_mode {
        return area.show(ui, contents);
    }

    // egui reads the rail and handle colors from the scroll area's outer UI.
    // Keep the original style inside it so buttons and fields stay unchanged.
    let content_style = ui.style().clone();
    style_light_scrollbar(ui.style_mut());
    let output = area.show(ui, |ui| {
        ui.set_style(content_style.clone());
        contents(ui)
    });
    ui.set_style(content_style);
    output
}

fn style_light_scrollbar(style: &mut egui::Style) {
    let scroll = &mut style.spacing.scroll;
    // Floating mode animates the thumb. Reserve the full old gutter so it
    // stays off the content even at its widest.
    scroll.floating_allocated_width = scroll.allocated_width();
    scroll.floating = true;
    scroll.floating_width = 4.0;
    scroll.foreground_color = false;
    scroll.dormant_background_opacity = 0.6;
    scroll.active_background_opacity = 0.85;
    scroll.interact_background_opacity = 1.0;
    scroll.dormant_handle_opacity = 0.7;
    scroll.active_handle_opacity = 0.85;
    scroll.interact_handle_opacity = 1.0;

    let visuals = &mut style.visuals;
    let shade = |amount| {
        visuals
            .panel_fill
            .lerp_to_gamma(egui::Color32::BLACK, amount)
    };
    visuals.extreme_bg_color = shade(0.035);
    for (state, amount) in [
        (&mut visuals.widgets.inactive, 0.10),
        (&mut visuals.widgets.hovered, 0.66),
        (&mut visuals.widgets.active, 0.76),
    ] {
        state.bg_fill = shade(amount);
        state.corner_radius = egui::CornerRadius::same(3);
    }
}

/// A long selected value gets its own line. ComboBox's default width is a
/// minimum, so wrapping the outer row alone does not constrain the button.
pub(super) fn choice(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    selected: &str,
    choices: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let label = ui.add(egui::Label::new(label).wrap().selectable(true));
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .width(ui.available_width().min(220.0))
        .wrap()
        .show_ui(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            choices(ui)
        })
        .response
        .labelled_by(label.id)
}

pub(super) fn main_panel<R>(
    ctx: &egui::Context,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    // A separate strip keeps the version out of the scrolling text.
    egui::TopBottomPanel::bottom("version")
        .exact_height(14.0)
        .frame(egui::Frame::new().fill(ctx.style().visuals.panel_fill))
        .show(ctx, |ui| {
            ui.painter().text(
                ui.max_rect().right_bottom() - egui::vec2(2.0, 1.0),
                egui::Align2::RIGHT_BOTTOM,
                concat!("v", env!("CARGO_PKG_VERSION")),
                egui::FontId::proportional(10.0),
                ui.visuals().weak_text_color(),
            );
        });
    panel(ctx, contents)
}

pub(super) fn settings_button(ui: &mut egui::Ui) -> egui::Response {
    let size = egui::vec2(26.0, ui.spacing().interact_size.y);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Settings")
    });

    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        ui.painter().rect(
            rect.expand(visuals.expansion),
            visuals.corner_radius,
            visuals.weak_bg_fill,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        for offset in [-5.0, 0.0, 5.0] {
            ui.painter().circle_filled(
                rect.center() + egui::vec2(offset, 0.0),
                1.5,
                visuals.text_color(),
            );
        }
    }

    response.on_hover_text("Settings menu")
}

pub(super) fn main_admin_note(
    ui: &mut egui::Ui,
    enable_relaunch: bool,
    link_color: impl FnOnce(egui::Color32, f32) -> egui::Color32,
) -> bool {
    ui.add(egui::Label::new("Not running as administrator — layout switching").selectable(true));
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::Label::new("won't work in elevated windows.").selectable(true));
        enable_relaunch && link_label(ui, "relaunch as admin", link_color).clicked()
    })
    .inner
}

/// Underlined link with an animated hover state.
fn link_label(
    ui: &mut egui::Ui,
    text: &str,
    link_color: impl FnOnce(egui::Color32, f32) -> egui::Color32,
) -> egui::Response {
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
    let color = link_color(ui.visuals().panel_fill, t);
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
