//! Pair releases with the presses this hook actually consumed. Windows
//! already tracks keys we passed through. Only suppressed presses are kept
//! here, plus the candidate for an explicitly requested recording session.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::config::{CapsCombo, Config};
use crate::hotkey::{Hotkey, Modifiers};
use crate::shared::CaptureResult;
use crate::vk;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub hotkey: Hotkey,
    combo: CapsCombo,
    enabled: bool,
    revision: u32,
}

/// Publish the small part of Config needed on the input thread as one
/// snapshot. Preserve the full configured VK, even for an invalid config.
pub struct ActiveBinding(AtomicU64);

impl ActiveBinding {
    // The full VK takes the high 32 bits and the flags take the low 8.
    const REVISION_STEP: u64 = 1 << 8;
    const REVISION_MASK: u64 = (u32::MAX as u64) & !(Self::REVISION_STEP - 1);

    fn pack(cfg: &Config) -> u64 {
        let hk = cfg.hotkey;
        let combo = match cfg.caps_combo {
            CapsCombo::Off => 0u64,
            CapsCombo::Shift => 1,
            CapsCombo::Ctrl => 2,
            CapsCombo::Alt => 3,
            CapsCombo::Win => 4,
        };
        u64::from(hk.vk) << 32
            | combo << 5
            | u64::from(hk.win) << 4
            | u64::from(hk.shift) << 3
            | u64::from(hk.alt) << 2
            | u64::from(hk.ctrl) << 1
            | u64::from(cfg.enabled)
    }

    pub fn new(cfg: &Config) -> Self {
        Self(AtomicU64::new(Self::pack(cfg)))
    }

    pub fn update(&self, cfg: &Config) {
        let next = Self::pack(cfg);
        let mut previous = self.0.load(Ordering::Relaxed);
        loop {
            if previous & !Self::REVISION_MASK == next {
                return;
            }
            let revision = previous.wrapping_add(Self::REVISION_STEP) & Self::REVISION_MASK;
            match self.0.compare_exchange_weak(
                previous,
                next | revision,
                Ordering::Release,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(observed) => previous = observed,
            }
        }
    }

    pub fn get(&self) -> Binding {
        let bits = self.0.load(Ordering::Acquire);
        Binding {
            enabled: bits & 1 != 0,
            revision: ((bits & Self::REVISION_MASK) / Self::REVISION_STEP) as u32,
            hotkey: Hotkey {
                vk: (bits >> 32) as u32,
                ctrl: bits & 2 != 0,
                alt: bits & 4 != 0,
                shift: bits & 8 != 0,
                win: bits & 16 != 0,
            },
            combo: match (bits >> 5) & 7 {
                1 => CapsCombo::Shift,
                2 => CapsCombo::Ctrl,
                3 => CapsCombo::Alt,
                4 => CapsCombo::Win,
                _ => CapsCombo::Off,
            },
        }
    }
}

/// Guard a queued action without retaining a window or publishing its identity.
pub struct ActionScope {
    foreground: NonZeroUsize,
    binding: Binding,
    deadline: Instant,
}

impl ActionScope {
    // Allow the existing 200 ms layout-message wait without running old input.
    const MAX_AGE: Duration = Duration::from_millis(300);

    pub fn new(foreground: usize, binding: Binding, now: Instant) -> Option<Self> {
        Some(Self {
            foreground: NonZeroUsize::new(foreground)?,
            binding,
            deadline: now + Self::MAX_AGE,
        })
    }

    pub fn foreground(&self) -> usize {
        self.foreground.get()
    }

