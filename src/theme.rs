//! Window colours: the Windows light or dark theme, plus its accent colour.
//!
//! The accent is the one from Settings -> Personalisation -> Colours: the
//! colour of the Start menu, the taskbar badges and the selection highlight.
//! Windows keeps it in the registry as `0xAABBGGRR`, so the byte order is not
//! the one most people expect.

#[cfg(windows)]
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::sync::{Arc, OnceLock};

#[cfg(windows)]
use eframe::egui;
use egui::style::WidgetVisuals;
use egui::{Color32, Stroke, Visuals};
#[cfg(windows)]
use windows::core::w;
#[cfg(windows)]
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, WM_SETTINGCHANGE, WNDCLASSW, WS_POPUP,
};

use crate::config::{Accent, AccentColor, Config, Surface};
#[cfg(windows)]
use crate::shared::Shared;

/// How much the accent has to stand out from the panel to be used at all.
/// Below this it would be a fill nobody can see, so the neutral palette wins.
const MIN_ACCENT_CONTRAST: f32 = 1.25;
/// How much the accent has to stand out when it is used as text.
const MIN_TEXT_CONTRAST: f32 = 3.0;

const MIDNIGHT: AccentColor = AccentColor([23, 21, 34]);

#[derive(Clone, Copy)]
pub(crate) struct SystemColors {
    light: bool,
    accent: Option<AccentColor>,
}

#[cfg(windows)]
impl SystemColors {
    /// Read once at startup and when Windows broadcasts a settings change.
    pub(crate) fn read() -> Self {
        Self {
            light: crate::winshow::system_uses_light_theme(),
            accent: accent_rgb().map(|(r, g, b)| AccentColor([r, g, b])),
        }
    }
}

fn rgb(AccentColor([r, g, b]): AccentColor) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn surface_visuals(surface: Surface, custom: Option<AccentColor>, system_light: bool) -> Visuals {
    match surface {
        Surface::System if system_light => Visuals::light(),
        Surface::System | Surface::Dark => Visuals::dark(),
        Surface::Light => Visuals::light(),
        Surface::Midnight => tinted_surface(rgb(MIDNIGHT)),
        Surface::Custom => tinted_surface(rgb(custom.unwrap_or(MIDNIGHT))),
    }
}

pub(crate) fn surface_color(cfg: &Config, system: SystemColors) -> Color32 {
    match cfg.surface {
        Surface::Midnight => rgb(MIDNIGHT),
        Surface::Custom => rgb(cfg.custom_surface.unwrap_or(MIDNIGHT)),
        surface => surface_visuals(surface, None, system.light).panel_fill,
    }
}

/// Keep egui's shapes and interaction states. Derive their fills from the
/// actual panel, then choose text against each fill independently.
fn tinted_surface(panel: Color32) -> Visuals {
    let ink = readable_on(panel);
    let mut v = if ink == Color32::BLACK {
        Visuals::light()
    } else {
        Visuals::dark()
    };
    v.panel_fill = panel;
    v.window_fill = panel;
    let paper = if ink == Color32::WHITE {
        Color32::BLACK
    } else {
        Color32::WHITE
    };
    let shade = |strength| {
        let fill = mix(panel, ink, strength);
        if contrast_ratio(ink, fill) >= 4.5 {
            fill
        } else {
            mix(panel, paper, strength)
        }
    };
    v.faint_bg_color = shade(0.04);
    // Keep an inset behind text without changing its foreground polarity.
    v.extreme_bg_color = mix(panel, paper, 0.09);
    v.code_bg_color = v.extreme_bg_color;
    v.window_stroke.color = mix(panel, ink, 0.28);
    for (state, strength) in [
        (&mut v.widgets.noninteractive, 0.0),
        (&mut v.widgets.inactive, 0.12),
        (&mut v.widgets.hovered, 0.20),
        (&mut v.widgets.active, 0.26),
        (&mut v.widgets.open, 0.16),
    ] {
        let fill = shade(strength);
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        // The same foreground is also used on controls without a frame.
        let text = make_readable(state.fg_stroke.color, fill, 4.5);
        state.fg_stroke.color = if contrast_ratio(text, panel) >= 4.5 {
            text
        } else {
            ink
        };
        if state.bg_stroke.width > 0.0 {
            state.bg_stroke.color = mix(fill, ink, 0.35);
        }
    }
    v.hyperlink_color = make_readable(v.hyperlink_color, panel, 4.5);
    v.text_cursor.stroke.color = make_readable(v.text_cursor.stroke.color, v.extreme_bg_color, 3.0);
    v
}

