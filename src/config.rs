use serde::{Deserialize, Deserializer, Serialize};

use crate::hotkey::Hotkey;
use crate::startup::AdminPreference;

// Both sides of a UAC relaunch use the profile compiled into the executable.
// The preview launcher does not need to redirect the Windows profile.
#[cfg(any(windows, test))]
pub(crate) const PROFILE_DIR: &str = if cfg!(feature = "preview-profile") {
    "rasklad-preview"
} else {
    "rasklad"
};

/// How rasklad registers itself to start at Windows logon. At most one
/// mechanism is active at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum AutostartMethod {
    #[default]
    None,
    /// HKCU\Software\Microsoft\Windows\CurrentVersion\Run
    RegistryRun,
    /// .lnk in shell:startup
    StartupFolder,
    /// schtasks logon task
    ScheduledTask,
}

impl AutostartMethod {
    /// Only a scheduled task can start the app with full rights and without
    /// a UAC prompt at logon: the Task Scheduler service launches the
    /// process with the user's elevated token. Registry and Startup-folder
    /// entries always run with the normal token.
    pub fn requires_admin(self) -> bool {
        matches!(self, Self::ScheduledTask)
    }

    pub(crate) fn is_per_user(self) -> bool {
        matches!(self, Self::RegistryRun | Self::StartupFolder)
    }

    /// Stable identifier, used on the helper's command line.
    pub fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RegistryRun => "registry",
            Self::StartupFolder => "startup",
            Self::ScheduledTask => "task",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "none" => Some(Self::None),
            "registry" => Some(Self::RegistryRun),
            "startup" => Some(Self::StartupFolder),
            "task" => Some(Self::ScheduledTask),
            _ => None,
        }
    }

    pub const ALL: [Self; 3] = [Self::RegistryRun, Self::StartupFolder, Self::ScheduledTask];

    pub fn title(&self) -> &'static str {
        match self {
            Self::None => "Off",
            Self::RegistryRun => "Registry Run key",
            Self::StartupFolder => "Startup folder shortcut",
            Self::ScheduledTask => "Scheduled task (logon)",
        }
    }
}

impl<'de> Deserialize<'de> for AutostartMethod {
    /// Accepts the legacy bool (`true` = registry Run) and variant names in
    /// any case, with or without underscores.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            B(bool),
            S(String),
        }
        Ok(match Raw::deserialize(d)? {
            Raw::B(true) => Self::RegistryRun,
            Raw::B(false) => Self::None,
            Raw::S(s) => match s.to_ascii_lowercase().replace('_', "").as_str() {
                "registryrun" | "registry" => Self::RegistryRun,
                "startupfolder" => Self::StartupFolder,
                "scheduledtask" => Self::ScheduledTask,
                _ => Self::None,
            },
        })
    }
}

/// Which modifier+Caps combo toggles Caps Lock mode. The bare Caps key is
/// normally the layout-switch hotkey, so caps mode itself needs a combo.
///
/// Windows has no default of its own; `Win+Caps` is ours because it is the
/// one combination that does not collide with anything Windows or a common
/// application already does with Shift, Ctrl or Alt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapsCombo {
    Off,
    Shift,
    Ctrl,
    Alt,
    #[default]
    Win,
}

impl CapsCombo {
    pub const ALL: [Self; 5] = [Self::Shift, Self::Ctrl, Self::Alt, Self::Win, Self::Off];

    pub fn title(&self) -> &'static str {
        match self {
            Self::Off => "Off (Caps never toggles)",
            Self::Shift => "Shift+Caps Lock",
            Self::Ctrl => "Ctrl+Caps Lock",
            Self::Alt => "Alt+Caps Lock",
            Self::Win => "Win+Caps Lock",
        }
    }

    /// Does this combo match the given held modifiers?
    /// (`Off` never matches — it means "no combo toggles caps".)
    pub fn matches(&self, m: &crate::hotkey::Modifiers) -> bool {
        let (ctrl, alt, shift, win) = match self {
            Self::Off => return false,
            Self::Shift => (false, false, true, false),
            Self::Ctrl => (true, false, false, false),
            Self::Alt => (false, true, false, false),
            Self::Win => (false, false, false, true),
        };
        m.ctrl == ctrl && m.alt == alt && m.shift == shift && m.win == win
    }
}

/// A matching task needs no rewrite. Only a job inspected as already
/// present can be force-replaced by the fixed scheduler operation.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskEdit {
    Create,
    Replace,
    Remove,
}

#[cfg(any(windows, test))]
impl TaskEdit {
    fn plan(enable: bool, existing_matches: Option<bool>) -> Option<Self> {
        match (enable, existing_matches) {
            (true, None) => Some(Self::Create),
            (true, Some(false)) => Some(Self::Replace),
            (false, Some(_)) => Some(Self::Remove),
            _ => None,
        }
    }
}

