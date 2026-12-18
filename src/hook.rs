//! Low-level keyboard hook (WH_KEYBOARD_LL) running on the worker thread's
//! message loop. It watches for the configured hotkey, suppresses it and
//! triggers a layout switch. Only keystrokes we injected ourselves
//! (tagged in dwExtraInfo by switcher) are ignored — injected input from
//! other sources (VMs, RDP, AutoHotkey) is treated as real keys, so the
//! hotkey also works on remote/virtual machines.
//!
//! Modifiers come from Windows. Only keys we suppress need local state:
//! repeats and releases follow their first press, including during Record.

#![cfg(windows)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::hook_policy::{ActionScope, Binding, Effect, Presses};
use crate::hotkey::Modifiers;
use crate::shared::{CaptureResult, Shared};
use crate::{switcher, vk};

// Totals only, per process. No key values, timestamps, or unrelated input.
static TRIGGER_DOWNS: AtomicU32 = AtomicU32::new(0);
static SUPPRESSED_DOWNS: AtomicU32 = AtomicU32::new(0);
static SWITCHES: AtomicU32 = AtomicU32::new(0);
static CAPS_TOGGLES: AtomicU32 = AtomicU32::new(0);
static UNQUEUED: AtomicU32 = AtomicU32::new(0);

pub fn trigger_report() -> String {
    format!(
        "Trigger downs (including repeats): {}; suppressed: {}; switch queued: {}; caps queued: {}; not queued: {}",
        TRIGGER_DOWNS.load(Relaxed), SUPPRESSED_DOWNS.load(Relaxed), SWITCHES.load(Relaxed),
        CAPS_TOGGLES.load(Relaxed), UNQUEUED.load(Relaxed),
    )
}

struct Input {
    shared: Arc<Shared>,
    effects: SyncSender<QueuedEffect>,
    presses: Presses,
}

enum QueuedEffect {
    Switch(ActionScope),
    ToggleCaps(ActionScope),
    Record(u32, CaptureResult),
}

fn foreground() -> usize {
    unsafe { GetForegroundWindow().0 as usize }
}

fn scoped_effect(effect: Effect, binding: Binding) -> Option<QueuedEffect> {
    Some(match effect {
        Effect::Switch => {
            QueuedEffect::Switch(ActionScope::new(foreground(), binding, Instant::now())?)
        }
        Effect::ToggleCaps => {
            QueuedEffect::ToggleCaps(ActionScope::new(foreground(), binding, Instant::now())?)
        }
        Effect::Record(session, result) => QueuedEffect::Record(session, result),
    })
}

const M_CTRL: u8 = 1;
const M_ALT: u8 = 2;
const M_SHIFT: u8 = 4;
const M_WIN: u8 = 8;

thread_local! {
    static INPUT: RefCell<Option<Input>> = const { RefCell::new(None) };
}

fn mod_bit(vk_code: u32) -> u8 {
    match vk_code {
        0x10 | 0xA0 | 0xA1 => M_SHIFT, // Shift / LShift / RShift
        0x11 | 0xA2 | 0xA3 => M_CTRL,  // Control / LControl / RControl
        0x12 | 0xA4 | 0xA5 => M_ALT,   // Menu / LMenu / RMenu
        0x5B | 0x5C => M_WIN,          // LWin / RWin
        _ => 0,
    }
}

/// Modifiers physically held right now, straight from the OS.
fn held_mods() -> u8 {
    unsafe {
        let mut m = 0u8;
        if GetAsyncKeyState(vk::VK_LWIN as i32) < 0 || GetAsyncKeyState(vk::VK_RWIN as i32) < 0 {
            m |= M_WIN;
        }
        if GetAsyncKeyState(vk::VK_SHIFT as i32) < 0 {
            m |= M_SHIFT;
        }
        if GetAsyncKeyState(vk::VK_CONTROL as i32) < 0 {
            m |= M_CTRL;
        }
        if GetAsyncKeyState(vk::VK_MENU as i32) < 0 {
            m |= M_ALT;
        }
        m
    }
}

/// Modifiers physically held right now — used by the in-window hotkey
/// capture, which cannot rely on the hook (see ui::App::poll_capture).
pub fn current_modifiers() -> Modifiers {
    modifiers_of(held_mods())
}

/// Is this key physically down right now?
pub fn key_down(vk_code: u32) -> bool {
    is_down(vk_code)
}

