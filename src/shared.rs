use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use crate::config::Config;
use crate::hotkey::Hotkey;

/// Result of a hotkey-capture session in the keyboard hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureResult {
    Captured(Hotkey),
    Cancelled,
    /// The pressed combo is not usable as a hotkey; capture continues and
    /// the UI shows this hint.
    Rejected(&'static str),
}

/// The UI owns session changes. A delayed result can only update the
/// session it came from. The hook reads the active ID without taking a lock.
#[derive(Default)]
pub struct Recording {
    active: AtomicU32,
    slot: Mutex<(u32, Option<CaptureResult>)>,
}

impl Recording {
    const CANCELLED: u32 = 1 << 31;

    pub fn begin(&self) {
        let mut slot = self.slot.lock().unwrap();
        slot.0 = ((slot.0 + 1) & !Self::CANCELLED).max(1);
        slot.1 = None;
        self.active.store(slot.0, Ordering::Release);
    }

    pub fn stop(&self) {
        let mut slot = self.slot.lock().unwrap();
        self.active.store(0, Ordering::Release);
        slot.1 = None;
    }

    pub fn session(&self) -> u32 {
        let active = self.active.load(Ordering::Acquire);
        if active & Self::CANCELLED == 0 {
            active
        } else {
            0
        }
    }

    /// Escape and queue failure can end capture without a blocking lock.
    /// Keep a cancellation marker for the UI, and never cancel a new session.
    #[cfg(any(windows, test))]
    pub fn cancel(&self, session: u32) {
        if session != 0 {
            let _ = self.active.compare_exchange(
                session,
                session | Self::CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    pub fn deliver(&self, session: u32, result: CaptureResult) {
        let mut slot = self.slot.lock().unwrap();
        if session == 0 {
            return;
        }
        let accepted = if matches!(result, CaptureResult::Rejected(_)) {
            session == self.session()
        } else {
            self.active
                .compare_exchange(session, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        };
        if accepted {
            slot.1 = Some(result);
        }
    }

    pub fn take(&self) -> Option<CaptureResult> {
        let mut slot = self.slot.lock().unwrap();
        let state = self.active.load(Ordering::Acquire);
        if state & Self::CANCELLED != 0 {
            self.active.store(0, Ordering::Release);
            slot.1 = None;
            Some(CaptureResult::Cancelled)
        } else {
            slot.1.take()
        }
    }
}

/// State shared between the worker thread (hook + tray) and the egui thread.
pub struct Shared {
    pub config: Mutex<Config>,
    #[cfg(any(windows, test))]
    pub binding: crate::hook_policy::ActiveBinding,
    #[cfg(any(windows, test))]
    config_write: Mutex<()>,
    pub recording: Recording,
    /// Worker thread id, used for PostThreadMessage wakeups.
    pub worker_tid: AtomicU32,
    /// One-off note about the autostart entry (stale path repaired at
    /// startup, or a repair that failed).
    pub autostart_note: Mutex<Option<String>>,
    /// An elevated helper is running: the Autostart window shows a waiting
    /// hint until the helper exits.
    pub autostart_pending: AtomicBool,
    /// Last autostart failure, shown in red until the window is reopened or
    /// an apply succeeds.
    pub autostart_error: Mutex<Option<String>>,
    /// A regular settings save failed. The old settings remain in effect.
    #[cfg(windows)]
    pub settings_save_failed: AtomicBool,
    /// Windows told us the theme or the accent changed.
    pub theme_dirty: AtomicBool,
}

impl Shared {
    pub fn new(config: Config) -> Self {
        Self {
            #[cfg(any(windows, test))]
            binding: crate::hook_policy::ActiveBinding::new(&config),
            config: Mutex::new(config),
            #[cfg(any(windows, test))]
            config_write: Mutex::new(()),
            recording: Recording::default(),
            worker_tid: AtomicU32::new(0),
            autostart_note: Mutex::new(None),
            autostart_pending: AtomicBool::new(false),
            autostart_error: Mutex::new(None),
            #[cfg(windows)]
            settings_save_failed: AtomicBool::new(false),
            theme_dirty: AtomicBool::new(false),
        }
    }

    #[cfg(windows)]
    pub fn update_config(&self, update: impl FnOnce(&Config) -> Config) -> std::io::Result<()> {
        self.persist_config(update, crate::config::save)
    }

    /// Serialize writers without blocking the keyboard hook on disk I/O.
    /// Readers see the previous settings until persistence succeeds.
    #[cfg(any(windows, test))]
    fn persist_config(
        &self,
        update: impl FnOnce(&Config) -> Config,
        save: impl FnOnce(&Config) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let _write = self.config_write.lock().unwrap();
        let current = self.config.lock().unwrap().clone();
        let next = update(&current);
        if next != current {
            save(&next)?;
            let mut cfg = self.config.lock().unwrap();
            self.binding.update(&next);
            *cfg = next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_transfer::Transfer;

    #[test]
    fn publishes_only_a_successful_save_and_skips_identical_updates() {
        let cfg = Config::default();
        let shared = Shared::new(cfg.clone());
        let enabled_off = Transfer {
            enabled: Some(false),
            ..Transfer::default()
        };

        let result = shared.persist_config(
            |current| enabled_off.apply(current),
            |next| {
                assert!(!next.enabled);
                assert_eq!(*shared.config.lock().unwrap(), cfg);
                Err(std::io::Error::other("save failed"))
            },
        );
        assert!(result.is_err());
        assert_eq!(*shared.config.lock().unwrap(), cfg);

        shared
            .persist_config(|current| enabled_off.apply(current), |_| Ok(()))
            .unwrap();
        assert_eq!(*shared.config.lock().unwrap(), enabled_off.apply(&cfg));

        shared
            .persist_config(
                |current| enabled_off.apply(current),
                |_| panic!("unchanged settings must not be written"),
            )
            .unwrap();
    }
}
