//! Tint the native caption without changing the app palette or Windows settings.

#[cfg(windows)]
use eframe::egui;
use egui::Color32;

use crate::{config::TitleBar, theme};

fn colors(panel: Color32, amount: u8) -> (Color32, Color32) {
    // Give light panels more room to darken while keeping dark ones off black.
    let brightness = egui::Rgba::from(panel).intensity();
    let max_shade = 0.35 + 0.20 * brightness;
    let shade = max_shade * f32::from(amount.min(100)) / 100.0;
    let fill = theme::mix(panel, Color32::BLACK, shade);
    (fill, theme::readable_on(fill))
}

pub(crate) fn tint(
    prefs: TitleBar,
    panel: Color32,
    high_contrast: bool,
) -> Option<(Color32, Color32)> {
    (!prefs.keep_system && !high_contrast).then(|| colors(panel, prefs.amount))
}

#[cfg(windows)]
pub(crate) use native::Native;

#[cfg(windows)]
mod native {
    use super::*;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_TEXT_COLOR,
    };
    use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetClassWord, GetWindowThreadProcessId, SystemParametersInfoW, GCW_ATOM,
        SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    #[derive(Default)]
    pub(crate) struct Native {
        applied: Option<(Color32, u8)>,
        windows_changed: bool,
        high_contrast: Option<bool>,
    }

    impl Native {
        pub(crate) fn windows_changed(&mut self) {
            self.windows_changed = true;
        }

        pub(crate) fn system_changed(&mut self) {
            self.high_contrast = None;
            self.windows_changed();
        }

        pub(crate) fn high_contrast(&mut self) -> bool {
            *self.high_contrast.get_or_insert_with(high_contrast)
        }

        pub(crate) fn sync(&mut self, frame: &eframe::Frame, prefs: TitleBar, panel: Color32) {
            let desired = (!prefs.keep_system && !self.high_contrast())
                .then_some((panel, prefs.amount.min(100)));
            if desired == self.applied && (desired.is_none() || !self.windows_changed) {
                return;
            }
            let Ok(handle) = frame.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(raw) = handle.as_raw() else {
                return;
            };
            let root = HWND(raw.hwnd.get() as *mut _);
            let wanted = desired.map(|(panel, amount)| colors(panel, amount));
            // eframe supplies the root HWND. Immediate child viewports share its
            // winit class and UI thread; tray and watcher windows do not.
            unsafe {
                let thread = GetCurrentThreadId();
                let process = GetCurrentProcessId();
                if !owned(root, thread, process) {
                    return;
                }
                apply(root, wanted);
                let class = GetClassWord(root, GCW_ATOM.0);
                if class != 0 {
                    let targets = Targets {
                        root,
                        thread,
                        process,
                        class,
                        wanted,
                    };
                    let _ = EnumThreadWindows(
                        thread,
                        Some(apply_child),
                        LPARAM((&raw const targets) as isize),
                    );
                }
            }
            self.windows_changed = false;
            self.applied = desired;
        }
    }

    fn high_contrast() -> bool {
        let mut info = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let unavailable = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                info.cbSize,
                Some((&raw mut info).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_err()
        };
        unavailable || info.dwFlags.contains(HCF_HIGHCONTRASTON)
    }

    struct Targets {
        root: HWND,
        thread: u32,
        process: u32,
        class: u16,
        wanted: Option<(Color32, Color32)>,
    }

    unsafe fn owned(hwnd: HWND, thread: u32, process: u32) -> bool {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid)) == thread && pid == process
    }

    unsafe extern "system" fn apply_child(hwnd: HWND, data: LPARAM) -> BOOL {
        // EnumThreadWindows invokes this synchronously while targets is alive.
        let targets = &*(data.0 as *const Targets);
        if hwnd != targets.root
            && owned(hwnd, targets.thread, targets.process)
            && GetClassWord(hwnd, GCW_ATOM.0) == targets.class
        {
            apply(hwnd, targets.wanted);
        }
        true.into()
    }

    unsafe fn apply(hwnd: HWND, wanted: Option<(Color32, Color32)>) {
        let set = |attr, color: Option<Color32>| {
            let value = color.map_or(DWMWA_COLOR_DEFAULT, colorref);
            DwmSetWindowAttribute(
                hwnd,
                attr,
                (&raw const value).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
        };
        write_pair(
            wanted,
            |c| set(DWMWA_CAPTION_COLOR, c),
            |c| set(DWMWA_TEXT_COLOR, c),
        );
    }
}

