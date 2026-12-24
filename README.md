# Quintex WM

A desktop constructor for Windows, written in Rust. It sits on top of Explorer and brings the Linux "rice" feel to it: a dock, an island, a launcher on the Win key, tiling, window animations and a settings window where every part can be changed.

Explorer stays. Quit Quintex and the Windows taskbar comes back.

## What's inside

- **Blocks** — dock, island, top bar, launcher, desktop clock and widgets; add, remove and restyle each one
- **Launcher on Win** — search, app grid, power buttons, with the dock and tray on top of it
- **Tray panel** — tray icons, language, network, sound and clock, in place of the taskbar corner
- **Tiling** — windows share the screen without overlapping (optional)
- **Window animations** — windows fly out of their dock icon, glide to a new place and melt away when closed
- **Overview** — all windows spread out as live copies, opened from a hot corner
- **Effects** — gradient border on the active window, dimming and transparency for the rest
- **Island** — music, volume and notifications in a glass pill at the top
- **Colour sync** — preset colours in Windows Terminal, VS Code (and VSCodium, Cursor, Windsurf) and the Windows accent
- **12 presets** — Island, macOS, Geek, Clean, Neon, Gruvbox, Air, Aurora, Dashboard, Night drive, Terminal, Poster
- **Sharing** — a whole preset, pictures included, as a single `.quintex` file

There are no custom hotkeys by default: Windows shortcuts stay as they are. Your own go into `%APPDATA%\quintex\binds.toml`.

Quintex goes online only for the weather widget ([open-meteo.com](https://open-meteo.com)). A command widget runs whatever you type into it.

## Install

Download `Quintex-WM-Setup.exe` from [Releases](https://github.com/wirekits/quintex-wm/releases/latest) and run it. It installs for the current user only, no admin rights needed. The exe is not code-signed, so SmartScreen may warn you.

Settings open from the tray icon, or by launching Quintex again.

To remove it, use Windows Settings → Apps. Your own presets stay in `%APPDATA%\quintex`.

## Build

Needs Rust with the MSVC toolchain and the Windows SDK.

```powershell
cargo build --release
```

```powershell
.\target\release\quintex.exe --install
```

Tests: `cargo test --profile fast`. Tests that open real windows are ignored by default.

## Status

Version 0.1.0, developed and tested on Windows 11. Window effects rely on undocumented shell interfaces, so a Windows update can break them.

## License

[MIT](LICENSE).

## Credits

Logo and icons: [Tabler Icons](https://tabler.io/icons), MIT — see [assets/logo-license.txt](assets/logo-license.txt).