/// Is `vk` physically down right now? Used to tell a fresh press from
/// keyboard auto-repeat (a repeat arrives while the key is already down).
fn is_down(vk_code: u32) -> bool {
    unsafe { GetAsyncKeyState(vk_code as i32) < 0 }
}

fn modifiers_of(v: u8) -> Modifiers {
    Modifiers {
        ctrl: v & M_CTRL != 0,
        alt: v & M_ALT != 0,
        shift: v & M_SHIFT != 0,
        win: v & M_WIN != 0,
    }
}

/// Modifiers as the hotkey sees them for `vk_code`: the trigger key's own
/// modifier bit is stripped so a modifier used AS the trigger still matches.
fn mods_for(vk_code: u32) -> Modifiers {
    modifiers_of(held_mods() & !mod_bit(vk_code))
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let self_injected =
            (kb.flags & LLKHF_INJECTED).0 != 0 && kb.dwExtraInfo == switcher::INJECTED_TAG;
        if !self_injected {
            let key = kb.vkCode;
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let consumed = INPUT.with(|slot| {
                // A reentrant notification must not panic across the Win32 callback.
                let Ok(mut state) = slot.try_borrow_mut() else {
                    return false;
                };
                let Some(input) = state.as_mut() else {
                    return false;
                };
                let binding = input.shared.binding.get();
                let session = input.shared.recording.session();
                let trigger = down && session == 0 && key == binding.hotkey.vk;
                let own = input.presses.consume(
                    key,
                    down,
                    binding,
                    session,
                    || (is_down(key), mods_for(key)),
                    |effect| {
                        if let Effect::Record(session, CaptureResult::Cancelled) = effect {
                            input.shared.recording.cancel(session);
                            return true;
                        }
                        let sent = scoped_effect(effect, binding)
                            .is_some_and(|job| input.effects.try_send(job).is_ok());
                        if let (false, Effect::Record(session, _)) = (sent, effect) {
                            input.shared.recording.cancel(session);
                        }
                        if trigger {
                            match (sent, effect) {
                                (false, _) => {
                                    UNQUEUED.fetch_add(1, Relaxed);
                                }
                                (true, Effect::Switch) => {
                                    SWITCHES.fetch_add(1, Relaxed);
                                }
                                (true, Effect::ToggleCaps) => {
                                    CAPS_TOGGLES.fetch_add(1, Relaxed);
                                }
                                _ => {}
                            }
                        }
                        sent
                    },
                );
                if trigger {
                    TRIGGER_DOWNS.fetch_add(1, Relaxed);
                    if own {
                        SUPPRESSED_DOWNS.fetch_add(1, Relaxed);
                    }
                }
                own
            });
            if consumed {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Install the low-level keyboard hook. The returned HHOOK must stay alive
/// for the hook to remain installed.
pub fn install(shared: Arc<Shared>) -> windows::core::Result<HHOOK> {
    let (effects, queue) = sync_channel(32);
    let receiver = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("hotkey-actions".into())
        .spawn(move || {
            while let Ok(effect) = queue.recv() {
                match effect {
                    QueuedEffect::Switch(scope) => {
                        let current = || {
                            scope.is_current(foreground(), receiver.binding.get(), Instant::now())
                        };
                        if current() {
                            crate::diag::log("hotkey fired");
                            switcher::switch_layout(HWND(scope.foreground() as _), current);
                        }
                    }
                    QueuedEffect::ToggleCaps(scope) => {
                        let current = || {
                            scope.is_current(foreground(), receiver.binding.get(), Instant::now())
                        };
                        if current() {
                            switcher::toggle_caps(current);
                        }
                    }
                    QueuedEffect::Record(session, result) => {
                        receiver.recording.deliver(session, result)
                    }
                }
            }
        })
        .map_err(windows::core::Error::from)?;
    unsafe {
        let hmod = GetModuleHandleW(PCWSTR::null())?;
        let hook = SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_proc),
            Some(HINSTANCE(hmod.0)),
            0,
        );
        match &hook {
            Ok(h) => {
                INPUT.replace(Some(Input {
                    shared,
                    effects,
                    presses: Presses::default(),
                }));
                crate::diag::log(&format!("hook installed {:?}", h.0));
            }
            Err(e) => crate::diag::log(&format!("hook install FAILED: {e:?}")),
        }
        hook
    }
}

pub fn uninstall(hhk: HHOOK) {
    unsafe {
        let _ = UnhookWindowsHookEx(hhk);
        INPUT.take();
    }
}
