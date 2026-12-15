# Zapret Manager

Zapret Manager 1.0.0 is a native Rust and Slint desktop utility for managing the separately distributed [Flowseal Zapret Discord YouTube releases](https://github.com/Flowseal/zapret-discord-youtube/releases). It supports Windows x64, with Windows 10 and Windows 11 as the target platforms. Russian and the dark theme are the defaults.

## Install

1. Run the x64 installer or extract the portable package to a directory of your choice. Start `zapret-manager.exe`.
2. Obtain an official release ZIP. Drag it onto the dashboard, use **Import ZIP**, or use **Updates** to download an asset and check its published SHA-256 digest.
3. Review the version, destination and digest, then confirm. Archives with no matching digest are labelled unverified. Importing stages and validates files. Starting an engine is a separate action.
4. Choose a compatible strategy on **Strategies** and select **Activate** or use **Start** on the dashboard. Windows can request elevation to run the engine and load WinDivert. The manager continues running with the original user's privileges.

The portable ZIP can run without an installer. Both editions keep configuration, cache and logs in `%LOCALAPPDATA%\ZapretManager`. The default engine lives under `engine` in that directory. Custom destinations are set in Settings, and an existing installation can be selected in place. A second launch restores the first manager window and forwards a ZIP path, if supplied.

## Operations

| Page | Operations |
| --- | --- |
| Dashboard | Standalone Start, Stop and Restart, actual Windows service and process state, ZIP import and recent activity |
| Strategies | Discovered batch files, compatibility, selection, favorites, natural or recent sorting, and last activation time |
| Updates | GitHub stable releases and optional pre-releases, recent history and release notes, cancellable ZIP download and confirmation |
| Windows Service | Service Control Manager status and configuration, install, reconfigure, start, stop, restart and removal |
| Lists and Filters | Inspect lists, edit and back up user lists, manage supported game, IPSet, YouTube WS and upstream update preferences |
| Diagnostics | Read-only checks, redacted results export, and the original interactive test console |
| Logs | Structured log files, live entries, search, severity filter, clipboard, and export |
| Settings | Language, theme, startup, tray behavior, locations, update and retention settings, import and export |

Use the tray menu to open the manager, change the selected strategy, start or stop the managed engine, check releases or exit. By default, closing minimizes to the notification area and exiting leaves the engine alone. The Windows service has its own lifecycle.

### Windows service

Use a protected installation under Program Files for the service. In Windows Security properties, the owner of the release directory and its contents must be Administrators, SYSTEM or TrustedInstaller. Keep write access limited to those principals. Before installing, prepare the upstream user lists in its `lists` directory. The expected files are `list-general-user.txt`, `list-exclude-user.txt`, and `ipset-exclude-user.txt`. Select that installation and a strategy in the manager. The manager checks the tree for unsafe paths and permissions before configuring a LocalSystem service. It refuses to attach service controls to an executable from another installation.

The manager stops its own standalone instance when replacing its engine and attempts to restore the previous strategy. If a replacement cannot be activated, it attempts to roll back the file swap and restore the old engine. If a strategy disappears, choose a replacement manually. Service-based installations require service removal before replacing the engine and explicit reinstallation afterwards. Installation backups are in a per-installation `.<directory>.zapret-backups` folder next to the engine, which allows the rename to remain on that volume. If power or the process is lost during a swap, inspect that directory for the most recent `backup-*/engine` before proceeding.

### Upstream utilities

**Official tools…** opens the installed distribution's original `service.bat` after confirmation. Use that console for active fake replacement, Hosts file updates, additional upstream menu items, and original diagnostics that can modify the system. The console may request UAC. **Official tests…** opens the distribution's interactive PowerShell tool. Test selection, progress, cancellation and output belong to that tool. The manager records its console lifecycle and leaves interpretation of results to the tool. Windows PowerShell execution policy still applies.

The GUI's own diagnostics do not apply changes. The export includes check names and results without proxy addresses, DNS server addresses, hosts content or personal paths. Application logs contain local operational details and should be reviewed before sharing.

## Uninstall

Exit from the tray, then uninstall Zapret Manager in **Settings → Apps → Installed apps**. For the portable edition, turn off **Start with Windows**, exit, then remove the extracted application files. The engine, Windows service, settings, log files and other data are preserved. Remove a service using the Windows Service page first if that is part of your uninstall.

## Build and verification

On Windows x64, install stable Rust 1.95 or later with the MSVC target and a Microsoft-compatible C++ linker, Windows SDK and resource compiler. Run:

```powershell
cargo fmt --all -- --check
cargo check --locked
cargo clippy --locked --all-targets
cargo test --locked
cargo build --locked --release
```

The release executable is `target/release/zapret-manager.exe`. The x64 MSVC target links the C runtime statically. Use Inno Setup 7 and PowerShell 7 to assemble the x64 installer, portable ZIP, corresponding project source ZIP, third-party notices and SHA-256 sums.

```powershell
pwsh -File installer/package.ps1 -Compiler 'C:\Path\To\ISCC.exe'
```

See [TASKS.md](TASKS.md) for implementation status and limitations, and [WINDOWS-VERIFICATION.md](WINDOWS-VERIFICATION.md) for the manual checklist. The tests use fixtures and temporary files. They do not install a service, load a driver or change your network settings.

## Licensing

Zapret Manager is licensed under GPL-3.0-only. Slint 1.19.1 is used under its GPL-3.0-only option. The packaging script records dependency versions, license expressions and available notices from the exact Cargo resolution. Inno Setup is a separate packaging tool. Its generated installer includes its own runtime legal notices.

Flowseal's scripts and repository are MIT-licensed. Its release archives carry separate engine and driver components originating in upstream projects. Obtain those archives from the official release page and follow the licenses applicable to the archive and components. Manager packages contain no upstream release files. [Flowseal project license](https://github.com/Flowseal/zapret-discord-youtube/blob/main/LICENSE.txt)
