# Security

Rasklad sees every key you press while it runs. This page describes what it
does with that access, so you can decide whether that is acceptable.

## What rasklad does

- Installs a `WH_KEYBOARD_LL` hook while the app is running.
- Reads the virtual-key code of each press and whether Ctrl, Alt, Shift or Win
  are held. It does not build key sequences, does not record text and does not
  keep a history.
- When enabled, handles the configured hotkey and pairs its release with the
  original press. Disabling the hotkey leaves normal typing alone.
- Requests the next layout from the foreground window, with `Win+Space` as
  a fallback. Only an explicit Caps Lock combo requests a Caps Lock tap.
- Stores settings under `%APPDATA%\rasklad`. Autostart can create a Run key,
  shortcut or scheduled task, depending on the selected method.
- **Copy diagnostics** includes counters for the configured hotkey, the log
  path and up to 200 lines from the log. Debug logging is opt-in; a crash
  can write a local panic report even when debug logging is off.

## What rasklad does not do

- No network access. There is no HTTP client in the dependency tree and the
  binary opens no connections.
- No telemetry, no update check, no crash reporting.
- No stored input. A key press is examined and forgotten.

## Reporting a vulnerability

Use the **Report a vulnerability** button on the Security tab. It opens a
private advisory that only you and the maintainer can see.

Do not open a public issue for a security problem.

Please include the version, the Windows build, and what you did to trigger the
problem. A proof of concept helps more than a description.

## Supported versions

Only the latest release is supported. Fixes ship in a new release, and older
versions are not patched.
