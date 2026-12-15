# Windows verification

The manual Windows checklist should be run against the optimized x64 build on disposable Windows 10 and Windows 11 profiles. An isolated test environment is needed for UAC, driver, service, Explorer and Windows restart scenarios.

| Check | Expected observation |
| --- | --- |
| Fresh install | Installer creates only manager files. First launch shows the Russian dashboard and missing engine state |
| ZIP selection and drag and drop | The official ZIP enters review through each entry point. Cancelling leaves the installation untouched |
| ZIP authenticity | A successful official digest match is shown. A mismatch fails and an unknown digest is flagged as unverified |
| Process startup and shutdown | UAC appears when needed. A real PID and uptime appear after startup. Stop targets the stored PID, image and creation time |
| External process | A manually launched instance is detected with its PID. Manager Stop is unavailable for that process |
| Tray | Closing hides the window. Double-click restores it. Status and strategy actions synchronize immediately. Restarting Explorer restores the icon |
| Strategy switching | Selecting preserves the choice. Activation uses the selected script. Removing a selected script requires a replacement |
| SCM service | In a protected test copy, install, start, stop, reconfigure and remove the service. Check automatic startup, status, executable path and strategy. Verify controls reject a service from a different installation |
| Service ACL | Attempt installation from a standard-user-writable folder and from a tree with a reparse point. Both are refused |
| Application and Windows restart | Reopen the manager and check the previous selection and process identity. Repeat after reboot, with the standalone engine and with the Windows service |
| Running update | While the manager-owned engine is active, upgrade with a matching strategy. User lists survive and the strategy restarts with a new PID |
| Rollback | Use a disposable fixture that fails during activation. Verify the prior installation and previous operating state return |
| Diagnostics and testing | Export a diagnostic report and verify it contains no addresses or personal paths. Open the official console tool and confirm it owns the test prompts and results |
| Localization and DPI | Switch Russian and English at 100%, 150% and 200%. Test keyboard focus, row selection and modal buttons at the minimum window size |
| Autostart | Enable without elevating. Sign in again to check startup and the minimized preference. Disable and verify no automatic launch |
| Uninstall | Uninstall from Windows Settings. The installed executable and shortcuts are removed. Activation files, backups and settings are preserved |
| Idle footprint | Record process working set and CPU-time delta in foreground and in tray after a warm-up. Leave update checks idle during samples |

## Automated checks

The default test suite uses generated installations and archives. To verify both engine generations against real official ZIPs, download each archive, verify its published SHA-256 and run the test below once per archive. It extracts to a temporary directory, validates the installation and parses the discovered launch arguments. It never launches an upstream executable or script.

```powershell
$env:ZAPRET_TEST_ARCHIVE = 'C:\Fixtures\zapret-discord-youtube-2.0.0.zip'
$env:ZAPRET_TEST_DIGEST = 'd684dd566ff286a4c4fc5615e06455058859f01e98142e2853468a9509ac3d70'
cargo test --locked official_release_import_and_strategy_parsing -- --ignored
$env:ZAPRET_TEST_ARCHIVE = 'C:\Fixtures\zapret-discord-youtube-1.10.4.zip'
$env:ZAPRET_TEST_DIGEST = '291af673bd0238506f9548e0e94ca0abf244000f4c9a06960544fb01c5f97b34'
cargo test --locked official_release_import_and_strategy_parsing -- --ignored
```

### Results on Windows 11 x64

- Rust 1.100.1 with the Windows MSVC target. Formatting, check, Clippy, all ten default unit tests, and the final optimized build completed. The portable Microsoft SDK lacked CRT debug-symbol PDBs, which produced debug-symbol warnings during linking.
- Both official fixtures matched their published SHA-256 digests, were installed in temporary directories, and passed argument parsing for each discovered strategy.
- The live HTTPS test fetched the stable release from GitHub, cached its metadata, downloaded the ZIP, and checked its byte count and published digest.
- An isolated GUI launch showed the Russian dashboard and ZIP review. The popup displayed the release version, destination, archive size and SHA-256. It correctly labelled the locally imported ZIP unverified because the isolated profile had no matching release cache.
- The final executable launched on Windows 11. An isolated profile recorded a completed GUI installation and release refresh, and the Strategies page displayed the extracted 2.0.0 strategies. A second launch supplied a ZIP and exited successfully while the primary process stayed open.
- A ten-second idle sample with the start-minimized preference was 29.3 MiB working set and 0.031 CPU seconds. Mode-specific foreground and tray benchmarks remain open.
- Inno Setup compiled the installer. PE inspection confirmed the manager executable is x64, uses the GUI subsystem, and links the C runtime statically. The portable ZIP contained the identical executable and its dependency notices. Installation and uninstallation using the setup executable remain open in the Windows checklist.