    pub fn is_current(&self, foreground: usize, binding: Binding, now: Instant) -> bool {
        foreground == self.foreground()
            && binding.enabled
            && binding == self.binding
            && now < self.deadline
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Switch,
    ToggleCaps,
    Record(u32, CaptureResult),
}

#[derive(Default)]
pub struct Presses {
    consumed: [u64; 4],
    session: u32,
    candidate: Option<Hotkey>,
    finished: bool,
}

impl Presses {
    /// A modifier pressed during Record may never reach Windows. Include
    /// held modifiers that we suppressed when building the selected combo.
    fn recording_mods(&self, mut mods: Modifiers) -> Modifiers {
        let held = |key: u8| self.consumed[usize::from(key) / 64] & (1u64 << (key % 64)) != 0;
        mods.shift |= held(0x10) || held(0xa0) || held(0xa1);
        mods.ctrl |= held(0x11) || held(0xa2) || held(0xa3);
        mods.alt |= held(0x12) || held(0xa4) || held(0xa5);
        mods.win |= held(0x5b) || held(0x5c);
        mods
    }

    /// Returns true if this event belongs to the hook. An OS-held key
    /// without a consumed down is already owned by the normal input path.
    pub fn consume(
        &mut self,
        key: u32,
        down: bool,
        binding: Binding,
        session: u32,
        keyboard: impl FnOnce() -> (bool, Modifiers),
        dispatch: impl FnOnce(Effect) -> bool,
    ) -> bool {
        if self.session != session {
            self.session = session;
            self.candidate = None;
            self.finished = false;
        }
        let Ok(index) = u8::try_from(key) else {
            return false;
        };
        let word = usize::from(index) / 64;
        let bit = 1u64 << (index % 64);
        if self.consumed[word] & bit != 0 {
            if !down {
                self.consumed[word] &= !bit;
                if let Some(hk) = self.candidate.filter(|hk| hk.vk == key) {
                    self.candidate = None;
                    let result = match hk.validate() {
                        Ok(()) => CaptureResult::Captured(hk),
                        Err(hint) => CaptureResult::Rejected(hint),
                    };
                    let sent = dispatch(Effect::Record(session, result));
                    self.finished = !sent || matches!(result, CaptureResult::Captured(_));
                }
            }
            return true;
        }

        let recording = session != 0 && !self.finished;
        if !down || (!recording && (!binding.enabled || key != binding.hotkey.vk)) {
            return false;
        }
        let (already_down, mods) = keyboard();
        if already_down {
            return false;
        }

        let own = if recording {
            if key == vk::VK_ESCAPE {
                self.candidate = None;
                let _ = dispatch(Effect::Record(session, CaptureResult::Cancelled));
                self.finished = true;
            } else if !vk::is_modifier(key) {
                let mods = self.recording_mods(mods);
                self.candidate = Some(Hotkey {
                    vk: key,
                    ctrl: mods.ctrl,
                    alt: mods.alt,
                    shift: mods.shift,
                    win: mods.win,
                });
            }
            true
        } else if binding.hotkey.matches(key, mods) {
            dispatch(Effect::Switch)
        } else if key == vk::VK_CAPITAL {
            !binding.combo.matches(&mods) || dispatch(Effect::ToggleCaps)
        } else {
            false
        };
        if own {
            self.consumed[word] |= bit;
        }
        own
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::Recording;
    use crate::vk::{VK_CAPITAL as CAPS, VK_ESCAPE as ESC, VK_HOME as HOME, VK_SPACE as SPACE};

    const NONE: Modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };
    const WIN: Modifiers = Modifiers { win: true, ..NONE };

    #[test]
    fn pending_actions_require_the_same_window_before_the_deadline() {
        let binding = ActiveBinding::new(&Config::default()).get();
        let now = Instant::now();
        assert!(ActionScope::new(0, binding, now).is_none());
        let action = ActionScope::new(1, binding, now).unwrap();
        assert!(action.is_current(1, binding, now + Duration::from_millis(200)));
        assert!(!action.is_current(0, binding, now));
        assert!(!action.is_current(2, binding, now));
        assert!(!action.is_current(1, binding, now + ActionScope::MAX_AGE));
    }

