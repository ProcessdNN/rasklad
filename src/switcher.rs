//! Layout switching for the foreground window.
//!
//! The first implementation injected the system's own switch hotkey
//! (Alt+Shift) with `SendInput`. That silently does nothing when that hotkey
//! is unbound — which is common on Windows 10/11, where only Win+Space is
//! guaranteed to work. So instead we ask the foreground window to activate
//! the next layout directly (`WM_INPUTLANGCHANGEREQUEST`): no synthetic keys,
//! no language-switcher overlay, and it works for our own window too.
//!
//! `SendInput` is only the fallback, for the one case the message cannot
//! cover: an elevated foreground window rejects it (UIPI).

#![cfg(windows)]

use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};

/// dwExtraInfo tag stamped on every keystroke we inject, so the keyboard
/// hook can tell our own synthetic input from injected input coming from
/// elsewhere (VMs, RDP, AutoHotkey) — which we deliberately do NOT ignore.
pub const INJECTED_TAG: usize = 0x524B4C44; // "RKLD"

/// Switch the keyboard layout of the foreground window to the next one.
///
/// Runs on the hotkey action thread, never the hook callback.
pub fn switch_layout(fg: HWND, current: impl Fn() -> bool) {
    if matches!(switch_via_message(fg, &current), MessageOutcome::Fallback) && current() {
        switch_via_hotkey(&current);
    }
}

enum MessageOutcome {
    Applied,
    Fallback,
    Stale,
}

/// Ask the foreground window to activate `next_layout`.
fn switch_via_message(fg: HWND, current: &impl Fn() -> bool) -> MessageOutcome {
    unsafe {
        let tid = GetWindowThreadProcessId(fg, None);
        if tid == 0 {
            return MessageOutcome::Fallback;
        }
        let Some(next) = next_layout(GetKeyboardLayout(tid)) else {
            return MessageOutcome::Fallback;
        };
        if !current() {
            return MessageOutcome::Stale;
        }
        if PostMessageW(
            Some(fg),
            WM_INPUTLANGCHANGEREQUEST,
            WPARAM(0),
            LPARAM(next.0 as isize),
        )
        .is_err()
        {
            return MessageOutcome::Fallback;
        }
        // The target thread applies it when it next pumps messages; a busy
        // UI thread can take a while, so allow up to ~200 ms before giving
        // up. Waiting here is safe (helper thread). Applying it late is
        // harmless: the message carries the exact layout, so it cannot
        // double-toggle.
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            if !current() {
                return MessageOutcome::Stale;
            }
            if GetKeyboardLayout(tid) == next {
                crate::diag::log("switch: ok via message");
                return MessageOutcome::Applied;
            }
        }
        crate::diag::log("switch: message not confirmed");
        MessageOutcome::Fallback
    }
}

/// Layout after `current` in the installed list, wrapping around.
fn next_layout(current: HKL) -> Option<HKL> {
    unsafe {
        let count = GetKeyboardLayoutList(None);
        if count < 2 {
            return None;
        }
        let mut list = vec![HKL::default(); count as usize];
        let n = GetKeyboardLayoutList(Some(&mut list));
        if n <= 0 {
            return None;
        }
        list.truncate(n as usize);
        let pos = list.iter().position(|h| *h == current)?;
        Some(list[(pos + 1) % list.len()])
    }
}

/// Fallback: inject Win+Space — the one switch shortcut that always works and
/// cannot be unbound. It does flash the language overlay, so it is only used
/// when the message above could not be delivered.
fn switch_via_hotkey(current: &impl Fn() -> bool) {
    send_combo(&[VK_LWIN.0], VK_SPACE.0, current);
}

/// Inject one tagged Caps tap on the hotkey action thread. SendInput must
/// not run on the hook thread because it re-enters the input pipeline.
pub fn toggle_caps(current: impl Fn() -> bool) {
    send(&[(VK_CAPITAL.0, true), (VK_CAPITAL.0, false)], &current);
}

/// Press mods, tap `key`, release mods.
fn send_combo(mods: &[u16], key: u16, current: &impl Fn() -> bool) {
    let mut seq = Vec::with_capacity(2 + mods.len() * 2);
    for &m in mods {
        seq.push((m, true));
    }
    seq.push((key, true));
    seq.push((key, false));
    for &m in mods.iter().rev() {
        seq.push((m, false));
    }
    send(&seq, current);
}

fn send(seq: &[(u16, bool)], current: &impl Fn() -> bool) {
    let inputs: Vec<INPUT> = seq
        .iter()
        .map(|&(vk, down)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: if down {
                        KEYBD_EVENT_FLAGS(0)
                    } else {
                        KEYEVENTF_KEYUP
                    },
                    time: 0,
                    dwExtraInfo: INJECTED_TAG,
                },
            },
        })
        .collect();
    // SendInput has no target window. Recheck after preparing the input.
    if current() {
        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}
