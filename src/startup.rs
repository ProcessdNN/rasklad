use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AdminPreference {
    Standard,
    Administrator,
    #[default]
    #[serde(other)]
    Ask,
}

impl AdminPreference {
    pub(crate) const ALL: [Self; 3] = [Self::Ask, Self::Standard, Self::Administrator];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Standard => "Keep standard",
            Self::Administrator => "Ask Windows for approval",
        }
    }

    pub(crate) fn action(self, origin: Origin, marked_entries: impl FnOnce() -> bool) -> Action {
        match (self, origin) {
            (Self::Standard, _) | (_, Origin::Other) => Action::Continue,
            (Self::Administrator, Origin::Interactive) => Action::RequestApproval,
            (Self::Administrator, Origin::Bare) if marked_entries() => Action::RequestApproval,
            // A visible old logon shortcut could look like a manual launch.
            // Show our own question; do not ask Windows until the user clicks.
            _ => Action::ShowPrompt,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Other,
    Bare,
    Interactive,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Continue,
    ShowPrompt,
    RequestApproval,
    ApprovalFailed(String),
}

#[derive(Clone, Copy)]
pub(crate) enum Answer {
    Yes,
    No,
    Dismiss,
}

impl Answer {
    pub(crate) fn decision(self, remember: bool) -> (bool, Option<AdminPreference>) {
        match self {
            Self::Yes => (true, remember.then_some(AdminPreference::Administrator)),
            Self::No => (false, remember.then_some(AdminPreference::Standard)),
            Self::Dismiss => (false, None),
        }
    }
}

/// Exit statuses for a child that could not confirm the relaunch.
/// The parent stays open when it receives any of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum HandoffError {
    NotElevated = 20,
    UnverifiedUser = 21,
    NoHandoff = 22,
}

pub(crate) fn check_handoff(
    elevated: bool,
    same_user: impl FnOnce() -> bool,
    acknowledge: impl FnOnce() -> bool,
) -> Result<(), HandoffError> {
    if !elevated {
        return Err(HandoffError::NotElevated);
    }
    if !same_user() {
        return Err(HandoffError::UnverifiedUser);
    }
    acknowledge().then_some(()).ok_or(HandoffError::NoHandoff)
}

#[cfg(windows)]
pub(crate) fn visible_desktop() -> bool {
    use std::mem::size_of;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
    };
    use windows::Win32::System::Threading::{GetStartupInfoW, STARTF_USESHOWWINDOW, STARTUPINFOW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SHOW_WINDOW_CMD, SW_FORCEMINIMIZE, SW_HIDE, SW_MINIMIZE, SW_SHOWMINIMIZED,
        SW_SHOWMINNOACTIVE, WSF_VISIBLE,
    };

    let mut info = STARTUPINFOW::default();
    unsafe { GetStartupInfoW(&mut info) };
    if info.dwFlags.contains(STARTF_USESHOWWINDOW)
        && matches!(
            SHOW_WINDOW_CMD(i32::from(info.wShowWindow)),
            SW_HIDE | SW_MINIMIZE | SW_FORCEMINIMIZE | SW_SHOWMINIMIZED | SW_SHOWMINNOACTIVE
        )
    {
        return false;
    }

    // Services and other noninteractive callers can start a GUI executable
    // without providing a visible window station.
    let Ok(station) = (unsafe { GetProcessWindowStation() }) else {
        return false;
    };
    let mut flags = USEROBJECTFLAGS::default();
    let result = unsafe {
        GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_FLAGS,
            Some((&mut flags as *mut USEROBJECTFLAGS).cast()),
            size_of::<USEROBJECTFLAGS>() as u32,
            None,
        )
    };
    result.is_ok() && flags.dwFlags & WSF_VISIBLE as u32 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_respects_logon_provenance_without_hiding_the_question() {
        for origin in [Origin::Other, Origin::Bare, Origin::Interactive] {
            for marked in [false, true] {
                for pref in AdminPreference::ALL {
                    let actual = pref.action(origin, || {
                        assert_eq!(
                            (origin, pref),
                            (Origin::Bare, AdminPreference::Administrator)
                        );
                        marked
                    });
                    let expected = match (origin, pref) {
                        (Origin::Other, _) | (_, AdminPreference::Standard) => Action::Continue,
                        (_, AdminPreference::Ask) => Action::ShowPrompt,
                        (Origin::Bare, _) if !marked => Action::ShowPrompt,
                        _ => Action::RequestApproval,
                    };
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn only_a_verified_elevated_child_can_acknowledge() {
        assert_eq!(
            check_handoff(false, || unreachable!(), || unreachable!()),
            Err(HandoffError::NotElevated)
        );
        assert_eq!(
            check_handoff(true, || false, || unreachable!()),
            Err(HandoffError::UnverifiedUser)
        );
        assert_eq!(
            check_handoff(true, || true, || false),
            Err(HandoffError::NoHandoff)
        );
        assert_eq!(check_handoff(true, || true, || true), Ok(()));
    }

    #[test]
    fn remember_requires_an_explicit_answer() {
        for remember in [false, true] {
            assert_eq!(Answer::Dismiss.decision(remember), (false, None));
            assert_eq!(
                Answer::Yes.decision(remember),
                (true, remember.then_some(AdminPreference::Administrator))
            );
            assert_eq!(
                Answer::No.decision(remember),
                (false, remember.then_some(AdminPreference::Standard))
            );
        }
    }
}