pub(crate) fn preview(
    cfg: &Config,
    accent: Option<AccentColor>,
    surface: Option<AccentColor>,
    system: SystemColors,
) -> Visuals {
    let v = match surface {
        Some(color) => tinted_surface(rgb(color)),
        None => surface_visuals(cfg.surface, cfg.custom_surface, system.light),
    };
    let color = accent.or_else(|| accent_color(cfg.accent, cfg.custom_accent, system));
    let tinted = surface.is_some() || matches!(cfg.surface, Surface::Midnight | Surface::Custom);
    let explicit = accent.is_some()
        || cfg.accent == Accent::Custom
        || (tinted && cfg.accent != Accent::System);
    let color = color.map(|c| {
        if explicit {
            accent_border(rgb(c), v.panel_fill)
        } else {
            rgb(c)
        }
    });
    let mut v = with_accent(v, color);
    if tinted {
        v.hyperlink_color = make_readable(v.hyperlink_color, v.panel_fill, 4.5);
        v.text_cursor.stroke.color = make_readable(v.selection.bg_fill, v.extreme_bg_color, 3.0);
    }
    v
}

pub(crate) fn accent_color(
    accent: Accent,
    custom: Option<AccentColor>,
    system: SystemColors,
) -> Option<AccentColor> {
    match accent {
        Accent::System => system.accent,
        Accent::Blue => Some(AccentColor::BLUE),
        Accent::Teal => Some(AccentColor([0, 136, 122])),
        Accent::Violet => Some(AccentColor([133, 87, 206])),
        Accent::Amber => Some(AccentColor([207, 123, 32])),
        Accent::Custom => Some(custom.unwrap_or(AccentColor::BLUE)),
    }
}

/// Use the surface tone for a neutral thumb, independent of the track's accent.
pub(crate) fn switch_thumb(visuals: &Visuals, track: &WidgetVisuals) -> (Color32, Stroke) {
    let fill = Color32::from_gray(if visuals.dark_mode { 36 } else { 248 });
    let edge = mix(fill, readable_on(fill), 0.22);
    let rim = make_readable(edge, track.bg_fill, 3.0);
    (fill, Stroke::new(track.fg_stroke.width, rim))
}

pub(crate) fn quiet_text(v: &Visuals) -> Color32 {
    let gray = if v.dark_mode { 150 } else { 110 };
    make_readable(Color32::from_gray(gray), v.panel_fill, 4.5)
}

pub(crate) fn admin_link_color(panel: Color32, hover: f32) -> Color32 {
    let light_gray = (175.0 + 70.0 * hover) as u8;
    let gray = if readable_on(panel) == Color32::WHITE {
        light_gray
    } else {
        255 - light_gray
    };
    make_readable(Color32::from_gray(gray), panel, 4.5)
}

pub(crate) fn accent_border(color: Color32, panel: Color32) -> Color32 {
    make_readable(color, panel, 2.0)
}

fn with_accent(mut visuals: Visuals, accent: Option<Color32>) -> Visuals {
    let panel = visuals.panel_fill;
    let accent = accent.filter(|color| contrast_ratio(*color, panel) >= MIN_ACCENT_CONTRAST);

    if let Some(accent) = accent {
        let on_accent = readable_on(accent);
        // Text on the panel needs more contrast than a fill does, so a pale
        // accent is darkened until it reads as a link.
        let as_text = make_readable(accent, panel, MIN_TEXT_CONTRAST);

        visuals.selection.bg_fill = accent;
        visuals.selection.stroke = Stroke::new(1.0_f32, on_accent);
        visuals.hyperlink_color = as_text;
        visuals.widgets.active.bg_fill = accent;
        visuals.widgets.active.weak_bg_fill = accent;
        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, on_accent);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, accent);
        visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, accent);
    }

    visuals
}

