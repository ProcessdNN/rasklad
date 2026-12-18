// Exercise the same egui layout on a headless runner with no native windows.
#[path = "../src/ui/layout.rs"]
mod layout;

#[cfg(windows)]
use eframe::egui;

#[test]
fn palette_preview_paints_the_panel_without_changing_other_windows() {
    let ctx = egui::Context::default();
    let before = ctx.style().visuals.clone();
    let mut preview = before.clone();
    preview.panel_fill = egui::Color32::from_rgb(28, 37, 54);
    preview.widgets.hovered.bg_stroke.color = egui::Color32::ORANGE;
    let frame = ctx.run(egui::RawInput::default(), |ctx| {
        layout::panel_with_visuals(ctx, &preview, |ui| {
            assert_eq!(ui.visuals(), &preview);
            let _ = ui.button("Preview");
        });
        assert_eq!(ctx.style().visuals, before);
    });
    assert!(frame
        .shapes
        .iter()
        .any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == preview.panel_fill)));
}

#[test]
fn advanced_starts_compact_and_resizes_without_a_maximize_button() {
    let view = layout::viewport(layout::ADVANCED_SIZE);
    assert_eq!(view.inner_size, Some(egui::vec2(326.0, 326.0)));
    assert_eq!(view.resizable, Some(true));
    assert_eq!(view.maximize_button, Some(false));
    assert_eq!(view.min_inner_size, Some(egui::vec2(260.0, 130.0)));
}

#[test]
fn administrator_choice_fits_and_the_last_action_scrolls_into_view() {
    for width in [260.0, 300.0, 520.0] {
        for scale in [1.0, 1.33, 2.0] {
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 130.0));
            let mut last_visible = false;
            for frame in 0..4 {
                let mut input = egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(f64::from(frame) * 0.3),
                    ..Default::default()
                };
                input
                    .viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(scale);

                let _ = ctx.run(input, |ctx| {
                    layout::panel(ctx, |ui| {
                        let content = ui.available_rect_before_wrap();
                        let choice = layout::choice(
                            ui,
                            "startup-admin",
                            "Administrator on launch:",
                            "Ask Windows for approval",
                            |_| {},
                        );
                        let text =
                            "Applies when you open Rasklad yourself. Windows may ask for approval.";
                        let hint = ui.add(egui::Label::new(text).wrap().selectable(true));
                        for rect in [choice.rect, hint.rect] {
                            assert!(
                                rect.left() >= content.left() - 0.5
                                    && rect.right() <= content.right() + 0.5,
                                "{rect:?}"
                            );
                        }
                        ui.add_space(300.0);
                        let last = ui.button("Reset to defaults");
                        last_visible = ui.clip_rect().contains_rect(last.rect);
                        if frame == 0 {
                            assert!(!last_visible);
                            last.scroll_to_me_animation(
                                Some(egui::Align::BOTTOM),
                                egui::style::ScrollAnimation::none(),
                            );
                        }
                    });
                });
            }
            assert!(last_visible, "width={width} scale={scale}");
        }
    }
}

#[test]
fn standard_main_content_fits_at_its_initial_size() {
    check_main_scroll(layout::main_size(false, false), false, false);
}

#[test]
fn short_main_window_keeps_overflow_scrollable() {
    check_main_scroll([340.0, 130.0], false, true);
}

#[test]
fn elevated_main_window_fits_without_the_admin_note() {
    check_main_scroll(layout::main_size(false, true), true, false);
}

fn check_main_scroll(size: [f32; 2], elevated: bool, expect_scroll: bool) {
    for scale in [1.0, 1.33, 2.0] {
        let ctx = egui::Context::default();
        ctx.style_mut(|s| s.interaction.selectable_labels = false);
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);

        let _ = ctx.run(input, |ctx| {
            let scroll = layout::main_panel(ctx, |ui| {
                main_controls(ui);
                if !elevated {
                    layout::main_admin_note(ui, true, |_, _| egui::Color32::WHITE);
                    ui.label("Windows approval was cancelled.");
                }
            });
            assert_eq!(
                scroll.content_size.y > scroll.inner_rect.height(),
                expect_scroll,
                "scale={scale}: content={} viewport={}",
                scroll.content_size.y,
                scroll.inner_rect.height()
            );
        });
    }
}

// Representative rows, including a long hotkey that wraps at the default width.
fn main_controls(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            layout::settings_button(ui);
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
    ui.horizontal(|ui| {
        ui.allocate_space(ui.spacing().interact_size.y * egui::vec2(2.0, 1.0));
        ui.label("Enabled");
    });
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label("Hotkey:");
        ui.monospace("Ctrl+Alt+Shift+Win+Caps Lock");
        let _ = ui.button("Record");
        let _ = ui.button("Reset");
    });
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(4.0);
    ui.label("Lives in the system tray.");
}

#[test]
fn after_prompt_only_grows_height_and_respects_the_screen_limit() {
    use egui::{Pos2, RawInput, Rect, Vec2, ViewportCommand, ViewportId};

    let ideal: Vec2 = layout::main_size(false, false).into();
    for (current_height, screen_height, expected_height) in [
        (140.0, 600.0, Some(ideal.y)),
        (140.0, 210.0, Some(182.0)),
        (300.0, 600.0, None),
        (150.0, 160.0, None),
    ] {
        let ctx = egui::Context::default();
        let mut input = RawInput::default();
        let view = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
        view.monitor_size = Some(egui::vec2(800.0, screen_height));
        view.inner_rect = Some(Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2(390.0, current_height),
        ));
        view.outer_rect = Some(Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2(400.0, current_height + 28.0),
        ));
        let transition = ctx.run(input, layout::finish_startup_prompt);
        let commands = &transition.viewport_output[&ViewportId::ROOT].commands;
        let expected = expected_height.map(|h| ViewportCommand::InnerSize(egui::vec2(390.0, h)));
        assert_eq!(commands.as_slice(), expected.as_slice());
    }
}

