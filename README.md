<div align="center">

<img src="assets/icon.png" width="237" alt="Rasklad icon">

# Rasklad

[RU](README.ru.md) / **EN**

Switch keyboard layouts with Caps Lock or your own hotkey. Rasklad lives in
the Windows tray, with no installer or network access.

**[Download for Windows x64](https://github.com/ProcessdNN/rasklad/releases/latest/download/rasklad.exe)** · [All releases](https://github.com/ProcessdNN/rasklad/releases)

[![Release](https://img.shields.io/github/v/release/ProcessdNN/rasklad?logo=github)](https://github.com/ProcessdNN/rasklad/releases)
[![CI](https://github.com/ProcessdNN/rasklad/actions/workflows/ci.yml/badge.svg)](https://github.com/ProcessdNN/rasklad/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/license-GPL--3.0-green)](LICENSE)

</div>

## Quick start

1. Download and run `rasklad.exe` on Windows 10 or 11 (x64).
2. In a text editor, press `Caps Lock` to switch layouts. Press `Win+Caps` to
   toggle Caps Lock itself.
3. For a different shortcut, open Rasklad and select **Record**. To start
   Rasklad when you sign in, choose **⋯ → Autostart**.

Close the window to keep Rasklad in the tray. Left-click the tray icon for
the main window, right-click for the menu, or middle-click to toggle the hotkey.

## Features

- **Custom hotkey.** Record a combination like `Ctrl+Space` or `Alt+Q`, or a key
  that works on its own such as `F13` or `PrintScreen`. A bare modifier, or a
  letter with no modifier, is refused, and the window says why.
- **Switching that does not depend on the system hotkey.** Rasklad asks the
  foreground window to activate the next layout instead of pressing
  `Alt+Shift` for you. It works on installs where that chord is unbound and
  only `Win+Space` is left. The normal switch does not open a language overlay.
- **Caps Lock mode on your terms.** `Win+Caps` by default, or `Shift`, `Ctrl`,
  `Alt`, or nothing at all.
- **Autostart, checked.** Registry, Startup folder or a scheduled task. On
  every start the entry is read back: a dead one is recreated, one that points
  at another build is reported in the window.
- **Tray first.** Left click opens the settings, right click opens the menu.
  Closing the window keeps the app running.
- **One instance.** Launching the exe again opens the window of the running
  copy.
- **Appearance.** Background and accent follow Windows by default. Choose a
  preset or use the colour swatch to preview and apply a custom colour.
  On Windows 11 the title bar follows the background with adjustable darkening
  (67% by default). Select **Keep system title bar** to leave it to Windows.
- **Startup choice.** On a normal manual launch, Rasklad can ask whether to
  request administrator rights. Choose **No** to stay at standard permissions.
  **Don't ask again** saves your choice. Windows still handles UAC approval.
- **No network.** No telemetry, no update check, no HTTP client in the
  dependency tree.

## Settings

| Control | What it does |
|---|---|
| Enabled | Master switch for the hotkey. |
| Hotkey, Record | Press the combination. `Esc` cancels. |
| ⋯ → Autostart | Registry Run key, Startup folder shortcut or a logon task. |
| ⋯ → Settings | Caps Lock combination, appearance, administrator preference and diagnostics. |
| ⋯ → Import / Export Settings | Copy selected settings or preview and apply settings from a line of text. |
| ⋯ → Exit | Quit. Closing the window only hides it. |

The config file is `%APPDATA%\rasklad\config.json`.

## Transfer settings

Export copies only the fields you tick. Select **Compact code** for a short line
to share in a message. Import recognizes either format when you paste it and
shows current and incoming values. Nothing changes until you apply the selected
settings. Missing and unchecked fields stay as they are. Appearance and startup
administrator preferences are not transferred.

Autostart and Start minimized are unchecked by default on import. Import asks
for explicit confirmation of Windows autostart changes. Windows may prompt for
approval. To switch from Scheduled task to Registry or Startup folder, first
turn off the scheduled task in Autostart, then select the new method.

The readable format is `rasklad:1:` followed by a JSON object. Its only keys
are `enabled`, `hotkey`, `caps_combo`, `autostart` (`none`, `registry`,
`startup`, or `task`), and `start_minimized`. The compact format starts with
`rasklad:2:` and encodes the same selection in six hex digits. Neither format
is encrypted. Neither contains paths or commands.

## Build

```
cargo build --release
```

Requires stable Rust with the `x86_64-pc-windows-msvc` toolchain
(`x86_64-pc-windows-gnu` also works). The exe lands in `target\release`.

## How it works

- A keyboard hook on a dedicated thread matches the configured hotkey and
  handles its press and release. It works with Rasklad's own window focused.
- A separate worker asks the foreground window to switch layouts using
  `WM_INPUTLANGCHANGEREQUEST`. If that does not work, it tries `Win+Space`.
- **⋯ → Settings → Copy diagnostics** shows how many trigger presses were seen
  and how many switch requests were queued. These are counts, not typed text.
- An elevated foreground app can require Rasklad to run at the same privilege
  level. Change **Administrator on launch** in Settings if needed.

## Contributing

Patches are welcome, see [CONTRIBUTING.md](CONTRIBUTING.md). Questions and
reports go through [SUPPORT.md](SUPPORT.md), security issues through
[SECURITY.md](SECURITY.md).

## License

GPL-3.0, see [LICENSE](LICENSE). Code committed before the v0.2.0 relicensing
was published under the MIT license.
