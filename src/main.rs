#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assets;
mod config;
#[cfg(windows)]
mod diag;
mod hotkey;
mod settings_transfer;
mod shared;
mod vk;

#[cfg(windows)]
mod elevation;
#[cfg(windows)]
mod hook;
#[cfg(windows)]
mod instance;
#[cfg(windows)]
mod switcher;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod winshow;
#[cfg(windows)]
mod worker;

/// Ask the two questions a `--reset` cannot answer, then wipe the settings.
///
/// The running copy is asked to leave first: it holds the settings in memory
/// and would write them back over the reset at the next change.
///
/// Returns false when the user backed out.
#[cfg(windows)]
fn reset_settings() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDNO, IDYES, MB_ICONQUESTION, MB_YESNOCANCEL,
    };

    let ask = |text: &str| unsafe {
        MessageBoxW(
            None,
            &windows::core::HSTRING::from(text),
            &windows::core::HSTRING::from("Rasklad"),
            MB_YESNOCANCEL | MB_ICONQUESTION,
        )
    };

    if ask("Reset all settings to their defaults?\n\n\
         The hotkey, the caps combo and both switches go back to how they were \
         on first run.")
        != IDYES
    {
        return false;
    }

    let clear_autostart = match ask("Remove the autostart entry as well?\n\n\
         Removing a scheduled task may ask for Windows approval.\n\n\
         Yes - remove it.  No - keep it.  Cancel - do not reset anything.")
    {
        IDYES => true,
        IDNO => false,
        _ => return false,
    };

    instance::request_quit();
    if !instance::wait_until_free(std::time::Duration::from_secs(5)) {
        diag::log("reset: the running instance did not exit");
        return false;
    }

    if clear_autostart {
        // A task can outlive the saved setting. Request the same task-only
        // helper as the Autostart window; never clear another account's data.
        let needs_admin = config::task_exists().unwrap_or(true);
        if let Err(message) =
            elevation::apply_autostart(config::AutostartMethod::None, true, needs_admin)
        {
            diag::log("reset: could not confirm autostart removal");
            print_out(message);
            return false;
        }
    }

    if let Err(e) = config::delete() {
        diag::log(&format!("reset: could not delete settings: {e}"));
        print_out("Could not remove the settings file.");
        return false;
    }
    diag::log("reset: settings wiped");
    true
}

/// Command line switches. Parsed in one place so the flag handling can be
/// tested without starting the app.
#[derive(Debug, Default, PartialEq, Eq)]
struct Launch {
    /// `--minimized`: stay in the tray, used by the autostart entry.
    minimized: bool,
    /// `--debug`: write the diagnostic log for this run.
    debug: bool,
    /// `--elevated`: started by the "relaunch as admin" link, wait for the
    /// previous instance to release the mutex.
    wait_primary: bool,
    /// Internal helper switches are all-or-nothing. Reject a malformed
    /// request rather than falling through to startup or reset.
    task_request: Option<Result<TaskRequest, ()>>,
    /// `--version`: print the version and exit.
    version: bool,
    /// `--help`: print the usage and exit.
    help: bool,
    /// `--reset`: wipe the settings before starting.
    reset: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct TaskRequest {
    enable: bool,
    minimized: bool,
    requester: u32,
}

impl TaskRequest {
    fn parse(args: &[String]) -> Option<Result<Self, ()>> {
        if !args.iter().skip(1).any(|s| {
            matches!(
                s.as_str(),
                "--apply-autostart"
                    | "--autostart-requester"
                    | "--autostart-minimized"
                    | "--autostart-visible"
            )
        }) {
            return None;
        }
        let parse = || {
            let [_, apply, key, pref, requester, pid] = args else {
                return None;
            };
            if apply != "--apply-autostart" || requester != "--autostart-requester" {
                return None;
            }
            Some(Self {
                enable: match key.as_str() {
                    "task" => true,
                    "none" => false,
                    _ => return None,
                },
                minimized: match pref.as_str() {
                    "--autostart-minimized" => true,
                    "--autostart-visible" => false,
                    _ => return None,
                },
                requester: pid.parse::<u32>().ok().filter(|&id| id != 0)?,
            })
        };
        Some(parse().ok_or(()))
    }
}

fn parse_launch<I, S>(args: I) -> Launch
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|a| a.as_ref().to_string()).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    Launch {
        minimized: has("--minimized"),
        debug: has("--debug"),
        wait_primary: has("--elevated"),
        task_request: TaskRequest::parse(&args),
        version: has("--version") || has("-V"),
        help: has("--help") || has("-h"),
        reset: has("--reset"),
    }
}

