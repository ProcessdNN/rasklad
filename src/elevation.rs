//! Elevation check and a UAC ("runas") self-relaunch.
//!
//! SendInput can inject the layout-switch keys into elevated windows, but
//! only when we run with the same privileges: as a normal user the input
//! is dropped by UIPI for elevated targets, so the GUI warns and offers a
//! one-click elevated relaunch.

#![cfg(windows)]

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

const UNVERIFIED: &str =
    "Could not verify the Windows entry. Check Autostart before making another change.";

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Keep the token buffer alive: TOKEN_USER points into that same allocation.
pub(crate) struct CallerToken(Vec<usize>);

impl CallerToken {
    fn from_process(process: HANDLE) -> windows::core::Result<Self> {
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
            let token = OwnedHandle(token);
            let mut bytes = 0;
            let size = GetTokenInformation(token.0, TokenUser, None, 0, &mut bytes);
            if size
                != Err(windows::core::Error::from_hresult(
                    ERROR_INSUFFICIENT_BUFFER.to_hresult(),
                ))
                || bytes < std::mem::size_of::<TOKEN_USER>() as u32
            {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            let mut buf = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                bytes,
                &mut bytes,
            )?;
            Ok(Self(buf))
        }
    }

    pub(crate) fn current() -> windows::core::Result<Self> {
        Self::from_process(unsafe { GetCurrentProcess() })
    }

    fn sid(&self) -> PSID {
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    /// The scheduler may return a SID string or an account name. Compare
    /// SIDs in both cases; an empty or unresolvable identity is not a match.
    pub(crate) fn require_account(
        &self,
        account: &windows::core::BSTR,
    ) -> windows::core::Result<()> {
        use windows::core::{Error, PWSTR};
        use windows::Win32::Security::Authorization::ConvertStringSidToSidW;

        if account.is_empty() || account.contains(&0) {
            return Err(Error::from_hresult(E_ACCESSDENIED));
        }
        let name = PCWSTR(account.as_ptr());
        unsafe {
            if account.starts_with(&[b'S' as u16, b'-' as u16]) {
                let mut sid = PSID::default();
                ConvertStringSidToSidW(name, &mut sid)?;
                let equal = EqualSid(self.sid(), sid);
                let _ = LocalFree(Some(HLOCAL(sid.0)));
                return equal;
            }
            let mut sid_bytes = 0;
            let mut domain_len = 0;
            let mut kind = SID_NAME_USE::default();
            let size = LookupAccountNameW(
                PCWSTR::null(),
                name,
                None,
                &mut sid_bytes,
                None,
                &mut domain_len,
                &mut kind,
            );
            if size != Err(Error::from_hresult(ERROR_INSUFFICIENT_BUFFER.to_hresult()))
                || sid_bytes == 0
            {
                return Err(Error::from_hresult(E_ACCESSDENIED));
            }
            let mut buf = vec![0usize; (sid_bytes as usize).div_ceil(std::mem::size_of::<usize>())];
            let sid = PSID(buf.as_mut_ptr().cast());
            let mut domain = vec![0u16; domain_len as usize];
            LookupAccountNameW(
                PCWSTR::null(),
                name,
                Some(sid),
                &mut sid_bytes,
                Some(PWSTR(domain.as_mut_ptr())),
                &mut domain_len,
                &mut kind,
            )?;
            EqualSid(self.sid(), sid)
        }
    }
}

pub(crate) fn same_user_as(pid: u32) -> bool {
    let check = || -> windows::core::Result<()> {
        unsafe {
            let process = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
            let requester = CallerToken::from_process(process.0)?;
            let helper = CallerToken::current()?;
            EqualSid(requester.sid(), helper.sid())
        }
    };
    check().is_ok()
}

/// Ask for the existing task-only operation. No paths or arguments come from
/// the transfer. Nothing in HKCU or the Startup folder runs in this helper.
fn run_task_helper(enable: bool, minimized: bool) -> Result<(), &'static str> {
    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};

    let exe = std::env::current_exe().map_err(|_| "Could not locate Rasklad.")?;
    let file = HSTRING::from(exe.as_os_str());
    let method = if enable { "task" } else { "none" };
    let preference = if minimized {
        "--autostart-minimized"
    } else {
        "--autostart-visible"
    };
    let params = HSTRING::from(format!(
        "--apply-autostart {method} {preference} --autostart-requester {}",
        std::process::id()
    ));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() {
                "Windows approval was cancelled."
            } else {
                UNVERIFIED
            });
        }
        if info.hProcess.is_invalid() {
            return Err(UNVERIFIED);
        }
        let process = OwnedHandle(info.hProcess);
        let mut code = 1u32;
        if WaitForSingleObject(process.0, INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(process.0, &mut code).is_err()
            || code != 0
        {
            return Err(UNVERIFIED);
        }
    }
    Ok(())
}

pub(crate) fn apply_autostart(
    method: crate::config::AutostartMethod,
    minimized: bool,
    needs_admin: bool,
) -> Result<(), &'static str> {
    use crate::{config, diag};

    if method.is_per_user()
        && (needs_admin
            || config::task_exists().map_err(|_| "Could not check the scheduled task.")?)
    {
        return Err(config::TURN_OFF_TASK_FIRST);
    }
    if config::verify_autostart(method, minimized).is_ok() {
        return Ok(());
    }

    let result = if (needs_admin || method.requires_admin()) && !is_elevated() {
        let enable = method == config::AutostartMethod::ScheduledTask;
        // The task may already match, with only a stale per-user entry
        // left to clear. That cleanup does not need a Windows prompt.
        if config::check_task_change(enable, minimized).is_err() {
            run_task_helper(enable, minimized)?;
        }
        // Read back the task as the original user before clearing that
        // user's other entries. Never repeat a helper after a failed check.
        config::finish_task_change(enable, minimized)
    } else {
        config::apply_autostart(method, minimized)
    };
    result.map_err(|e| {
        diag::log(&format!("autostart apply could not be verified: {e}"));
        UNVERIFIED
    })
}

/// Ask the shell to start a second, elevated copy. Returns true when the
/// launch was accepted; the caller should then exit so the single-instance
/// guard hands control to the new process.
pub fn relaunch_elevated() -> bool {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    let exe_w: Vec<u16> = exe
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        (ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_w.as_ptr()),
            w!("--elevated"),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
        .0 as usize)
            > 32
    }
}