    #[test]
    fn pending_actions_expire_on_binding_changes_even_if_restored() {
        let mut cfg = Config::default();
        let binding = ActiveBinding::new(&cfg);
        let now = Instant::now();
        let action = ActionScope::new(1, binding.get(), now).unwrap();
        cfg.start_minimized = !cfg.start_minimized;
        binding.update(&cfg);
        assert!(action.is_current(1, binding.get(), now));

        cfg.enabled = false;
        binding.update(&cfg);
        assert!(!action.is_current(1, binding.get(), now));
        cfg.enabled = true;
        binding.update(&cfg);
        assert!(!action.is_current(1, binding.get(), now));

        let action = ActionScope::new(1, binding.get(), now).unwrap();
        cfg.hotkey.vk = HOME;
        binding.update(&cfg);
        assert!(!action.is_current(1, binding.get(), now));
        cfg.hotkey.vk = CAPS;
        binding.update(&cfg);
        assert!(!action.is_current(1, binding.get(), now));
    }

    #[derive(Default)]
    struct Run {
        keys: Presses,
        cfg: Config,
        session: u32,
        effects: Vec<Effect>,
    }

    impl Run {
        fn key(&mut self, key: u32, down: bool, os_down: bool, mods: Modifiers) -> bool {
            self.keys.consume(
                key,
                down,
                ActiveBinding::new(&self.cfg).get(),
                self.session,
                || (os_down, mods),
                |effect| {
                    self.effects.push(effect);
                    true
                },
            )
        }
        fn up(&mut self, key: u32) -> bool {
            self.key(key, false, false, NONE)
        }
    }

    #[test]
    fn disabled_caps_passes_both_ways_even_if_enabled_mid_press() {
        let mut run = Run::default();
        run.cfg.enabled = false;
        assert!(!run.key(CAPS, true, false, NONE));
        run.cfg.enabled = true;
        assert!(!run.key(CAPS, true, true, NONE));
        assert!(!run.up(CAPS));
        assert!(run.effects.is_empty());
        assert!(run.key(CAPS, true, false, NONE));
        assert!(run.up(CAPS));
        assert_eq!(run.effects, [Effect::Switch]);
    }

    #[test]
    fn consumed_caps_keeps_its_repeat_and_up_when_disabled_or_rebound() {
        let mut run = Run::default();
        assert!(run.key(CAPS, true, false, NONE));
        run.cfg.enabled = false;
        run.cfg.hotkey.vk = HOME;
        assert!(run.key(CAPS, true, false, WIN));
        assert!(run.up(CAPS));
        assert!(!run.up(CAPS));
        assert!(!run.key(CAPS, true, false, NONE));
        assert_eq!(run.effects, [Effect::Switch]);
    }

    #[test]
    fn one_caps_combo_request_per_press_even_if_modifier_released() {
        let mut run = Run::default();
        run.cfg.caps_combo = CapsCombo::Win;
        assert!(run.key(CAPS, true, false, WIN));
        assert!(run.key(CAPS, true, true, WIN));
        assert!(run.key(CAPS, true, false, NONE));
        assert!(run.up(CAPS));
        assert_eq!(run.effects, [Effect::ToggleCaps]);
    }

    #[test]
    fn unbound_caps_combo_never_becomes_a_switch_on_repeat() {
        let mut run = Run::default();
        run.cfg.caps_combo = CapsCombo::Off;
        assert!(run.key(CAPS, true, false, WIN));
        assert!(run.key(CAPS, true, false, NONE));
        assert!(run.up(CAPS));
        assert!(run.effects.is_empty());
    }

    #[test]
    fn two_consumed_keys_keep_their_own_releases() {
        let mut run = Run::default();
        assert!(run.key(CAPS, true, false, NONE));
        run.cfg.hotkey.vk = SPACE;
        run.cfg.hotkey.ctrl = true;
        assert!(run.key(SPACE, true, false, CTRL));
        assert!(run.up(CAPS));
        assert!(run.up(SPACE));
        assert!(!run.up(SPACE));
        assert!(!run.key(CAPS, true, false, WIN));
        assert!(!run.up(CAPS));
        assert_eq!(run.effects, [Effect::Switch, Effect::Switch]);
    }