const USAGE: &str = concat!(
    "rasklad ",
    env!("CARGO_PKG_VERSION"),
    " - keyboard layout switcher for Windows\n\
     \n\
     Usage: rasklad [options]\n\
     \n\
     \x20 --minimized          start in the tray without opening the window\n\
     \x20 --debug              write the diagnostic log for this run\n\
     \x20 --version            print the version and exit\n\
     \x20 --help               print this text and exit\n\
     \x20 --reset              wipe the settings and start fresh\n\
     \n\
     Without arguments the settings window opens. Autostart passes --minimized.\n"
);

/// Write to the console this process was started from.
///
/// The exe is built for the windows subsystem, so it has no console of its
/// own and `println!` would go nowhere. Attaching to the parent console makes
/// `rasklad --version` work from cmd; started from Explorer there is no
/// parent console, so the text goes into a message box instead.
#[cfg(windows)]
fn print_out(text: &str) {
    use std::io::Write as _;
    use windows::Win32::Storage::FileSystem::{
        GetFileType, FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE,
    };
    use windows::Win32::System::Console::{
        AttachConsole, GetConsoleMode, GetStdHandle, ATTACH_PARENT_PROCESS, CONSOLE_MODE,
        STD_OUTPUT_HANDLE,
    };

    // Writing to a handle that does not exist reports success on Windows, and
    // a process started without a console is often handed NUL, which looks
    // like a character device. Ask what the handle really is: a file or a
    // pipe is a redirection and works, a character device only counts when it
    // answers as a console.
    let (usable, is_console) = unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or_default();
        match GetFileType(handle) {
            FILE_TYPE_DISK | FILE_TYPE_PIPE => (true, false),
            FILE_TYPE_CHAR => {
                let mut mode = CONSOLE_MODE::default();
                let console = GetConsoleMode(handle, &mut mode).is_ok();
                (console, console)
            }
            _ => (false, false),
        }
    };
    if usable {
        // A console is a shell that has already printed its prompt: the
        // command returns before this process writes anything, so start on a
        // fresh line instead of gluing the text to the prompt.
        let payload = if is_console {
            format!("\r\n{text}")
        } else {
            text.to_string()
        };
        let mut stdout = std::io::stdout();
        if stdout
            .write_all(payload.as_bytes())
            .and_then(|_| stdout.flush())
            .is_ok()
        {
            return;
        }
    }

    // Otherwise borrow the console this was started from.
    let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() };
    if attached {
        if let Ok(mut out) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            let _ = out.write_all(text.as_bytes());
            return;
        }
    }
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
            None,
            &windows::core::HSTRING::from(text),
            &windows::core::HSTRING::from("Rasklad"),
            windows::Win32::UI::WindowsAndMessaging::MB_OK,
        );
    }
}

