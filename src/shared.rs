use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::Mutex;

use crate::config::Config;
use crate::hotkey::Hotkey;

/// Result of a hotkey-capture session in the keyboard hook.
#[derive(Clone, Copy, Debug)]
pub enum CaptureResult {
    Captured(Hotkey),
    Cancelled,
    /// The pressed combo is not usable as a hotkey; capture continues and
    /// the UI shows this hint.
    Rejected(&'static str),
}

/// State shared between the worker thread (hook + tray) and the egui thread.
pub struct Shared {
    pub config: Mutex<Config>,
    #[cfg(any(windows, test))]
    config_write: Mutex<()>,
    /// When true, the hook captures the next key instead of switching layout.
    pub capturing: AtomicBool,
    /// Set by the hook once the user pressed a key while capturing.
    pub capture: Mutex<Option<CaptureResult>>,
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
            config: Mutex::new(config),
            #[cfg(any(windows, test))]
            config_write: Mutex::new(()),
            capturing: AtomicBool::new(false),
            capture: Mutex::new(None),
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
            *self.config.lock().unwrap() = next;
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