    #[test]
    fn pressing_a_modifier_or_starting_record_does_not_claim_a_passed_press() {
        let mut run = Run::default();
        run.cfg.hotkey.vk = SPACE;
        run.cfg.hotkey.ctrl = true;
        assert!(!run.key(SPACE, true, false, NONE));
        assert!(!run.key(SPACE, true, true, CTRL));
        run.session = 1;
        assert!(!run.key(SPACE, true, true, CTRL));
        assert!(!run.up(SPACE));
        assert!(!run.up(CAPS));
        assert!(run.effects.is_empty());
    }

    #[test]
    fn record_accepts_once_and_only_owns_up_if_it_owned_down() {
        let mut run = Run::default();
        assert!(run.key(CAPS, true, false, NONE));
        run.session = 1;
        assert!(run.up(CAPS));
        assert!(!run.up(HOME));
        assert!(run.key(HOME, true, false, NONE));
        assert!(run.key(HOME, true, false, WIN));
        assert!(run.up(HOME));
        assert!(!run.up(HOME));
        assert_eq!(
            run.effects,
            [
                Effect::Switch,
                Effect::Record(
                    1,
                    CaptureResult::Captured(Hotkey {
                        vk: HOME,
                        ..Hotkey::default()
                    })
                ),
            ]
        );
    }

    #[test]
    fn escape_and_hiding_drop_candidates_without_leaking_their_releases() {
        let mut run = Run {
            session: 8,
            ..Run::default()
        };
        assert!(run.key(CAPS, true, false, NONE));
        assert!(run.key(ESC, true, false, NONE));
        assert!(run.key(ESC, true, false, NONE));
        assert!(run.up(ESC));
        assert!(run.up(CAPS));
        assert_eq!(run.effects, [Effect::Record(8, CaptureResult::Cancelled)]);

        run.session = 10;
        assert!(run.key(CAPS, true, false, NONE));
        // The user closed and reopened Record between two keyboard events.
        run.session = 11;
        assert!(run.key(CAPS, true, false, NONE));
        assert!(run.up(CAPS));
        assert_eq!(run.effects.len(), 1);
    }

    #[test]
    fn record_keeps_a_suppressed_modifier_until_release() {
        let mut run = Run {
            session: 2,
            ..Run::default()
        };
        assert!(run.key(0xa2, true, false, NONE));
        assert!(run.key(SPACE, true, false, NONE));
        assert!(run.up(0xa2));
        assert!(run.up(SPACE));
        assert_eq!(
            run.effects,
            [Effect::Record(
                2,
                CaptureResult::Captured(Hotkey {
                    vk: SPACE,
                    ctrl: true,
                    ..Hotkey::default()
                })
            )]
        );
    }

    #[test]
    fn rejected_key_leaves_recording_active() {
        let mut run = Run {
            session: 9,
            ..Run::default()
        };
        assert!(run.key(SPACE, true, false, NONE));
        assert!(run.up(SPACE));
        assert!(matches!(
            run.effects[0],
            Effect::Record(9, CaptureResult::Rejected(_))
        ));
        assert!(run.key(CAPS, true, false, NONE));
        assert!(run.up(CAPS));
        assert_eq!(
            run.effects[1],
            Effect::Record(9, CaptureResult::Captured(Hotkey::default()))
        );
    }

    #[test]
    fn inactive_and_abandoned_sessions_cannot_publish_results() {
        let recording = Recording::default();
        recording.begin();
        let old = recording.session();
        recording.stop();
        recording.deliver(old, CaptureResult::Cancelled);
        recording.begin();
        let fresh = recording.session();
        assert_ne!(old, fresh);
        recording.deliver(old, CaptureResult::Cancelled);
        assert!(recording.take().is_none());
        assert_eq!(recording.session(), fresh);
        recording.deliver(fresh, CaptureResult::Rejected("hint"));
        assert_eq!(recording.take(), Some(CaptureResult::Rejected("hint")));
        assert_eq!(recording.session(), fresh);
        recording.deliver(fresh, CaptureResult::Captured(Hotkey::default()));
        assert_eq!(
            recording.take(),
            Some(CaptureResult::Captured(Hotkey::default()))
        );
        assert_eq!(recording.session(), 0);
    }