#[cfg(windows)]
static WATCHED: OnceLock<Arc<Shared>> = OnceLock::new();

/// Receives the broadcast Windows sends when colours change.
///
/// A message-only window would not do: broadcasts go to top-level windows
/// only, and a message-only window is not one. This one is top-level and
/// never shown.
#[cfg(windows)]
unsafe extern "system" fn watcher_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_SETTINGCHANGE {
        if let Some(shared) = WATCHED.get() {
            shared.theme_dirty.store(true, Ordering::SeqCst);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Start watching for theme and accent changes.
///
/// Must be called from a thread that pumps messages, which the worker already
/// does for the tray icon and the hook.
#[cfg(windows)]
pub fn install_watcher(shared: Arc<Shared>) {
    let _ = WATCHED.set(shared);
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            crate::diag::log("theme watcher: no module handle");
            return;
        };
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(watcher_proc),
            hInstance: instance,
            lpszClassName: w!("rasklad-settings-watch"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            crate::diag::log("theme watcher: could not register the class");
            return;
        }
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("rasklad-settings-watch"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        );
        match hwnd {
            Ok(_) => crate::diag::log("theme watcher installed"),
            Err(e) => crate::diag::log(&format!("theme watcher: {e:?}")),
        }
    }
}

/// How long a theme change takes to fade, in seconds.
pub const FADE_SECONDS: f64 = 0.18;

/// Blend two palettes. `t` runs from 0 (the old one) to 1 (the new one).
///
/// Only colours are blended; shapes, shadows and flags come from the new
/// palette, since animating a corner radius or a shadow offset is not what a
/// theme change is about.
pub fn lerp(from: &Visuals, to: &Visuals, t: f32) -> Visuals {
    let mut out = to.clone();
    out.override_text_color = match (from.override_text_color, to.override_text_color) {
        (Some(a), Some(b)) => Some(mix(a, b, t)),
        _ => to.override_text_color,
    };
    out.widgets.noninteractive =
        lerp_widget(&from.widgets.noninteractive, &to.widgets.noninteractive, t);
    out.widgets.inactive = lerp_widget(&from.widgets.inactive, &to.widgets.inactive, t);
    out.widgets.hovered = lerp_widget(&from.widgets.hovered, &to.widgets.hovered, t);
    out.widgets.active = lerp_widget(&from.widgets.active, &to.widgets.active, t);
    out.widgets.open = lerp_widget(&from.widgets.open, &to.widgets.open, t);
    out.selection.bg_fill = mix(from.selection.bg_fill, to.selection.bg_fill, t);
    out.selection.stroke.color = mix(from.selection.stroke.color, to.selection.stroke.color, t);
    out.hyperlink_color = mix(from.hyperlink_color, to.hyperlink_color, t);
    out.faint_bg_color = mix(from.faint_bg_color, to.faint_bg_color, t);
    out.extreme_bg_color = mix(from.extreme_bg_color, to.extreme_bg_color, t);
    out.code_bg_color = mix(from.code_bg_color, to.code_bg_color, t);
    out.warn_fg_color = mix(from.warn_fg_color, to.warn_fg_color, t);
    out.error_fg_color = mix(from.error_fg_color, to.error_fg_color, t);
    out.window_fill = mix(from.window_fill, to.window_fill, t);
    out.window_stroke.color = mix(from.window_stroke.color, to.window_stroke.color, t);
    out.panel_fill = mix(from.panel_fill, to.panel_fill, t);
    out.text_cursor.stroke.color = mix(
        from.text_cursor.stroke.color,
        to.text_cursor.stroke.color,
        t,
    );
    out
}

