//! Windows version shown by Copy diagnostics.

use std::fmt::Write as _;

const FIRST_WINDOWS_11_BUILD: u32 = 22000;
const LEGACY_CLIENT_NAME: &str = "Windows 10";

#[cfg(windows)]
pub(crate) fn read() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;

    let Ok(key) = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
    else {
        return "unknown".to_owned();
    };

    let name: String = key.get_value("ProductName").unwrap_or_default();
    let installation: String = key.get_value("InstallationType").unwrap_or_default();
    let display: String = key.get_value("DisplayVersion").unwrap_or_default();
    let build: String = key.get_value("CurrentBuild").unwrap_or_default();
    let revision: Option<u32> = key.get_value("UBR").ok();

    format_version(&name, &installation, &display, &build, revision)
}

fn format_version(
    name: &str,
    installation: &str,
    display: &str,
    build: &str,
    revision: Option<u32>,
) -> String {
    let name = name.trim();
    let build = build.trim().parse::<u32>().ok().filter(|n| *n > 0);
    // ProductName can still say Windows 10 on Windows 11. Build 22000
    // starts Windows 11, but newer Server releases share client build numbers.
    let corrected = if installation.trim().eq_ignore_ascii_case("Client")
        && build.is_some_and(|n| n >= FIRST_WINDOWS_11_BUILD)
    {
        name.strip_prefix(LEGACY_CLIENT_NAME)
            .filter(|edition| edition.is_empty() || edition.starts_with(' '))
            .map(|edition| format!("Windows 11{edition}"))
    } else {
        None
    };
    let mut version =
        corrected.unwrap_or_else(|| if name.is_empty() { "unknown" } else { name }.to_owned());
    let display = display.trim();
    if !display.is_empty() {
        let _ = write!(version, " {display}");
    }
    if let Some(build) = build {
        let _ = write!(version, " (build {build}");
        if let Some(revision) = revision {
            let _ = write!(version, ".{revision}");
        }
        version.push(')');
    }
    version
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrects_the_legacy_name_from_windows_11_pro_24h2() {
        assert_eq!(
            format_version("Windows 10 Pro", "Client", "24H2", "26100", Some(9711)),
            "Windows 11 Pro 24H2 (build 26100.9711)"
        );
    }

    #[test]
    fn uses_the_documented_first_client_build_and_keeps_the_edition() {
        assert_eq!(
            format_version("Windows 10 Pro N", "Client", "21H2", "22000", Some(0)),
            "Windows 11 Pro N 21H2 (build 22000.0)"
        );
        assert_eq!(
            format_version(
                "Windows 10 Enterprise",
                "Client",
                "22H2",
                "19045",
                Some(6456)
            ),
            "Windows 10 Enterprise 22H2 (build 19045.6456)"
        );
    }

    #[test]
    fn leaves_current_client_and_server_names_unchanged() {
        assert_eq!(
            format_version("Windows 11 Pro", "Client", "24H2", "26100", None),
            "Windows 11 Pro 24H2 (build 26100)"
        );
        assert_eq!(
            format_version(
                "Windows Server 2025 Standard",
                "Server",
                "",
                "26100",
                Some(9711)
            ),
            "Windows Server 2025 Standard (build 26100.9711)"
        );
        assert_eq!(
            format_version("Windows 10 Pro", "Server Core", "", "26100", None),
            "Windows 10 Pro (build 26100)"
        );
    }

    #[test]
    fn incomplete_registry_data_does_not_invent_versions() {
        assert_eq!(format_version("", "", "", "", None), "unknown");
        assert_eq!(
            format_version("Windows 10 Pro", "", "", "26100", None),
            "Windows 10 Pro (build 26100)"
        );
        assert_eq!(
            format_version("Windows 10 Pro", "Client", "24H2", "invalid", Some(9711)),
            "Windows 10 Pro 24H2"
        );
        assert_eq!(
            format_version("Windows 100 Preview", "Client", "", "26100", None),
            "Windows 100 Preview (build 26100)"
        );
    }
}