    #[test]
    fn cancellation_beats_late_results_and_cannot_cancel_the_next_session() {
        let recording = Recording::default();
        recording.begin();
        let old = recording.session();
        recording.deliver(old, CaptureResult::Rejected("stale hint"));
        recording.cancel(old);
        recording.deliver(old, CaptureResult::Captured(Hotkey::default()));
        assert_eq!(recording.session(), 0);
        assert_eq!(recording.take(), Some(CaptureResult::Cancelled));
        assert_eq!(recording.take(), None);

        recording.begin();
        let fresh = recording.session();
        recording.cancel(old);
        assert_eq!(recording.session(), fresh);
        assert_eq!(recording.take(), None);
    }

    #[test]
    fn failed_record_delivery_stops_capturing_and_preserves_owed_releases() {
        let recording = Recording::default();
        let mut keys = Presses::default();
        let b = ActiveBinding::new(&Config::default()).get();
        recording.begin();
        let session = recording.session();
        assert!(keys.consume(0xa2, true, b, session, || (false, NONE), |_| panic!()));
        assert!(keys.consume(HOME, true, b, session, || (false, NONE), |_| panic!()));
        assert!(keys.consume(
            HOME,
            false,
            b,
            session,
            || panic!(),
            |_| {
                recording.cancel(session);
                false
            }
        ));
        assert_eq!(recording.session(), 0);
        assert!(!keys.consume(SPACE, true, b, 0, || panic!(), |_| panic!()));
        assert!(keys.consume(0xa2, false, b, 0, || panic!(), |_| panic!()));
        assert_eq!(recording.take(), Some(CaptureResult::Cancelled));
    }

    #[test]
    fn escape_does_not_wait_for_record_delivery_before_ending_capture() {
        let mut keys = Presses::default();
        let b = ActiveBinding::new(&Config::default()).get();
        assert!(keys.consume(
            ESC,
            true,
            b,
            1,
            || (false, NONE),
            |effect| {
                assert_eq!(effect, Effect::Record(1, CaptureResult::Cancelled));
                false
            }
        ));
        assert!(!keys.consume(SPACE, true, b, 1, || panic!(), |_| panic!()));
        assert!(keys.consume(ESC, false, b, 1, || panic!(), |_| panic!()));
    }

    #[test]
    fn binding_snapshot_preserves_all_settings() {
        let mut cfg = Config::default();
        let snapshot = ActiveBinding::new(&cfg);
        for combo in CapsCombo::ALL {
            for mask in 0u32..32 {
                cfg.enabled = mask & 1 != 0;
                cfg.hotkey = Hotkey {
                    vk: u32::MAX - mask,
                    ctrl: mask & 2 != 0,
                    alt: mask & 4 != 0,
                    shift: mask & 8 != 0,
                    win: mask & 16 != 0,
                };
                cfg.caps_combo = combo;
                snapshot.update(&cfg);
                let b = snapshot.get();
                assert_eq!(
                    (b.enabled, b.combo, b.hotkey),
                    (cfg.enabled, cfg.caps_combo, cfg.hotkey)
                );
            }
        }
    }

    #[test]
    fn undeliverable_action_passes_a_complete_press() {
        let mut presses = Presses::default();
        let b = ActiveBinding::new(&Config::default()).get();
        assert!(!presses.consume(CAPS, true, b, 0, || (false, NONE), |_| false));
        assert!(!presses.consume(CAPS, false, b, 0, || panic!(), |_| panic!()));
    }
}