/// A trigger may be unfiltered, but the task always needs a verified
/// run-as account. An explicitly filtered trigger must name the same user.
#[cfg(any(windows, test))]
fn check_task_accounts<T: ?Sized, E>(
    principal: &T,
    filter: Option<&T>,
    mut require_caller: impl FnMut(&T) -> Result<(), E>,
) -> Result<(), E> {
    require_caller(principal)?;
    if let Some(user) = filter {
        require_caller(user)?;
    }
    Ok(())
}

/// What the OS actually has registered for autostart.
///
/// The registry value / shortcut / scheduled task outlives the binary it
/// points at: after moving or replacing the exe it can point at an old
/// build, or be an empty command left by an earlier version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutostartState {
    /// Autostart is off in the settings.
    Disabled,
    /// Registered and pointing at the running executable.
    Ok,
    /// Enabled in the settings, but nothing is registered.
    Missing,
    /// Registered, but pointing at some other file (old build, moved exe).
    Stale(String),
    /// Registered, but the command has no usable path.
    Empty,
    /// The check itself failed, so nothing is known about the entry. Kept
    /// apart from `Missing` on purpose: a failed query must not look like a
    /// missing entry and trigger a repair.
    Unknown,
}

impl AutostartState {
    /// True when the entry cannot work at all (nothing registered, an empty
    /// command, or a path that no longer exists). A path that still resolves
    /// to a real file is reported but not rewritten automatically: running a
    /// test build from another folder must not hijack the user's autostart.
    pub fn is_broken(&self) -> bool {
        match self {
            Self::Missing | Self::Empty => true,
            Self::Stale(path) => matches!(std::path::Path::new(path).try_exists(), Ok(false)),
            Self::Disabled | Self::Ok | Self::Unknown => false,
        }
    }

    /// Entry exists but points at a different (still valid) executable.
    pub fn is_stale_but_valid(&self) -> bool {
        matches!(self, Self::Stale(path) if std::path::Path::new(path).exists())
    }