#[cfg(windows)]
fn main() {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::channel;
    use std::sync::Arc;

    let launch = parse_launch(std::env::args());
    // Autostart registers us with --minimized: stay in the tray.
    // A manual launch opens the settings window instead.
    let minimized = launch.minimized;
    let wait_primary = launch.wait_primary;
    let debug = launch.debug;

    // Dispatch before logging or any GUI/config startup. The elevated
    // helper only accepts task/off for a still-running, same-user caller.
    if let Some(request) = launch.task_request {
        let ok = request.is_ok_and(|r| {
            elevation::is_elevated()
                && elevation::same_user_as(r.requester)
                && config::apply_task_change(r.enable, r.minimized).is_ok()
        });
        std::process::exit(if ok { 0 } else { 1 });
    }

    if launch.help {
        print_out(USAGE);
        return;
    }
    if launch.version {
        print_out(&format!("rasklad {}\n", env!("CARGO_PKG_VERSION")));
        return;
    }

    diag::install_panic_hook();
    // A reset is destructive and happens before the window exists, so its
    // trace is worth a log even without --debug.
    diag::init(debug || launch.reset);

    if launch.reset && !reset_settings() {
        return;
    }

    let (show_event, _instance) = match if wait_primary {
        instance::acquire_primary_wait(10_000)
    } else {
        instance::acquire()
    } {
        instance::Instance::Secondary => {
            diag::log("another instance is running");
            return;
        }
        // The mutex has to outlive this match: closing its handle would hand
        // the single-instance guard back before the app even starts.
        instance::Instance::Primary { _mutex, show, quit } => (show, (_mutex, quit)),
    };

    let config = config::load();
    diag::log(&format!(
        "config: caps={} autostart={} minimized={} enabled={}",
        config.caps_combo.title(),
        config.autostart.key(),
        config.start_minimized,
        config.enabled
    ));
    let shared = Arc::new(shared::Shared::new(config));
    diag::log(&format!(
        "start: {} elevated={} minimized={}",
        env!("CARGO_PKG_VERSION"),
        elevation::is_elevated(),
        minimized
    ));

    let (cmd_tx, cmd_rx) = channel();
    let (tid_tx, tid_rx) = channel();
    // The tray draws a small icon; ask Windows which size that is (16 at
    // 100% scaling, 20/24/32 on scaled displays) so it is not resampled.
    let icon = assets::icon_rgba(unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON,
        )
        .clamp(16, 64) as u32
    });
    let worker_shared = shared.clone();
    let worker = std::thread::spawn(move || worker::run(worker_shared, cmd_rx, tid_tx, icon));

    if let Ok(tid) = tid_rx.recv() {
        shared.worker_tid.store(tid, Ordering::SeqCst);
    } else {
        // Worker failed to start (hook/tray init error) — nothing to run.
        eprintln!("rasklad: failed to initialize hook/tray");
        std::process::exit(1);
    }

    ui::run(
        shared.clone(),
        cmd_tx.clone(),
        worker,
        show_event,
        !minimized,
    );

    // eframe returned: make sure the worker loop is torn down too.
    let _ = cmd_tx.send(worker::WorkerCmd::Shutdown);
    worker::notify(&shared);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("rasklad is a Windows-only application.");
}

#[cfg(test)]
mod tests {
    use super::parse_launch;

    #[test]
    fn parses_the_autostart_switches() {
        let launch = parse_launch(["rasklad.exe", "--minimized"]);
        assert!(launch.minimized);
        assert!(!launch.debug);
        assert!(launch.task_request.is_none());
    }

    #[test]
    fn parses_debug_and_elevated() {
        let launch = parse_launch(["rasklad.exe", "--debug", "--elevated"]);
        assert!(launch.debug);
        assert!(launch.wait_primary);
        assert!(!launch.minimized);
    }

    #[test]
    fn parses_version_and_help() {
        assert!(parse_launch(["rasklad.exe", "--version"]).version);
        assert!(parse_launch(["rasklad.exe", "-V"]).version);
        assert!(parse_launch(["rasklad.exe", "--help"]).help);
        assert!(parse_launch(["rasklad.exe", "-h"]).help);
        let plain = parse_launch(["rasklad.exe"]);
        assert!(!plain.version && !plain.help);
    }

    #[test]
    fn parses_the_reset_switch() {
        assert!(parse_launch(["rasklad.exe", "--reset"]).reset);
        assert!(!parse_launch(["rasklad.exe"]).reset);
        assert!(!parse_launch(["rasklad.exe", "--minimized"]).reset);
    }

    #[test]
    fn only_a_task_change_with_an_explicit_preference_and_requester_is_a_helper() {
        for (key, enable) in [("none", false), ("task", true)] {
            for (pref, minimized) in [
                ("--autostart-minimized", true),
                ("--autostart-visible", false),
            ] {
                let args = [
                    "rasklad.exe",
                    "--apply-autostart",
                    key,
                    pref,
                    "--autostart-requester",
                    "42",
                ];
                assert_eq!(
                    parse_launch(args).task_request,
                    Some(Ok(super::TaskRequest {
                        enable,
                        minimized,
                        requester: 42
                    }))
                );
            }
        }
        for args in [
            "--apply-autostart",
            "--apply-autostart none",
            "--apply-autostart task --autostart-requester 42",
            "--apply-autostart task --autostart-visible",
            "--apply-autostart registry --autostart-visible --autostart-requester 42",
            "--apply-autostart startup --autostart-visible --autostart-requester 42",
            "--apply-autostart task --autostart-visible --autostart-requester 0",
            "--apply-autostart task --autostart-visible --autostart-requester bad",
            "--apply-autostart task --autostart-visible --autostart-requester 42 --autostart-minimized",
            "--reset --apply-autostart none",
            "--autostart-requester 42",
        ] {
            let launch = parse_launch(std::iter::once("rasklad.exe").chain(args.split_whitespace()));
            assert_eq!(launch.task_request, Some(Err(())), "{args}");
        }
    }
}
