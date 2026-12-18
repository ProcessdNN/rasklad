//! Release winit's unused foreground raw keyboard registration. egui gets
//! normal keyboard messages and uses raw input only for mouse motion.

use std::mem::size_of;
use std::sync::OnceLock;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_REMOVE};

static REMOVAL: OnceLock<String> = OnceLock::new();

fn keyboard_removal() -> RAWINPUTDEVICE {
    RAWINPUTDEVICE {
        usUsagePage: 0x01, // Generic Desktop
        usUsage: 0x06,     // Keyboard
        dwFlags: RIDEV_REMOVE,
        hwndTarget: HWND::default(), // RIDEV_REMOVE requires a null target.
    }
}

/// Called from the app creator, after winit sets up its event loop.
pub fn release_winit_keyboard() {
    REMOVAL.get_or_init(|| {
        let request = [keyboard_removal()];
        match unsafe { RegisterRawInputDevices(&request, size_of::<RAWINPUTDEVICE>() as u32) } {
            Ok(()) => "accepted".to_owned(),
            Err(err) => format!("failed ({})", err.code()),
        }
    });
}

pub fn status() -> &'static str {
    REMOVAL.get().map_or("not requested", String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_the_generic_desktop_keyboard() {
        let device = keyboard_removal();
        assert_eq!((device.usUsagePage, device.usUsage), (1, 6));
        assert_eq!(device.dwFlags, RIDEV_REMOVE);
        assert!(device.hwndTarget.0.is_null());
    }
}