    /// One-line explanation for the UI; `None` when there is nothing to say.
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Disabled | Self::Ok => None,
            Self::Unknown => Some("Could not check the autostart entry.".into()),
            Self::Missing => Some("The autostart entry is missing.".into()),
            Self::Empty => Some("The autostart entry has no executable path.".into()),
            Self::Stale(p) if std::path::Path::new(p).exists() => Some(format!(
                "Autostart points to {p} — not this exe. Re-apply it to repoint."
            )),
            Self::Stale(_) => Some("The autostart executable could not be found.".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct AccentColor(pub [u8; 3]);

impl AccentColor {
    pub(crate) const BLUE: Self = Self([0, 120, 212]);

    pub(crate) fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#').unwrap_or(text);
        if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        let [_, r, g, b] = value.to_be_bytes();
        Some(Self([r, g, b]))
    }

    pub(crate) fn hex(self) -> String {
        let [r, g, b] = self.0;
        format!("#{r:02X}{g:02X}{b:02X}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Accent {
    Blue,
    Teal,
    Violet,
    Amber,
    Custom,
    #[default]
    #[serde(other)]
    System,
}

impl Accent {
    pub(crate) const ALL: [Self; 6] = [
        Self::System,
        Self::Blue,
        Self::Teal,
        Self::Violet,
        Self::Amber,
        Self::Custom,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Blue => "Blue",
            Self::Teal => "Teal",
            Self::Violet => "Violet",
            Self::Amber => "Amber",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Surface {
    Light,
    Dark,
    Midnight,
    Custom,
    #[default]
    #[serde(other)]
    System,
}

impl Surface {
    pub(crate) const ALL: [Self; 5] = [
        Self::System,
        Self::Dark,
        Self::Light,
        Self::Midnight,
        Self::Custom,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Midnight => "Midnight",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct TitleBar {
    pub(crate) keep_system: bool,
    pub(crate) amount: u8,
}

impl Default for TitleBar {
    fn default() -> Self {
        Self {
            keep_system: false,
            amount: 67,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Master on/off switch for the layout-switch hotkey.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub hotkey: Hotkey,
    /// Which autostart mechanism is currently active, if any.
    #[serde(default)]
    pub autostart: AutostartMethod,
    /// Which modifier+Caps combo toggles Caps Lock mode.
    #[serde(default)]
    pub caps_combo: CapsCombo,
    /// Start into the tray when launched by autostart.
    #[serde(default = "default_true")]
    pub start_minimized: bool,
    #[serde(default)]
    pub(crate) startup_admin: AdminPreference,
    #[serde(default)]
    pub(crate) accent: Accent,
    #[serde(default)]
    pub(crate) surface: Surface,
    #[serde(default)]
    pub(crate) title_bar: TitleBar,
    /// Keep the last custom color when the user switches to a preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) custom_accent: Option<AccentColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) custom_surface: Option<AccentColor>,
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: Hotkey::default(),
            autostart: AutostartMethod::None,
            caps_combo: CapsCombo::default(),
            start_minimized: true,
            startup_admin: AdminPreference::default(),
            accent: Accent::default(),
            surface: Surface::default(),
            title_bar: TitleBar::default(),
            custom_accent: None,
            custom_surface: None,
        }
    }
}

/// Read settings from a file, or use defaults when it cannot be loaded.
#[cfg(any(windows, test))]
fn load_from(path: &std::path::Path) -> Config {
    match std::fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => Config::default(),
    }
}

#[cfg(windows)]
mod imp {
    use std::fs;
    use std::io;
    use std::path::PathBuf;

    use super::{check_task_accounts, AutostartMethod, AutostartState, Config, TaskEdit};

    /// Name of the logon task in Task Scheduler.
    const TASK_NAME: &str = "Rasklad";

    pub(crate) const TURN_OFF_TASK_FIRST: &str =
        "Turn off the scheduled task in Autostart before choosing another method.";

    /// Forget everything: the next start reads the defaults.
    pub fn delete() -> io::Result<()> {
        match fs::remove_file(config_path()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    pub fn config_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join(super::PROFILE_DIR).join("config.json")
    }

    pub fn load() -> Config {
        super::load_from(&config_path())
    }

    pub fn save(cfg: &Config) -> io::Result<()> {
        let path = config_path();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_string_pretty(cfg)?)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Read back what the OS has registered and compare it with the exe
    /// that is running right now.
    pub fn autostart_state(method: AutostartMethod) -> AutostartState {
        match method {
            AutostartMethod::None => AutostartState::Disabled,
            AutostartMethod::RegistryRun => registry_state(),
            AutostartMethod::StartupFolder => startup_state(),
            AutostartMethod::ScheduledTask => task_state(),
        }
    }

    fn registry_state() -> AutostartState {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let result = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_value::<String, _>("rasklad"));
        match result {
            Ok(value) => judge(&value),
            Err(e) if e.kind() == io::ErrorKind::NotFound => AutostartState::Missing,
            Err(_) => AutostartState::Unknown,
        }
    }

    fn startup_state() -> AutostartState {
        let Ok(lnk) = startup_lnk_path() else {
            return AutostartState::Unknown;
        };
        match lnk.try_exists() {
            Ok(false) => AutostartState::Missing,
            Err(_) => AutostartState::Unknown,
            Ok(true) => match shortcut_details(&lnk) {
                Some((target, _)) => judge(&target),
                None => AutostartState::Unknown,
            },
        }
    }

    fn task_state() -> AutostartState {
        match task_details() {
            Ok(None) => AutostartState::Missing,
            Ok(Some(task)) if task.ready => judge(&task.path),
            // An inaccessible task, disabled trigger or different account is
            // not a missing entry and must not trigger automatic repair.
            _ => AutostartState::Unknown,
        }
    }

    /// Turn a command line into a verdict about the running exe.
    fn judge(command: &str) -> AutostartState {
        match command_path(command) {
            None => AutostartState::Empty,
            Some(path) => {
                if same_exe(&path) {
                    AutostartState::Ok
                } else {
                    AutostartState::Stale(path.display().to_string())
                }
            }
        }
    }

    /// `"C:\app\rasklad.exe" --minimized` (or unquoted) → `C:\app\rasklad.exe`.
    fn command_path(command: &str) -> Option<PathBuf> {
        let s = command.trim();
        if s.is_empty() {
            return None;
        }
        if let Some(rest) = s.strip_prefix('"') {
            let end = rest.find('"')?;
            let p = rest[..end].trim();
            return (!p.is_empty()).then(|| PathBuf::from(p));
        }
        let p = s.split(" --").next().unwrap_or(s).trim();
        (!p.is_empty()).then(|| PathBuf::from(p))
    }

    /// Does `path` resolve to the executable that is running?
    /// A path that no longer exists counts as stale, not equal.
    fn same_exe(path: &std::path::Path) -> bool {
        let Ok(current) = std::env::current_exe() else {
            return false;
        };
        if !path.is_absolute() {
            return false;
        }
        match (fs::canonicalize(path), fs::canonicalize(current)) {
            (Ok(path), Ok(current)) => path
                .to_str()
                .zip(current.to_str())
                .is_some_and(|(path, current)| path.eq_ignore_ascii_case(current)),
            _ => false,
        }
    }

    /// Target and arguments of a .lnk, read back through the shell.
    fn shortcut_details(lnk: &std::path::Path) -> Option<(String, String)> {
        use windows::core::{Interface, HSTRING};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED, STGM_READ,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        fn text(buf: &[u16]) -> String {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..len])
        }

        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let persist: IPersistFile = link.cast().ok()?;
            persist
                .Load(&HSTRING::from(lnk.to_string_lossy().as_ref()), STGM_READ)
                .ok()?;
            let mut path = [0u16; 1024];
            let mut args = [0u16; 1024];
            link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
            link.GetArguments(&mut args).ok()?;
            Some((text(&path), text(&args)))
        }
    }

    /// The command line the autostart entry will hold, for the window to show.
    ///
    /// All three mechanisms run the same thing; the scheduled task adds its
    /// own flags to `schtasks`, not to this line.
    pub fn command_preview(start_minimized: bool) -> String {
        match std::env::current_exe() {
            Ok(exe) => launch_command(&exe, start_minimized),
            Err(_) => "rasklad.exe".to_string(),
        }
    }

    fn launch_command(exe: &std::path::Path, start_minimized: bool) -> String {
        format!(
            "\"{}\" {}",
            exe.display(),
            launch_arguments(start_minimized)
        )
    }

    /// The same thing as a bare argument list for a shortcut. Keep logon
    /// starts distinct even when they are configured to open the window.
    fn launch_arguments(start_minimized: bool) -> &'static str {
        if start_minimized {
            "--autostart --minimized"
        } else {
            "--autostart"
        }
    }

    pub fn apply_autostart(method: AutostartMethod, minimized: bool) -> io::Result<()> {
        if !method.is_per_user() {
            let enable = method == AutostartMethod::ScheduledTask;
            apply_task_change(enable, minimized)?;
            return finish_task_change(enable, minimized);
        }
        // Never start writing a Run key or shortcut and only then discover
        // a task to remove. A user must turn that task off separately.
        if task_exists()? {
            return Err(io::Error::other(TURN_OFF_TASK_FIRST));
        }
        if !entry_matches(method, minimized)? {
            match method {
                AutostartMethod::RegistryRun => registry(true, minimized)?,
                AutostartMethod::StartupFolder => startup_folder(true, minimized)?,
                _ => unreachable!(),
            }
            require_entry(entry_matches(method, minimized)?)?;
        }
        clear_other_user_entries(method, minimized)?;
        verify_autostart(method, minimized)
    }

    /// The only operations available inside a one-shot elevated helper.
    /// Inspect any existing job before replacing or deleting it. If the
    /// scheduler cannot establish its identity, leave it alone.
    pub(crate) fn apply_task_change(enable: bool, minimized: bool) -> io::Result<()> {
        let existing = task_details()?;
        let matches = existing.as_ref().map(|task| task.matches(minimized));
        let Some(edit) = TaskEdit::plan(enable, matches) else {
            return Ok(());
        };
        if !crate::elevation::is_elevated() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The scheduled task needs Windows approval.",
            ));
        }
        crate::elevation::CallerToken::current().map_err(io::Error::other)?;
        scheduled_task(edit, minimized)?;
        check_task_change(enable, minimized)
    }

    pub(crate) fn check_task_change(enable: bool, minimized: bool) -> io::Result<()> {
        if enable {
            require_entry(task_details()?.is_some_and(|task| task.matches(minimized)))
        } else {
            require_entry(!task_exists()?)
        }
    }

    /// Called only in the requesting app, never by its elevated helper.
    pub(crate) fn finish_task_change(enable: bool, minimized: bool) -> io::Result<()> {
        check_task_change(enable, minimized)?;
        let method = if enable {
            AutostartMethod::ScheduledTask
        } else {
            AutostartMethod::None
        };
        clear_other_user_entries(method, minimized)?;
        verify_autostart(method, minimized)
    }

    fn clear_other_user_entries(method: AutostartMethod, minimized: bool) -> io::Result<()> {
        if method != AutostartMethod::RegistryRun && registry_exists()? {
            registry(false, minimized)?;
        }
        if method != AutostartMethod::StartupFolder && startup_lnk_path()?.try_exists()? {
            startup_folder(false, minimized)?;
        }
        Ok(())
    }

    /// Check that the selected entry matches and the alternatives are absent.
    pub fn verify_autostart(method: AutostartMethod, minimized: bool) -> io::Result<()> {
        if (method != AutostartMethod::RegistryRun && registry_exists()?)
            || (method != AutostartMethod::StartupFolder && startup_lnk_path()?.try_exists()?)
            || (method != AutostartMethod::ScheduledTask && task_exists()?)
        {
            return Err(io::Error::other(
                "A different Windows autostart entry still exists.",
            ));
        }
        require_entry(entry_matches(method, minimized)?)
    }

    fn require_entry(matches: bool) -> io::Result<()> {
        if matches {
            Ok(())
        } else {
            Err(io::Error::other("Windows autostart entry did not match."))
        }
    }

    fn registry_exists() -> io::Result<bool> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let result = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_raw_value("rasklad"));
        match result {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Distinguish an absent/mismatched entry from one we cannot inspect.
    fn entry_matches(method: AutostartMethod, minimized: bool) -> io::Result<bool> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        Ok(match method {
            AutostartMethod::None => true,
            AutostartMethod::RegistryRun => {
                let value = RegKey::predef(HKEY_CURRENT_USER)
                    .open_subkey(RUN_KEY)
                    .and_then(|key| key.get_value::<String, _>("rasklad"));
                match value {
                    Ok(value) => value == launch_command(&std::env::current_exe()?, minimized),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                    Err(e) => return Err(e),
                }
            }
            AutostartMethod::StartupFolder => {
                let link = startup_lnk_path()?;
                if !link.try_exists()? {
                    return Ok(false);
                }
                let (path, args) = shortcut_details(&link)
                    .ok_or_else(|| io::Error::other("Could not read the Startup shortcut."))?;
                same_exe(std::path::Path::new(&path)) && args == launch_arguments(minimized)
            }
            AutostartMethod::ScheduledTask => {
                task_details()?.is_some_and(|task| task.matches(minimized))
            }
        })
    }

    /// Run schtasks without a console window — otherwise a console flash
    /// steals focus for a split second and it lands back on the main
    /// window, hiding the autostart child behind it.
    fn schtasks(args: &[String]) -> io::Result<std::process::Output> {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // An elevated helper must not search a caller-controlled PATH or
        // working directory for its scheduler executable.
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut dir = [0u16; 32768];
        let count = unsafe { GetSystemDirectoryW(Some(&mut dir)) } as usize;
        if count == 0 || count >= dir.len() {
            return Err(io::Error::other(
                "Could not locate the Windows system directory.",
            ));
        }
        let dir = PathBuf::from(std::ffi::OsString::from_wide(&dir[..count]));
        Command::new(dir.join("schtasks.exe"))
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }

    /// Task Scheduler's query API distinguishes a missing task from a failed
    /// query. It also reads the executable and arguments without parsing
    /// schtasks output or relying on its language or encoding.
    fn with_task<T>(
        read: impl FnOnce(
            windows::Win32::System::TaskScheduler::IRegisteredTask,
        ) -> windows::core::Result<T>,
    ) -> io::Result<Option<T>> {
        use windows::core::{BSTR, HRESULT};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
        use windows::Win32::System::Variant::VARIANT;

        struct Com;
        impl Drop for Com {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }

        const NOT_FOUND: HRESULT = HRESULT(0x80070002_u32 as i32);
        let query = || -> windows::core::Result<_> {
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
                let _com = Com;
                let service: ITaskService =
                    CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
                let empty = VARIANT::default();
                service.Connect(&empty, &empty, &empty, &empty)?;
                let folder = service.GetFolder(&BSTR::from("\\"))?;
                let task = match folder.GetTask(&BSTR::from(TASK_NAME)) {
                    Ok(task) => task,
                    Err(error) if error.code() == NOT_FOUND => return Ok(None),
                    Err(error) => return Err(error),
                };
                read(task).map(Some)
            }
        };
        query().map_err(io::Error::other)
    }

    pub(crate) fn task_exists() -> io::Result<bool> {
        with_task(|_| Ok(())).map(|task| task.is_some())
    }

    struct TaskDetails {
        path: String,
        args: String,
        ready: bool,
    }

    impl TaskDetails {
        fn matches(&self, minimized: bool) -> bool {
            let path = self
                .path
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&self.path);
            self.ready
                && same_exe(std::path::Path::new(path))
                && self.args == launch_arguments(minimized)
        }
    }

    fn task_details() -> io::Result<Option<TaskDetails>> {
        use crate::elevation::CallerToken;
        use windows::core::{Error, Interface, BSTR};
        use windows::Win32::Foundation::E_FAIL;
        use windows::Win32::System::TaskScheduler::{
            IExecAction, ILogonTrigger, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST,
            TASK_TRIGGER_LOGON,
        };

        with_task(|task| unsafe {
            let definition = task.Definition()?;
            let principal = definition.Principal()?;
            let mut user = BSTR::new();
            let mut logon_type = Default::default();
            let mut run_level = Default::default();
            principal.UserId(&mut user)?;
            principal.LogonType(&mut logon_type)?;
            principal.RunLevel(&mut run_level)?;
            let caller = CallerToken::current()?;

            let actions = definition.Actions()?;
            let triggers = definition.Triggers()?;
            let mut action_count = 0;
            let mut trigger_count = 0;
            actions.Count(&mut action_count)?;
            triggers.Count(&mut trigger_count)?;
            if logon_type != TASK_LOGON_INTERACTIVE_TOKEN || action_count != 1 || trigger_count != 1
            {
                return Err(Error::from_hresult(E_FAIL));
            }

            let trigger = triggers.get_Item(1)?;
            let mut trigger_type = Default::default();
            let mut enabled = Default::default();
            trigger.Type(&mut trigger_type)?;
            trigger.Enabled(&mut enabled)?;
            if trigger_type != TASK_TRIGGER_LOGON {
                return Err(Error::from_hresult(E_FAIL));
            }
            let mut filter = BSTR::new();
            trigger.cast::<ILogonTrigger>()?.UserId(&mut filter)?;
            // /SC ONLOGON historically produces an unfiltered trigger.
            check_task_accounts(&user, (!filter.is_empty()).then_some(&filter), |id| {
                caller.require_account(id)
            })?;

            let action: IExecAction = actions.get_Item(1)?.cast()?;
            let mut path = BSTR::new();
            let mut args = BSTR::new();
            action.Path(&mut path)?;
            action.Arguments(&mut args)?;
            Ok(TaskDetails {
                path: String::try_from(&path).map_err(|_| Error::from_hresult(E_FAIL))?,
                args: String::try_from(&args).map_err(|_| Error::from_hresult(E_FAIL))?,
                ready: task.Enabled()?.as_bool()
                    && enabled.as_bool()
                    && run_level == TASK_RUNLEVEL_HIGHEST,
            })
        })
    }

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    /// HKCU Run entry for this application.
    fn registry(enable: bool, start_minimized: bool) -> io::Result<()> {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if enable {
            let (key, _) = hkcu.create_subkey(RUN_KEY)?;
            let exe = std::env::current_exe()?;
            key.set_value("rasklad", &launch_command(&exe, start_minimized))?;
        } else {
            let result = hkcu
                .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
                .and_then(|key| key.delete_value("rasklad"));
            match result {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
    }

    fn startup_lnk_path() -> io::Result<PathBuf> {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA not set"))?;
        Ok(base
            .join("Microsoft\\Windows\\Start Menu\\Programs\\Startup")
            .join("rasklad.lnk"))
    }

    /// shell:startup shortcut to the exe.
    fn startup_folder(enable: bool, start_minimized: bool) -> io::Result<()> {
        let lnk = startup_lnk_path()?;
        if enable {
            create_shortcut(&lnk, start_minimized)
        } else {
            match fs::remove_file(&lnk) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        }
    }

    fn create_shortcut(lnk: &std::path::Path, start_minimized: bool) -> io::Result<()> {
        use windows::core::{Interface, HSTRING};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        fn into(e: windows::core::Error) -> io::Error {
            io::Error::other(e)
        }

        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(into)?;
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(into)?;
            let exe = std::env::current_exe()?;
            let exe_s = HSTRING::from(exe.to_string_lossy().as_ref());
            link.SetPath(&exe_s).map_err(into)?;
            link.SetArguments(&HSTRING::from(launch_arguments(start_minimized)))
                .map_err(into)?;
            let dir = exe
                .parent()
                .map(|p| HSTRING::from(p.to_string_lossy().as_ref()))
                .unwrap_or_default();
            link.SetWorkingDirectory(&dir).map_err(into)?;
            let persist: IPersistFile = link.cast().map_err(into)?;
            let target = HSTRING::from(lnk.to_string_lossy().as_ref());
            persist.Save(&target, true).map_err(into)?;
        }
        Ok(())
    }

    /// Arguments that register the logon task.
    ///
    /// `/RL HIGHEST` is the whole point: the Task Scheduler service starts
    /// the process with the elevated token, so the app comes up with full
    /// rights and without a UAC prompt at logon. Registry and Startup-folder
    /// entries cannot do that.
    fn task_args(exe: &std::path::Path, start_minimized: bool, replace: bool) -> Vec<String> {
        let mut args = vec![
            "/Create".into(),
            "/TN".into(),
            TASK_NAME.into(),
            "/SC".into(),
            "ONLOGON".into(),
            "/RL".into(),
            "HIGHEST".into(),
            "/TR".into(),
            launch_command(exe, start_minimized),
        ];
        if replace {
            args.push("/F".into());
        }
        args
    }

    /// A logon task via schtasks.exe.
    fn scheduled_task(edit: TaskEdit, start_minimized: bool) -> io::Result<()> {
        let (args, op) = match edit {
            TaskEdit::Create | TaskEdit::Replace => {
                let exe = std::env::current_exe()?;
                (
                    task_args(&exe, start_minimized, edit == TaskEdit::Replace),
                    "create",
                )
            }
            TaskEdit::Remove => (
                vec![
                    "/Delete".into(),
                    "/TN".into(),
                    TASK_NAME.into(),
                    "/F".into(),
                ],
                "delete",
            ),
        };
        let out = schtasks(&args)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "schtasks {} failed: {}",
                op,
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const EXE: &str = "C:/apps/rasklad.exe";

        #[test]
        fn task_runs_with_highest_privileges() {
            let joined = task_args(std::path::Path::new(EXE), true, false).join(" ");
            assert!(joined.contains("/RL HIGHEST"), "{joined}");
            assert!(joined.contains("/SC ONLOGON"), "{joined}");
            assert!(
                joined.contains(&format!("\"{EXE}\" --autostart --minimized")),
                "{joined}"
            );
        }

        #[test]
        fn create_does_not_force_replacement_of_an_unseen_task() {
            for replace in [false, true] {
                let args = task_args(std::path::Path::new(EXE), false, replace);
                assert_eq!(args.iter().any(|arg| arg == "/F"), replace);
            }
        }

        #[test]
        fn start_minimized_controls_the_argument() {
            let joined = task_args(std::path::Path::new(EXE), false, false).join(" ");
            assert!(!joined.contains("--minimized"), "{joined}");
            assert_eq!(launch_arguments(false), "--autostart");
            assert_eq!(launch_arguments(true), "--autostart --minimized");
        }
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_colors_are_opaque_and_parse_exactly_six_digits() {
        for text in ["#0078d4", "0078D4", "#0078D4"] {
            assert_eq!(AccentColor::from_hex(text), Some(AccentColor::BLUE));
        }
        assert_eq!(AccentColor::BLUE.hex(), "#0078D4");
        for text in ["#FFF", "000000ff", "00 0000", "+00000", "#00000é", "12345/"] {
            assert_eq!(AccentColor::from_hex(text), None, "{text}");
        }
    }

    #[test]
    fn surface_follows_windows_until_overridden_and_stays_local() {
        for (input, expected) in [
            ("{}", Surface::System),
            (r#"{"surface":"future_mode"}"#, Surface::System),
            (r#"{"surface":"dark"}"#, Surface::Dark),
            (r#"{"surface":"light"}"#, Surface::Light),
        ] {
            let cfg: Config = serde_json::from_str(input).unwrap();
            assert_eq!(cfg.surface, expected);
            assert_eq!(cfg.custom_surface, None);
        }
        let transfer = crate::settings_transfer::decode(r#"rasklad:1:{"enabled":false}"#).unwrap();
        for surface in Surface::ALL {
            for accent in Accent::ALL {
                let cfg = Config {
                    surface,
                    accent,
                    custom_surface: Some(AccentColor([17, 29, 46])),
                    custom_accent: Some(AccentColor::BLUE),
                    ..Config::default()
                };
                let saved = serde_json::to_string(&cfg).unwrap();
                assert_eq!(serde_json::from_str::<Config>(&saved).unwrap(), cfg);
                let imported = transfer.apply(&cfg);
                assert_eq!(imported.surface, surface);
                assert_eq!(imported.custom_surface, cfg.custom_surface);
                assert_eq!(imported.custom_accent, cfg.custom_accent);
            }
        }
        assert!(crate::settings_transfer::decode(r#"rasklad:1:{"surface":"light"}"#).is_err());
        for rgb in ["[256,0,0]", "[1,2]", "[1,2,3,4]", r##""#ffffff""##] {
            let input = format!(r#"{{"custom_surface":{rgb}}}"#);
            assert!(serde_json::from_str::<Config>(&input).is_err(), "{input}");
        }
    }

    #[test]
    fn switching_away_from_custom_keeps_its_color_in_the_config() {
        let mut cfg = Config {
            accent: Accent::Custom,
            custom_accent: Some(AccentColor([17, 185, 36])),
            ..Config::default()
        };
        for preset in [Accent::Custom, Accent::Teal, Accent::System] {
            cfg.accent = preset;
            let saved = serde_json::to_string(&cfg).unwrap();
            let restored = serde_json::from_str::<Config>(&saved).unwrap();
            assert_eq!(restored, cfg);
            assert_eq!(restored.custom_accent, Some(AccentColor([17, 185, 36])));
        }
    }

    #[test]
    fn the_preview_profile_is_separate_from_the_installed_app() {
        #[cfg(feature = "preview-profile")]
        assert_eq!(PROFILE_DIR, "rasklad-preview");
        #[cfg(not(feature = "preview-profile"))]
        assert_eq!(PROFILE_DIR, "rasklad");
    }

    #[test]
    fn older_settings_keep_the_system_accent_and_ask_on_visible_launches() {
        let cfg: Config = serde_json::from_str(r#"{"enabled":false,"autostart":true}"#).unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.autostart, AutostartMethod::RegistryRun);
        assert_eq!(cfg.accent, Accent::System);
        assert_eq!(cfg.startup_admin, AdminPreference::Ask);

        let cfg: Config = serde_json::from_str(
            r#"{"enabled":false,"accent":"new_color","startup_admin":"new_choice"}"#,
        )
        .unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.accent, Accent::System);
        assert_eq!(cfg.startup_admin, AdminPreference::Ask);
    }

    #[test]
    fn local_preferences_round_trip_and_are_not_part_of_settings_transfer() {
        for accent in Accent::ALL {
            for startup_admin in AdminPreference::ALL {
                let cfg = Config {
                    accent,
                    startup_admin,
                    ..Config::default()
                };
                let saved = serde_json::to_string(&cfg).unwrap();
                assert_eq!(serde_json::from_str::<Config>(&saved).unwrap(), cfg);
                let transfer =
                    crate::settings_transfer::decode(r#"rasklad:1:{"enabled":false}"#).unwrap();
                let changed = transfer.apply(&cfg);
                assert!(!changed.enabled);
                assert_eq!(changed.accent, accent);
                assert_eq!(changed.startup_admin, startup_admin);
            }
        }
        for input in [
            r#"rasklad:1:{"enabled":false,"accent":"blue"}"#,
            r#"rasklad:1:{"enabled":false,"startup_admin":"administrator"}"#,
        ] {
            assert!(crate::settings_transfer::decode(input).is_err());
        }
    }

    #[test]
    fn a_missing_file_reads_as_the_defaults() {
        let path = std::env::temp_dir().join("rasklad-no-such-config.json");
        let _ = std::fs::remove_file(&path);
        assert_eq!(load_from(&path).caps_combo, CapsCombo::Win);
    }

    #[test]
    fn a_fresh_config_uses_win_caps() {
        // The documented default; changing it should be a decision, not an
        // accident in an enum reorder.
        assert_eq!(Config::default().caps_combo, CapsCombo::Win);
        assert_eq!(CapsCombo::default(), CapsCombo::Win);
        // And a config written before the field existed gets the same.
        let cfg: Config = serde_json::from_str(r#"{"hotkey":{"vk":20}}"#).unwrap();
        assert_eq!(cfg.caps_combo, CapsCombo::Win);
    }

    #[cfg(windows)]
    #[test]
    fn the_preview_matches_what_will_be_written() {
        // Quoted, because the path usually has spaces in it.
        assert!(command_preview(true).starts_with('"'));
        assert!(command_preview(true).ends_with("--minimized"));
        assert!(!command_preview(false).contains("--minimized"));
    }

    #[test]
    fn serde_defaults() {
        let cfg: Config = serde_json::from_str("{}").unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.hotkey, Hotkey::default());
        assert_eq!(cfg.autostart, AutostartMethod::None);
        assert!(cfg.start_minimized);
    }

    #[test]
    fn fresh_and_reset_settings_use_system_colors_and_a_67_percent_title_tint() {
        let defaults = Config::default();
        assert_eq!(defaults.accent, Accent::System);
        assert_eq!(defaults.surface, Surface::System);
        assert!(defaults.custom_accent.is_none());
        assert!(defaults.custom_surface.is_none());
        assert_eq!(
            defaults.title_bar,
            TitleBar {
                keep_system: false,
                amount: 67
            }
        );

        let old: Config = serde_json::from_str(r#"{"hotkey":{"vk":20}}"#).unwrap();
        assert_eq!(old.accent, defaults.accent);
        assert_eq!(old.surface, defaults.surface);
        assert_eq!(old.title_bar, defaults.title_bar);
    }

    #[test]
    fn title_defaults_fill_only_missing_fields() {
        let chosen: Config = serde_json::from_str(
            r#"{"accent":"teal","surface":"dark","title_bar":{"keep_system":true}}"#,
        )
        .unwrap();
        assert_eq!(chosen.accent, Accent::Teal);
        assert_eq!(chosen.surface, Surface::Dark);
        assert_eq!(
            chosen.title_bar,
            TitleBar {
                keep_system: true,
                amount: 67
            }
        );

        let amount_only: Config = serde_json::from_str(r#"{"title_bar":{"amount":23}}"#).unwrap();
        assert_eq!(
            amount_only.title_bar,
            TitleBar {
                keep_system: false,
                amount: 23
            }
        );

        let previous_preview: Config =
            serde_json::from_str(r#"{"title_bar":{"keep_system":true,"amount":100}}"#).unwrap();
        assert_eq!(
            previous_preview.title_bar,
            TitleBar {
                keep_system: true,
                amount: 100
            }
        );
        let saved = serde_json::to_string(&previous_preview).unwrap();
        assert_eq!(
            serde_json::from_str::<Config>(&saved).unwrap(),
            previous_preview
        );
    }

    #[test]
    fn serde_roundtrip() {
        let cfg = Config {
            enabled: false,
            autostart: AutostartMethod::ScheduledTask,
            ..Config::default()
        };
        let s = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&s).unwrap();
        assert!(!back.enabled);
        assert_eq!(back.autostart, AutostartMethod::ScheduledTask);
    }

    #[test]
    fn a_failed_check_is_not_a_broken_entry() {
        // The repair path only runs for broken states; a failed query must
        // not end up there.
        assert!(!AutostartState::Unknown.is_broken());
        assert!(!AutostartState::Unknown.is_stale_but_valid());
        assert!(AutostartState::Unknown.message().is_some());
        assert!(AutostartState::Missing.is_broken());
    }

    #[test]
    fn only_a_known_changed_task_is_replaced() {
        assert_eq!(TaskEdit::plan(true, None), Some(TaskEdit::Create));
        assert_eq!(TaskEdit::plan(true, Some(false)), Some(TaskEdit::Replace));
        assert_eq!(TaskEdit::plan(true, Some(true)), None);
        assert_eq!(TaskEdit::plan(false, None), None);
        for matches in [true, false] {
            assert_eq!(TaskEdit::plan(false, Some(matches)), Some(TaskEdit::Remove));
        }
    }

    #[test]
    fn both_scheduler_accounts_must_match_even_when_the_trigger_is_unfiltered() {
        let check = |principal, filter| {
            check_task_accounts(principal, filter, |user| {
                if user == "caller" {
                    Ok(())
                } else {
                    Err(())
                }
            })
        };
        assert!(check("caller", None).is_ok());
        assert!(check("caller", Some("caller")).is_ok());
        for suspect in ["", "other", "unresolved"] {
            assert!(check(suspect, None).is_err());
            assert!(check(suspect, Some("caller")).is_err());
            assert!(check("caller", Some(suspect)).is_err());
        }
    }

    #[test]
    fn autostart_legacy_bool() {
        let cfg: Config = serde_json::from_str("{\"autostart\": true}").unwrap();
        assert_eq!(cfg.autostart, AutostartMethod::RegistryRun);
        let cfg: Config = serde_json::from_str("{\"autostart\": false}").unwrap();
        assert_eq!(cfg.autostart, AutostartMethod::None);
    }

    #[test]
    fn autostart_names() {
        assert_eq!(AutostartMethod::RegistryRun.title(), "Registry Run key");
    }
}