#[test]
fn settings_trigger_draws_three_dots_and_activates_from_the_keyboard() {
    let ctx = egui::Context::default();
    let mut button = egui::Rect::NOTHING;
    let frame = ctx.run(egui::RawInput::default(), |ctx| {
        layout::panel(ctx, |ui| {
            let response = layout::settings_button(ui);
            button = response.rect;
            response.request_focus();
        });
    });
    let centers: Vec<_> = frame
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Circle(circle) if button.contains(circle.center) => Some(circle.center),
            _ => None,
        })
        .collect();
    assert_eq!(
        centers,
        [-5.0, 0.0, 5.0].map(|x| button.center() + egui::vec2(x, 0.0))
    );

    let frame = ctx.run(
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ctx| {
            layout::panel(ctx, |ui| {
                let response = layout::settings_button(ui);
                assert!(response.has_focus());
                assert!(response.clicked());
            });
        },
    );
    assert!(frame.platform_output.events.iter().any(|event| matches!(
        event,
        egui::output::OutputEvent::Clicked(info)
            if info.typ == egui::WidgetType::Button && info.label.as_deref() == Some("Settings")
    )));
}

#[test]
fn advanced_fits_default_height_and_scrolls_when_shortened() {
    for scale in [1.0, 1.33, 2.0] {
        for (height, overflow) in [(layout::ADVANCED_SIZE[1], false), (220.0, true)] {
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(layout::ADVANCED_SIZE[0], height),
            );
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(scale);
            let _ = ctx.run(input, |ctx| {
                let area = layout::panel(ctx, advanced_controls);
                let content = area.content_size.y;
                let available = area.inner_rect.height();
                assert_eq!(
                    content > available,
                    overflow,
                    "Advanced at {scale}× and {height}pt: content={content}, available={available}"
                );
            });
        }
    }
}

// Representative Settings layout, including the title button and the longer
// choices, rather than a blank box with only a fixed height.
fn advanced_controls(ui: &mut egui::Ui) {
    ui.add_space(2.0);
    layout::choice(
        ui,
        "caps-combo",
        "Caps Lock toggles with:",
        "Off (Caps never toggles)",
        |_| {},
    );
    ui.add_space(8.0);
    for (label, selected) in [("Accent:", "System"), ("Background:", "Light")] {
        ui.horizontal_wrapped(|ui| {
            ui.label(label);
            egui::ComboBox::from_id_salt(label)
                .selected_text(selected)
                .width(86.0)
                .show_ui(ui, |_| {});
            let _ = ui.button("Edit");
        });
    }
    let _ = ui.button("Title bar color…");
    ui.add_space(8.0);
    layout::choice(
        ui,
        "startup-admin",
        "Administrator on launch:",
        "Ask Windows for approval",
        |_| {},
    );
    ui.label("Applies when you open Rasklad yourself. Windows may ask for approval.");
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let _ = ui.checkbox(&mut true, "Debug log (this session only)");
        let _ = ui.button("Folder");
    });
    ui.add_space(4.0);
    let _ = ui.button("Copy diagnostics");
    ui.add_space(10.0);
    let _ = ui.button("Reset to defaults");
}

#[test]
fn light_scrollbar_is_rounded_and_stays_outside_content() {
    let light = egui::Visuals::light();
    let dark = egui::Visuals::dark();
    let ctx = egui::Context::default();
    ctx.set_visuals(light.clone());
    let dark_ctx = egui::Context::default();
    dark_ctx.set_visuals(dark.clone());

    let (light_edge, resting) = scroll_chrome(&ctx, &light, 0.0, vec![]);
    let (dark_edge, dark_bar) = scroll_chrome(&dark_ctx, &dark, 0.0, vec![]);
    assert_eq!(light_edge, dark_edge, "Both themes reserve the same gutter");
    assert!(resting.rect.width() < dark_bar.rect.width());
    assert_eq!(resting.corner_radius, egui::CornerRadius::same(3));
    assert!(resting.rect.left() >= light_edge);
    assert!(resting.fill.a() < 255, "Resting thumb should be subtle");

    let (_, hovered) = scroll_chrome(
        &ctx,
        &light,
        1.0,
        vec![egui::Event::PointerMoved(resting.rect.center())],
    );
    assert!(hovered.rect.left() >= light_edge);
    assert!(hovered.rect.width() > resting.rect.width());
    assert_eq!(
        hovered.fill.a(),
        255,
        "The thumb should stand out under the pointer"
    );
    assert!(hovered.fill.r() < 100);
}

fn scroll_chrome(
    ctx: &egui::Context,
    visuals: &egui::Visuals,
    start: f64,
    mut events: Vec<egui::Event>,
) -> (f32, egui::epaint::RectShape) {
    let mut edge = 0.0;
    let mut thumb = None;
    for frame in 0..8 {
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, 130.0),
                )),
                time: Some(start + f64::from(frame) * 0.1),
                events: std::mem::take(&mut events),
                ..Default::default()
            },
            |ctx| {
                let area = layout::panel(ctx, |ui| {
                    assert_eq!(ui.visuals(), visuals, "Scrollbar must not recolor controls");
                    ui.add_space(320.0);
                });
                edge = area.inner_rect.right();
            },
        );
        thumb = output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Rect(r) if r.rect.left() >= edge && r.rect.width() <= 6.1 => Some(r),
                _ => None,
            })
            .min_by(|a, b| a.rect.height().total_cmp(&b.rect.height()));
    }
    (edge, thumb.expect("painted scrollbar thumb"))
}