fn lerp_widget(from: &WidgetVisuals, to: &WidgetVisuals, t: f32) -> WidgetVisuals {
    WidgetVisuals {
        bg_fill: mix(from.bg_fill, to.bg_fill, t),
        weak_bg_fill: mix(from.weak_bg_fill, to.weak_bg_fill, t),
        bg_stroke: Stroke::new(
            to.bg_stroke.width,
            mix(from.bg_stroke.color, to.bg_stroke.color, t),
        ),
        fg_stroke: Stroke::new(
            to.fg_stroke.width,
            mix(from.fg_stroke.color, to.fg_stroke.color, t),
        ),
        ..*to
    }
}

/// Ease in and out, so the fade does not start and stop abruptly.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Windows stores the accent as `0xAABBGGRR`: red in the low byte.
pub fn from_abgr(value: u32) -> (u8, u8, u8) {
    (
        (value & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        ((value >> 16) & 0xFF) as u8,
    )
}

#[cfg(windows)]
fn accent_rgb() -> Option<(u8, u8, u8)> {
    use winreg::enums::HKEY_CURRENT_USER;

    let key = winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\DWM")
        .ok()?;
    let value: u32 = key.get_value("AccentColor").ok()?;
    Some(from_abgr(value))
}

/// WCAG relative luminance.
fn luminance(colour: Color32) -> f32 {
    let channel = |value: u8| {
        let v = value as f32 / 255.0;
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(colour.r()) + 0.7152 * channel(colour.g()) + 0.0722 * channel(colour.b())
}

/// WCAG contrast ratio, from 1.0 (identical) to 21.0 (black on white).
fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (high, low) = if la > lb { (la, lb) } else { (lb, la) };
    (high + 0.05) / (low + 0.05)
}

/// Black or white, whichever reads better on `background`.
pub(crate) fn readable_on(background: Color32) -> Color32 {
    if contrast_ratio(background, Color32::BLACK) >= contrast_ratio(background, Color32::WHITE) {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

/// Move `colour` towards black or white until it reads on `panel`.
pub(crate) fn make_readable(colour: Color32, panel: Color32, wanted: f32) -> Color32 {
    if contrast_ratio(colour, panel) >= wanted {
        return colour;
    }
    let target = readable_on(panel);
    let mut best = colour;
    for step in 1..=10 {
        let mixed = mix(colour, target, step as f32 / 10.0);
        if contrast_ratio(mixed, panel) >= wanted {
            return mixed;
        }
        best = mixed;
    }
    best
}

pub(crate) fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let blend = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(
        blend(a.r(), b.r()),
        blend(a.g(), b.g()),
        blend(a.b(), b.b()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(light: bool) -> SystemColors {
        SystemColors {
            light,
            accent: None,
        }
    }

    fn build(light: bool, accent: Option<(u8, u8, u8)>) -> Visuals {
        with_accent(
            surface_visuals(Surface::System, None, light),
            accent.map(|(r, g, b)| Color32::from_rgb(r, g, b)),
        )
    }

    #[test]
    fn admin_link_stays_readable_while_hovering() {
        for panel in [
            Visuals::dark().panel_fill,
            Visuals::light().panel_fill,
            Color32::from_gray(118),
            Color32::from_rgb(90, 113, 210),
        ] {
            for hover in [0.0, 0.25, 0.5, 0.75, 1.0] {
                assert!(contrast_ratio(admin_link_color(panel, hover), panel) >= 4.5);
            }
        }
        for panel in [Visuals::dark().panel_fill, Visuals::light().panel_fill] {
            assert_ne!(admin_link_color(panel, 0.0), admin_link_color(panel, 1.0));
        }
    }

    #[test]
    fn explicit_light_and_dark_use_the_original_full_palettes() {
        for (surface, base) in [
            (Surface::Light, Visuals::light()),
            (Surface::Dark, Visuals::dark()),
        ] {
            let v = surface_visuals(surface, None, base.dark_mode);
            assert_eq!(v, base);
            assert_eq!(v, surface_visuals(Surface::System, None, !base.dark_mode));
        }
    }

    #[test]
    fn original_dark_and_light_colors_survive_an_independent_accent() {
        for light in [false, true] {
            let base = if light {
                Visuals::light()
            } else {
                Visuals::dark()
            };
            for surface in [
                Surface::System,
                if light { Surface::Light } else { Surface::Dark },
            ] {
                // In explicit mode Windows can be set to the opposite theme.
                let system = SystemColors {
                    light: if surface == Surface::System {
                        light
                    } else {
                        !light
                    },
                    accent: None,
                };
                let cfg = Config {
                    surface,
                    ..Config::default()
                };
                assert_eq!(preview(&cfg, None, None, system), base);
                // Old builders changed just these fields when given Windows blue.
                let blue = rgb(AccentColor::BLUE);
                let mut expected = base.clone();
                expected.selection.bg_fill = blue;
                expected.selection.stroke = Stroke::new(1.0_f32, Color32::BLACK);
                expected.hyperlink_color = blue;
                expected.widgets.active.bg_fill = blue;
                expected.widgets.active.weak_bg_fill = blue;
                expected.widgets.active.fg_stroke = expected.selection.stroke;
                expected.widgets.active.bg_stroke = Stroke::new(1.0_f32, blue);
                expected.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, blue);
                let chosen = Config {
                    accent: Accent::Blue,
                    ..cfg.clone()
                };
                assert_eq!(preview(&chosen, None, None, system), expected);
                assert_eq!(
                    preview(
                        &cfg,
                        None,
                        None,
                        SystemColors {
                            accent: Some(AccentColor::BLUE),
                            ..system
                        }
                    ),
                    expected
                );
            }
        }
    }

    #[test]
    fn custom_background_and_accent_preview_match_the_saved_palette() {
        let cfg = Config {
            accent: Accent::Teal,
            surface: Surface::Midnight,
            ..Config::default()
        };
        let accent = AccentColor([255, 104, 0]);
        for surface in [
            AccentColor([119, 119, 119]),
            AccentColor([119, 0, 255]),
            AccentColor([253, 250, 210]),
        ] {
            let v = preview(&cfg, Some(accent), Some(surface), system(false));
            let saved = Config {
                accent: Accent::Custom,
                custom_accent: Some(accent),
                surface: Surface::Custom,
                custom_surface: Some(surface),
                ..cfg.clone()
            };
            assert_eq!(v, preview(&saved, None, None, system(true)));
            assert_eq!(v.panel_fill, rgb(surface));
            assert_eq!(v.window_fill, v.panel_fill);
            assert!(contrast_ratio(v.text_color(), v.panel_fill) >= 4.5);
            assert!(contrast_ratio(v.text_color(), v.extreme_bg_color) >= 4.5);
            for w in [
                v.widgets.inactive,
                v.widgets.hovered,
                v.widgets.active,
                v.widgets.open,
            ] {
                assert!(contrast_ratio(w.fg_stroke.color, w.bg_fill) >= 4.5);
            }
            assert!(contrast_ratio(v.hyperlink_color, v.panel_fill) >= 4.5);
        }
    }

    #[test]
    fn neutral_controls_remain_readable_across_midtones() {
        for gray in (0..=255).step_by(2) {
            for panel in [Color32::from_gray(gray), Color32::from_rgb(70, gray, 140)] {
                let v = tinted_surface(panel);
                for state in [
                    v.widgets.noninteractive,
                    v.widgets.inactive,
                    v.widgets.hovered,
                    v.widgets.open,
                ] {
                    assert!(
                        contrast_ratio(state.fg_stroke.color, panel) >= 4.5,
                        "{panel:?}"
                    );
                    assert!(contrast_ratio(state.fg_stroke.color, state.bg_fill) >= 4.5);
                }
                assert!(contrast_ratio(v.text_color(), v.extreme_bg_color) >= 4.5);
            }
        }
    }

    #[test]
    fn midnight_is_a_deep_violet_near_the_dark_panel() {
        let v = surface_visuals(Surface::Midnight, None, true);
        let panel = v.panel_fill;
        assert!(v.dark_mode);
        assert!(panel.b() > panel.r() && panel.r() > panel.g());
        assert!(contrast_ratio(panel, Visuals::dark().panel_fill) < 1.2);
    }

    #[test]
    fn switch_thumb_keeps_its_tone_and_a_clear_outline_on_any_track() {
        let purple = AccentColor([133, 87, 206]);
        let pale = AccentColor([252, 240, 216]);
        let deep = AccentColor([12, 4, 23]);
        for (surface, custom) in [
            (Surface::Light, None),
            (Surface::Dark, None),
            (Surface::Midnight, None),
            (Surface::Custom, Some(pale)),
            (Surface::Custom, Some(deep)),
            (Surface::Custom, Some(AccentColor([118, 118, 118]))),
        ] {
            for accent in [purple, pale, deep] {
                let v = preview(
                    &Config {
                        surface,
                        custom_surface: custom,
                        ..Config::default()
                    },
                    Some(accent),
                    None,
                    system(true),
                );
                for on in [false, true] {
                    for mut state in [v.widgets.inactive, v.widgets.hovered, v.widgets.active] {
                        if on {
                            state.bg_fill = v.selection.bg_fill;
                            state.fg_stroke = v.selection.stroke;
                        }
                        let (fill, rim) = switch_thumb(&v, &state);
                        assert_eq!(fill.r(), fill.g());
                        assert_eq!(fill.g(), fill.b());
                        assert!(if v.dark_mode {
                            fill.r() < 60
                        } else {
                            fill.r() > 230
                        });
                        assert!(contrast_ratio(rim.color, state.bg_fill) >= 3.0);
                    }
                }
            }
        }
        let v = preview(&Config::default(), Some(purple), None, system(true));
        assert_eq!(v.selection.bg_fill, rgb(purple));
        assert_eq!(
            switch_thumb(&v, &v.widgets.active).0,
            Color32::from_gray(248)
        );
    }

    /// The accent of the machine this was written on: a muted green.
    const GREEN: (u8, u8, u8) = (0x48, 0x68, 0x60);

    #[test]
    fn all_fixed_accents_keep_the_light_and_dark_palettes_readable() {
        for preset in [Accent::Blue, Accent::Teal, Accent::Violet, Accent::Amber] {
            for light in [false, true] {
                let AccentColor([r, g, b]) = accent_color(preset, None, system(light)).unwrap();
                let color = Color32::from_rgb(r, g, b);
                let visual = build(light, Some((r, g, b)));
                let base = build(light, None);
                assert_eq!(visual.panel_fill, base.panel_fill);
                assert_eq!(visual.selection.bg_fill, color);
                assert!(contrast_ratio(visual.selection.stroke.color, color) >= 4.5);
                assert!(
                    contrast_ratio(visual.hyperlink_color, visual.panel_fill) >= MIN_TEXT_CONTRAST
                );
            }
        }
    }

    #[test]
    fn picker_border_keeps_a_visible_edge_at_either_background() {
        assert_eq!(
            accent_color(Accent::Custom, None, system(false)),
            Some(AccentColor::BLUE)
        );
        let color = AccentColor([180, 90, 207]);
        assert_eq!(
            accent_color(Accent::Custom, Some(color), system(true)),
            Some(color)
        );
        for visuals in [Visuals::light(), Visuals::dark()] {
            let panel = visuals.panel_fill;
            assert!(contrast_ratio(accent_border(panel, panel), panel) >= 2.0);
        }
    }

    #[test]
    fn the_accent_is_stored_backwards() {
        // 0xAABBGGRR, red in the low byte.
        assert_eq!(from_abgr(0xFF60_6848), GREEN);
        assert_eq!(from_abgr(0xFF00_0000), (0, 0, 0));
        assert_eq!(from_abgr(0xFF00_00FF), (255, 0, 0));
    }

    #[test]
    fn text_on_the_accent_is_picked_for_contrast() {
        assert_eq!(
            readable_on(Color32::from_rgb(250, 230, 120)),
            Color32::BLACK
        );
        assert_eq!(readable_on(Color32::from_rgb(20, 30, 90)), Color32::WHITE);
    }

    #[test]
    fn an_accent_the_same_colour_as_the_panel_is_ignored() {
        let panel = Visuals::dark().panel_fill;
        let near = (
            panel.r().saturating_add(6),
            panel.g().saturating_add(6),
            panel.b().saturating_add(6),
        );
        let visuals = build(false, Some(near));
        // The neutral palette is left alone.
        assert_eq!(visuals.selection.bg_fill, Visuals::dark().selection.bg_fill);
    }

    #[test]
    fn a_usable_accent_colours_the_selection() {
        let visuals = build(false, Some(GREEN));
        let accent = Color32::from_rgb(GREEN.0, GREEN.1, GREEN.2);
        assert_eq!(visuals.selection.bg_fill, accent);
        assert_eq!(visuals.widgets.active.bg_fill, accent);
        // Text drawn on the accent is chosen, not inherited from the theme.
        let on_accent = visuals.selection.stroke.color;
        assert!(on_accent == Color32::BLACK || on_accent == Color32::WHITE);
        assert!(contrast_ratio(on_accent, accent) >= 4.5);
    }

    #[test]
    fn a_pale_accent_is_darkened_before_it_is_used_as_text() {
        // A light blue that reads as a fill but not as a link on white.
        let pale = (120, 180, 240);
        let visuals = build(true, Some(pale));
        let accent = Color32::from_rgb(pale.0, pale.1, pale.2);
        let panel = visuals.panel_fill;
        assert_eq!(visuals.selection.bg_fill, accent);
        assert!(contrast_ratio(visuals.hyperlink_color, panel) >= MIN_TEXT_CONTRAST);
        // Darkened, not replaced: it still has to look like the accent.
        assert!(luminance(visuals.hyperlink_color) < luminance(accent));
    }

    #[test]
    fn blending_ends_on_the_target_palette() {
        let dark = Visuals::dark();
        let light = Visuals::light();
        let start = lerp(&dark, &light, 0.0);
        let end = lerp(&dark, &light, 1.0);
        assert_eq!(start.panel_fill, dark.panel_fill);
        assert_eq!(end.panel_fill, light.panel_fill);
        assert_eq!(end.widgets.inactive.bg_fill, light.widgets.inactive.bg_fill);
        assert_eq!(end.selection.bg_fill, light.selection.bg_fill);
        assert_eq!(end.window_stroke.color, light.window_stroke.color);
    }

    #[test]
    fn blending_passes_through_the_middle() {
        let dark = Visuals::dark();
        let light = Visuals::light();
        let mid = lerp(&dark, &light, 0.5);
        assert_ne!(mid.panel_fill, dark.panel_fill);
        assert_ne!(mid.panel_fill, light.panel_fill);
        assert!(luminance(mid.panel_fill) > luminance(dark.panel_fill));
        assert!(luminance(mid.panel_fill) < luminance(light.panel_fill));
    }

    #[test]
    fn easing_starts_and_ends_flat() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        // Slower than linear at the start, faster towards the end.
        assert!(ease(0.25) < 0.25);
        assert!(ease(0.75) > 0.75);
        // Out of range input is clamped, not extrapolated.
        assert_eq!(ease(-1.0), 0.0);
        assert_eq!(ease(2.0), 1.0);
    }

    #[test]
    fn title_tint_does_not_change_panel_or_control_colors() {
        for surface in Surface::ALL {
            let cfg = Config {
                surface,
                accent: Accent::Blue,
                ..Config::default()
            };
            let mut titled = cfg.clone();
            titled.title_bar = crate::config::TitleBar {
                keep_system: false,
                amount: 62,
            };
            assert_eq!(
                preview(&cfg, None, None, system(false)),
                preview(&titled, None, None, system(false))
            );
        }
    }

    #[test]
    fn without_an_accent_nothing_changes() {
        let plain = build(true, None);
        assert_eq!(plain.selection.bg_fill, Visuals::light().selection.bg_fill);
    }
}