/// A system caption has no explicit foreground or background. Restore both
/// if the desktop cannot apply the pair, including on Windows 10.
fn write_pair(
    tint: Option<(Color32, Color32)>,
    mut background: impl FnMut(Option<Color32>) -> bool,
    mut foreground: impl FnMut(Option<Color32>) -> bool,
) {
    if tint.is_some_and(|(bg, fg)| background(Some(bg)) && foreground(Some(fg))) {
        return;
    }
    background(None);
    foreground(None);
}

fn colorref(rgb: Color32) -> u32 {
    u32::from_le_bytes([rgb.r(), rgb.g(), rgb.b(), 0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_mode_and_high_contrast_override_the_slider() {
        let panel = Color32::from_rgb(28, 37, 54);
        let custom = TitleBar::default();
        let system = TitleBar {
            keep_system: true,
            ..custom
        };
        assert_eq!(tint(custom, panel, false), Some(colors(panel, 67)));
        assert_eq!(tint(custom, panel, true), None);
        assert_eq!(tint(system, panel, false), None);
    }

    #[test]
    fn native_colors_reset_as_a_pair_after_a_partial_failure() {
        let custom = Some((Color32::DARK_BLUE, Color32::WHITE));
        for (wanted, accept_text) in [(None, true), (custom, true), (custom, false)] {
            let (mut fills, mut texts) = (Vec::new(), Vec::new());
            write_pair(
                wanted,
                |v| {
                    fills.push(v);
                    true
                },
                |v| {
                    texts.push(v);
                    accept_text
                },
            );
            let expected = wanted.filter(|_| accept_text);
            assert_eq!(fills.last(), Some(&expected.map(|(bg, _)| bg)));
            assert_eq!(texts.last(), Some(&expected.map(|(_, fg)| fg)));
            assert_eq!(
                fills.len(),
                if wanted.is_some() && !accept_text {
                    2
                } else {
                    1
                }
            );
        }
    }

    #[test]
    fn title_slider_darkens_the_pinned_light_and_dark_panels() {
        for (panel, shades) in [
            (egui::Visuals::light().panel_fill, [248, 159, 115]),
            (egui::Visuals::dark().panel_fill, [27, 21, 17]),
        ] {
            for (amount, gray) in [0, 67, 100].into_iter().zip(shades) {
                let (fill, ink) = colors(panel, amount);
                assert_eq!(fill, Color32::from_gray(gray));
                let luminance = egui::Rgba::from(fill).r();
                let contrast = match ink {
                    Color32::BLACK => (luminance + 0.05) / 0.05,
                    Color32::WHITE => 1.05 / (luminance + 0.05),
                    _ => panic!("Expected black or white title text"),
                };
                assert!(contrast >= 4.5, "Contrast was {contrast} at {amount}%");
            }
            assert_eq!(colors(panel, 255), colors(panel, 100));
        }
    }

    #[test]
    fn custom_title_tint_darkens_without_adding_color() {
        let panel = Color32::from_rgb(28, 37, 54);
        let mut previous = panel;
        for amount in 0..=100 {
            let (fill, _) = colors(panel, amount);
            assert!(fill.r() <= previous.r());
            assert!(fill.g() <= previous.g());
            assert!(fill.b() <= previous.b());
            assert!(fill.r() <= fill.g() && fill.g() <= fill.b());
            previous = fill;
        }
        assert_eq!(colors(panel, 0).0, panel);
        assert_ne!(previous, panel);
        assert_ne!(previous, Color32::BLACK);
        assert_eq!(colorref(panel), 0x0036251C);
    }
}
